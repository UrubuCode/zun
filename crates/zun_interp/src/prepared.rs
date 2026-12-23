//! One-time preparation of a method's fixed facts (CLR `InterpMethod`).
//!
//! Everything a Tier 0 call needs that is a *property of the method* rather
//! than of the call is computed once, on the method's first call, and kept in a
//! `Vec` indexed by method rid. Before this the call path recomputed all of it
//! per call: `read_body` twice (once in the caller's `Call` arm only to learn
//! the callee's `param_count`, once in `call_inner`), each building a handler
//! `Vec`; a thread-local hash lookup plus a `memcmp` of the whole body to find
//! the decoded instructions; `strings.get(name).ends_with("@rest>")`; and a
//! `decode_one` of the first instruction to test for `async_start`.
//!
//! Measured on a method the JIT declines (so the call stays interpreted),
//! against the same loop with the callee inlined as the floor. Release, before
//! this change: 317 ns per interpreted call. Debug, with the removed work
//! re-done per call behind an env var and thrown away: 2673 ns per call with
//! it, 1520 ns without -- so 1153 ns of the debug call, 43% of it, was this
//! recomputation. See `docs/refactor-findings.md`.
//!
//! The prepared form is the existing [`Instruction`](zun_il::Instruction) plus
//! cached facts. There is deliberately no second instruction encoding: the ZIL
//! opcode set has exactly one master table.

use crate::decoded::DecodedBody;
use crate::state::Interp;
use crate::RunError;
use std::rc::Rc;
use zun_il::Opcode;
use zun_module::{read_body, MethodBody};

/// The fixed facts of one method, computed on its first call.
pub(crate) struct PreparedMethod<'a> {
    /// The parsed body header: param/local counts, local kinds, handlers, code.
    /// Kept whole because the dispatch loop and every cold arm it calls already
    /// thread `&MethodBody`; owning it here is what removes the per-call parse.
    pub(crate) body: MethodBody<'a>,
    /// The body decoded once into indexable instructions.
    pub(crate) decoded: DecodedBody,
    /// The callee is a closure with a rest parameter, so a dynamic call packs
    /// its trailing arguments into an array. Recorded in the body header by the
    /// compiler (`MethodBody::facts`); was a name suffix test.
    pub(crate) has_rest: bool,
    /// The body begins with `async_start`, so entering it starts a coroutine.
    pub(crate) starts_with_async_start: bool,
    /// The method declares a hidden first parameter that is the receiver
    /// (`handle_declares_this`, which fetched the name per call). Recorded in
    /// the body header; was a `@this` name search.
    pub(crate) declares_this: bool,
    /// The body is a generator (`method_contains_yield`, which hashed per call).
    pub(crate) contains_yield: bool,
    /// The signature blob is the rest marker (`MethodSig::is_rest`), the other
    /// spelling of a rest parameter next to the `@rest>` name in `has_rest`.
    pub(crate) signature_is_rest: bool,
    /// The method is an instance method of a class (`method_rid_is_instance_method`,
    /// a scan of every type def), whose receiver a callback path supplies itself.
    pub(crate) is_instance_method: bool,
}

impl<'a> Interp<'a> {
    /// Whether `method_rid` declares a hidden leading receiver (`this`)
    /// parameter. Reads the recorded fact from the body header; for a cold
    /// path that has no prepared method to hand.
    pub(crate) fn method_declares_this(&self, method_rid: u32) -> bool {
        self.module
            .method_facts(method_rid)
            .is_some_and(|facts| facts.declares_this)
    }

    /// Whether `method_rid` is a closure whose last parameter is a rest
    /// parameter that a dynamic call packs.
    pub(crate) fn method_is_closure_rest(&self, method_rid: u32) -> bool {
        self.module
            .method_facts(method_rid)
            .is_some_and(|facts| facts.closure_rest)
    }

    /// The prepared form of `method_rid`, built on first use.
    ///
    /// `rid` 0 is not a method; it underflows to `usize::MAX` here, misses the
    /// `Vec` and is rejected by the cold path, which keeps the hit path a bounds
    /// check and a refcount bump.
    #[inline]
    pub(crate) fn prepared(&self, method_rid: u32) -> Result<Rc<PreparedMethod<'a>>, RunError> {
        if let Some(Some(found)) = self
            .prepared
            .borrow()
            .get((method_rid as usize).wrapping_sub(1))
        {
            return Ok(found.clone());
        }
        self.prepare(method_rid)
    }

    /// Build and cache the prepared form. Cold: once per method.
    #[cold]
    fn prepare(&self, method_rid: u32) -> Result<Rc<PreparedMethod<'a>>, RunError> {
        // Copied out of the field so the parsed body borrows the module for `'a`
        // rather than for this `&self`.
        let module: &'a zun_module::Module = self.module;
        let index = (method_rid as usize)
            .checked_sub(1)
            .ok_or(RunError::BadToken)?;
        let method = module
            .tables
            .method_defs
            .get(index)
            .ok_or(RunError::BadToken)?;
        if method.body_offset == u32::MAX {
            return Err(RunError::BadToken);
        }
        let body = read_body(&module.code, method.body_offset)
            .map_err(|e| RunError::Malformed(e.to_string()))?;
        let decoded = DecodedBody::build(body.code);
        // Both name-shaped facts come from the one place that knows how to
        // answer them: the body header, or the legacy name rule for a module
        // that predates it.
        let facts = module.method_facts(method_rid).unwrap_or_default();
        let prepared = Rc::new(PreparedMethod {
            has_rest: facts.closure_rest,
            declares_this: facts.declares_this,
            contains_yield: decoded.contains_yield(),
            signature_is_rest: zun_il::MethodSig::is_rest(&module.blobs, method.signature),
            is_instance_method: self.method_rid_is_instance_method(method_rid),
            starts_with_async_start: decoded.first_opcode() == Some(Opcode::AsyncStart),
            decoded,
            body,
        });
        let mut table = self.prepared.borrow_mut();
        if table.len() <= index {
            table.resize_with(index + 1, || None);
        }
        table[index] = Some(prepared.clone());
        Ok(prepared)
    }

    /// Drop every prepared method.
    ///
    /// `new Function` links through [`zun_module::Module::link`], which clones
    /// the live module and appends to the clone, so after it `self.module` is a
    /// *different* module: the rids it added are absent from the table (they
    /// would otherwise read as no facts at all) and the entries already in it
    /// borrow the previous, leaked module. The previous module stays alive, so
    /// an `Rc` a running frame still holds remains valid; only the table is
    /// emptied, and it refills on the next call to each method.
    pub(crate) fn forget_prepared_methods(&self) {
        self.prepared.borrow_mut().clear();
    }
}

/// Whether a call through a plain function value takes the shared fast path:
/// on unless `ZUN_T0_NO_FAST_INDIRECT` is set. Read once per process, when the
/// first interpreter is built, never per call.
pub(crate) fn fast_indirect_default() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ZUN_T0_NO_FAST_INDIRECT").is_none())
}

impl<'a> Interp<'a> {
    /// The prepared callee when a call through `handle` may take the fast
    /// indirect path, else `None` (the caller then runs the general path).
    ///
    /// Plain means a declared function or closure: not bound (which also covers
    /// a `withResolvers` settler), not a generator-method or built-in-method
    /// value ([`zun_core::FunctionHandle::is_plain`]), and a method whose own
    /// facts say it needs none of the dynamic-call machinery: no `@this`
    /// receiver, not an instance method, no rest parameter (by name or by
    /// signature), not a generator,
    /// not an async start. A handle carrying an environment must name a closure
    /// method and a handle without one must not, or the call is not the shape
    /// the general path prepends an environment for.
    ///
    /// Everything that is not a `Value::Function` (a function box, an
    /// `any`-carried callee, a proxy, a class descriptor) never reaches here:
    /// the caller matches on the value first.
    pub(crate) fn plain_callee(
        &self,
        handle: zun_core::FunctionHandle,
    ) -> Option<Rc<PreparedMethod<'a>>> {
        if !self.fast_indirect || !handle.is_plain() {
            return None;
        }
        let prepared = self.prepared(handle.method_rid()).ok()?;
        if prepared.declares_this
            || prepared.contains_yield
            || prepared.has_rest
            || prepared.signature_is_rest
            || prepared.is_instance_method
            || prepared.starts_with_async_start
            || handle.environment().is_some() != prepared.body.closure_env
        {
            return None;
        }
        Some(prepared)
    }
}

#[cfg(test)]
mod tests {
    //! The per-method facts agree with their independent derivations for every
    //! method of a module that exercises each of them, so a recorded flag cannot
    //! drift from the rule it replaced without this failing.

    use super::*;
    use crate::output::CaptureOutput;
    use zun_il::{decode_all, MethodSig};
    use zun_module::{BodyFacts, Module};

    const SOURCE: &str = r#"
function plain(a: number): number { return a + 1; }
function withRest(a: number, ...more: number[]): number { return a + more.length; }
function declared(this: any, a: any): any { return a; }
function* gen(): any { yield 1; yield 2; }
async function later(): Promise { return new Promise((res: any) => {}); }
class Box {
    value: number = 3;
    read(): number { return this.value; }
    static make(): number { return 4; }
    static withThis(): any { return this; }
    get twice(): number { return this.value * 2; }
}
function main(): void {
    let captured: number = 5;
    const arrow = (x: number): number => x + captured;
    const arrowRest = (...xs: any[]): any => xs.length + captured;
    const expr: any = function (this: any, y: any): any { return y; };
    const g: any = function* (): any { yield captured; };
    print(arrow(1));
    print(arrowRest(1, 2));
    print((expr as any)(1));
    print(plain(1) + withRest(1, 2) + new Box().read() + Box.make());
}
"#;

    /// The old name-and-scan derivations, written out independently of the
    /// code under test.
    struct Old {
        declares_this: bool,
        closure_rest: bool,
        closure_env: bool,
        contains_yield: bool,
        starts_with_async_start: bool,
        is_instance_method: bool,
    }

    fn old_derivation(module: &Module, rid: u32) -> Old {
        let method = &module.tables.method_defs[rid as usize - 1];
        let name = module.strings.get(method.name);
        let body = zun_module::read_body(&module.code, method.body_offset).unwrap();
        let instructions = decode_all(body.code).unwrap_or_default();
        let mut contains_yield = false;
        for instruction in &instructions {
            match instruction.opcode {
                Opcode::AsyncStart => break,
                Opcode::Yield => {
                    contains_yield = true;
                    break;
                }
                _ => {}
            }
        }
        let owned_by_a_class = module
            .tables
            .type_defs
            .iter()
            .any(|def| (def.method_start..def.method_end).contains(&rid));
        Old {
            declares_this: name.contains("@this"),
            closure_rest: name.ends_with("@rest>"),
            closure_env: name.starts_with("<closure"),
            contains_yield,
            starts_with_async_start: instructions.first().map(|i| i.opcode)
                == Some(Opcode::AsyncStart),
            is_instance_method: owned_by_a_class && !method.is_static && !name.starts_with('<'),
        }
    }

    fn compiled() -> Module {
        zun_compiler::compile_with_oxc(SOURCE, true).expect("compile the flag fixture")
    }

    fn with_bodies(module: &Module) -> Vec<u32> {
        (1..=module.tables.method_defs.len() as u32)
            .filter(|rid| module.tables.method_defs[*rid as usize - 1].body_offset != u32::MAX)
            .collect()
    }

    #[test]
    fn every_method_agrees_with_the_old_derivation() {
        let module = compiled();
        let mut output = CaptureOutput::default();
        let interp = crate::runner::bare_interp(&module, None, &mut output).unwrap();
        let mut seen = [0usize; 7];
        for rid in with_bodies(&module) {
            let old = old_derivation(&module, rid);
            let prepared = interp.prepared(rid).unwrap();
            let name = module.strings.get(module.tables.method_defs[rid as usize - 1].name);
            let at = format!("method {rid} `{name}`");
            assert_eq!(prepared.declares_this, old.declares_this, "declares_this, {at}");
            assert_eq!(prepared.has_rest, old.closure_rest, "closure rest, {at}");
            assert_eq!(prepared.body.closure_env, old.closure_env, "closure_env, {at}");
            assert_eq!(prepared.contains_yield, old.contains_yield, "generator, {at}");
            assert_eq!(
                prepared.starts_with_async_start, old.starts_with_async_start,
                "async start, {at}"
            );
            assert_eq!(prepared.is_instance_method, old.is_instance_method, "instance, {at}");
            // The signature rest marker is the other spelling of the same idea
            // and is read straight from the blob.
            let method = &module.tables.method_defs[rid as usize - 1];
            assert_eq!(
                prepared.signature_is_rest,
                MethodSig::is_rest(&module.blobs, method.signature),
                "signature rest, {at}"
            );
            // The compiler records the facts for every body it writes.
            assert!(prepared.body.facts.is_some(), "facts not recorded, {at}");
            for (slot, hit) in [
                prepared.declares_this,
                prepared.has_rest,
                prepared.signature_is_rest,
                prepared.body.closure_env,
                prepared.contains_yield,
                prepared.starts_with_async_start,
                prepared.is_instance_method,
            ]
            .into_iter()
            .enumerate()
            {
                seen[slot] += usize::from(hit);
            }
        }
        // A fixture that never sets a flag proves nothing about it.
        let labels = [
            "declares_this",
            "closure rest",
            "signature rest",
            "closure env",
            "generator",
            "async start",
            "instance method",
        ];
        for (label, count) in labels.iter().zip(seen) {
            assert!(count > 0, "the fixture exercises no `{label}` method");
        }
    }

    /// A module written before the facts were recorded has bit 7 clear on every
    /// body; the runtime must then answer exactly what the recorded flags say.
    #[test]
    fn a_module_without_recorded_facts_answers_the_same() {
        let recorded = compiled();
        let mut legacy = recorded.clone();
        for rid in with_bodies(&recorded) {
            let offset = recorded.tables.method_defs[rid as usize - 1].body_offset as usize;
            legacy.code[offset + 4] &= !0b1000_1100;
        }
        for rid in with_bodies(&recorded) {
            let before = recorded.method_facts(rid).unwrap();
            let after = legacy.method_facts(rid).unwrap();
            assert_eq!(before, after, "method {rid}");
            let body = zun_module::read_body(
                &legacy.code,
                legacy.tables.method_defs[rid as usize - 1].body_offset,
            )
            .unwrap();
            assert_eq!(body.facts, None, "bit 7 must read as unrecorded");
        }
        assert_ne!(
            recorded.method_facts(1),
            None::<BodyFacts>,
            "a known method answers"
        );
    }

    /// The flag, not the name, is what the runtime reads: a body that records
    /// `declares_this` is a receiver method whatever its name says.
    #[test]
    fn the_recorded_flag_wins_over_the_name() {
        let mut module = compiled();
        let rid = with_bodies(&module)
            .into_iter()
            .find(|rid| {
                let name = module.strings.get(module.tables.method_defs[*rid as usize - 1].name);
                !name.contains("@this") && !name.starts_with('<')
            })
            .expect("a method with a plain name");
        assert!(!module.method_facts(rid).unwrap().declares_this);
        let offset = module.tables.method_defs[rid as usize - 1].body_offset as usize;
        module.code[offset + 4] |= 0b1000_0100;
        assert!(module.method_facts(rid).unwrap().declares_this);
        let mut output = CaptureOutput::default();
        let interp = crate::runner::bare_interp(&module, None, &mut output).unwrap();
        assert!(interp.method_declares_this(rid));
        assert!(interp.prepared(rid).unwrap().declares_this);
    }
}
