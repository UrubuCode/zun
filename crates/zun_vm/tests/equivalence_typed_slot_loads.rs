//! Tier 0 / Tier 1 equivalence for what a typed class-field slot **hands out**.
//!
//! The sibling of `equivalence_typed_slot_stores.rs`. That change made typed
//! slot *stores* total (`value::slot_fit`); the loads were not covered, and a
//! reference-typed slot decodes absence as the null reference, so every
//! consumer of one received a `Value::Null` it was not written for:
//!
//! ```text
//! class B0 { xs: number[]; }
//! class T extends B0 { xs: number[]; }
//! new T().xs.length
//!   -> panicked at crates/zun_interp/src/value.rs: expected object, found Null
//! ```
//!
//! Ordinary TypeScript, and it killed the process. The field has to be declared
//! on both a base and a derived class of one chain to reach it: a single
//! declaration is widened to a dynamic slot by
//! `zun_sema::unset_fields::may_be_unset`, and the dynamic route already threw
//! correctly. The pair is the reproducer, not the thing under test.
//!
//! Every array arm now takes its receiver through `value::field_receiver` and
//! reports a non-object as the `TypeError` node throws, built by the one
//! `proto_methods::member_access_message` the field arms and the JIT's
//! null-dereference raise already used.
//!
//! **One divergence from node runs through every fixture here**: node says
//! `undefined` where Zun says `null`, because a reference slot encodes absence
//! as address zero and decodes it as `Value::Null`. That is a layout decision,
//! recorded in `docs/refactor-findings.md`, and deliberately not part of this
//! change -- the claim here is that nothing aborts and that the wording is
//! otherwise node's. Each fixture names node's answer.
//!
//! Tier 1 does not reach these arms: `zun_codegen::eligible::field_jit_ok`
//! admits `Num | Bool | Object | String` and not `Array`, so a method touching
//! an array field is refused compilation (verified with `ZUN_JIT_TRACE=1`).
//! The fixtures still run on both paths, so that stays true by measurement
//! rather than by assumption.

use zun_interp::{run_with, CaptureOutput};

/// Standard TS through the OXC front end: these programs need `try`/`catch`,
/// `Map`, `Set` and class inheritance, none of which the subset parser has.
const OXC: &str = "//oxc\n";

fn compile(src: &str) -> Vec<u8> {
    zun_compiler::compile_with_oxc(src, true)
        .expect("compiles")
        .write()
}

/// What a run observably did: its printed lines and how it ended.
type Outcome = (Vec<String>, Result<(), String>);

/// A failure reduced to its cause (see the stores file: the two entry points
/// wrap and attribute a failure differently).
fn failure(text: String) -> String {
    let start = text.find("cause: ").map(|at| at + "cause: ".len());
    match (start, text.find(", method:")) {
        (Some(start), Some(end)) if start < end => text[start..end].to_owned(),
        _ => text,
    }
}

fn run_plain(bytes: &[u8]) -> Outcome {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    let result = run_with(&module, &mut out, None)
        .map(|_| ())
        .map_err(|e| failure(format!("{e:?}")));
    (out.lines, result)
}

fn run_hooked(bytes: &[u8]) -> Outcome {
    let mut out = CaptureOutput::default();
    let result = match zun_vm::execute_with(bytes, &mut out) {
        Ok(_) => Ok(()),
        Err(e) => Err(failure(format!("{e:?}"))),
    };
    (out.lines, result)
}

/// Run `src` interpreted and with the JIT bridged; both must agree and print
/// `want`. The program must not fail: a caught `TypeError` is the point, an
/// uncaught failure or an abort is not.
fn agrees(name: &str, src: &str, want: &[&str]) {
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    let hooked = run_hooked(&bytes);
    assert_eq!(plain, hooked, "{name}: the JIT run differs from Tier 0");
    assert_eq!(plain.1, Ok(()), "{name}: the program must not fail");
    assert_eq!(plain.0, want, "{name}: unexpected output");
}

/// A class pair declaring `decl` on both ends of the chain (which is what keeps
/// the slot typed), an instance that never assigns it, and one `try`-guarded
/// probe per expression.
fn probe(decl: &str, exprs: &[&str]) -> String {
    let mut src = format!(
        "{OXC}class B0 {{ {decl} }}\n\
         class T extends B0 {{ {decl} }}\n\
         const t = new T();\n"
    );
    for expr in exprs {
        src.push_str(&format!(
            "try {{ console.log(String({expr})); }} \
             catch (e: any) {{ console.log(e.name + \": \" + e.message); }}\n"
        ));
    }
    src
}

// ---------------------------------------------------------------------------
// `number[]` -- the reproducer and the arms it reaches.
// ---------------------------------------------------------------------------

/// **The case this change exists for.** node:
/// `TypeError: Cannot read properties of undefined (reading 'length')`.
#[test]
fn length_of_a_null_array_slot_throws_instead_of_aborting() {
    agrees(
        "length of a null array slot",
        &probe("xs: number[];", &["t.xs.length"]),
        &["TypeError: Cannot read properties of null (reading 'length')"],
    );
}

/// An element read and an element write name the index, as node does:
/// `(reading '0')` and `Cannot set properties of undefined (setting '0')`.
#[test]
fn an_element_access_on_a_null_array_slot_names_the_index() {
    agrees(
        "element read on a null array slot",
        &probe("xs: number[];", &["t.xs[0]"]),
        &["TypeError: Cannot read properties of null (reading '0')"],
    );
    agrees(
        "element write on a null array slot",
        &probe("xs: number[];", &["(t.xs[0] = 7)"]),
        &["TypeError: Cannot set properties of null (setting '0')"],
    );
}

/// `push` and `pop` have their own opcodes and their own receiver read. node:
/// `(reading 'push')` / `(reading 'pop')` on `undefined`.
#[test]
fn push_and_pop_on_a_null_array_slot_name_the_method() {
    agrees(
        "push on a null array slot",
        &probe("xs: number[];", &["t.xs.push(1)"]),
        &["TypeError: Cannot read properties of null (reading 'push')"],
    );
    agrees(
        "pop on a null array slot",
        &probe("xs: number[];", &["t.xs.pop()"]),
        &["TypeError: Cannot read properties of null (reading 'pop')"],
    );
}

/// `string[]` and `Array<T>` are the same slot kind (`FIELD_ARRAY`) under
/// another spelling, so they answer the same. node names `undefined`.
#[test]
fn the_other_array_spellings_answer_the_same() {
    agrees(
        "length of a null string[] slot",
        &probe("ys: string[];", &["t.ys.length", "t.ys[1]"]),
        &[
            "TypeError: Cannot read properties of null (reading 'length')",
            "TypeError: Cannot read properties of null (reading '1')",
        ],
    );
    agrees(
        "length of a null Array<number> slot",
        &probe("zs: Array<number>;", &["t.zs.length", "t.zs[1]"]),
        &[
            "TypeError: Cannot read properties of null (reading 'length')",
            "TypeError: Cannot read properties of null (reading '1')",
        ],
    );
}

// ---------------------------------------------------------------------------
// The routes that do not reach node's wording, pinned as they are.
// ---------------------------------------------------------------------------

/// An array method that is a **builtin call** rather than its own opcode
/// (`join`, `map`, and the rest of the array surface) answers
/// `invalid argument to built-in function`: catchable, which is all this change
/// claims, but not node's text. node:
/// `Cannot read properties of undefined (reading 'join')` / `(reading 'map')`.
///
/// The member name is not available where the message is built
/// (`builtins::execute_builtin` has the native's id, and the receiver has
/// already been popped by the time the failure surfaces) -- see the comment
/// there and `docs/refactor-findings.md`.
#[test]
fn an_array_method_on_the_builtin_route_throws_without_naming_the_member() {
    agrees(
        "join and map on a null array slot",
        &probe(
            "xs: number[];",
            &["t.xs.join(\",\")", "t.xs.map((x: number) => x + 1).length"],
        ),
        &[
            "TypeError: invalid argument to built-in function",
            "TypeError: invalid argument to built-in function",
        ],
    );
}

/// A `Map` or `Set` member goes through the same builtin route, so it answers
/// the same. node: `Cannot read properties of undefined (reading 'get')`,
/// `(reading 'size')`, `(reading 'add')`.
#[test]
fn a_map_or_set_member_on_a_null_slot_throws_without_naming_the_member() {
    agrees(
        "Map members on a null slot",
        &probe("m: Map<string, number>;", &["t.m.get(\"k\")", "t.m.size"]),
        &[
            "TypeError: invalid argument to built-in function",
            "TypeError: invalid argument to built-in function",
        ],
    );
    agrees(
        "Set members on a null slot",
        &probe("s: Set<number>;", &["t.s.has(1)", "t.s.add(1)"]),
        &[
            "TypeError: invalid argument to built-in function",
            "TypeError: invalid argument to built-in function",
        ],
    );
}

/// `for...of` over a null array slot. This used to answer
/// `invalid argument to built-in function` as well, from `arrayIteratorNew`'s
/// `BadToken`; it now says `value is not iterable`, the wording the engine
/// already uses for the same condition elsewhere (`runtime_iter`, `mapset`,
/// `generator`). node names the expression -- `TypeError: t.xs is not
/// iterable` -- which is source text Tier 0 does not carry.
#[test]
fn for_of_over_a_null_array_slot_says_it_is_not_iterable() {
    agrees(
        "for...of over a null array slot",
        &format!(
            "{OXC}class B0 {{ xs: number[]; }}\n\
             class T extends B0 {{ xs: number[]; }}\n\
             const t = new T();\n\
             try {{ let n = 0; for (const x of t.xs) {{ n = n + x; }} \
             console.log(String(n)); }} \
             catch (e: any) {{ console.log(e.name + \": \" + e.message); }}\n"
        ),
        &["TypeError: value is not iterable"],
    );
}

/// A call through a null function-typed field. node names the receiver
/// expression (`TypeError: t.f is not a function`); Zun names the member
/// (`f is not a function`). Same class, same condition, one word of context
/// short -- pinned so it is a measured divergence rather than an unknown.
#[test]
fn a_call_through_a_null_function_typed_field_is_not_a_function() {
    agrees(
        "call through a null function-typed field",
        &probe("f: () => number;", &["t.f()"]),
        &["TypeError: f is not a function"],
    );
}

// ---------------------------------------------------------------------------
// A class reference, and a call through one.
// ---------------------------------------------------------------------------

/// A property read through a null class-reference field was already total (the
/// field arms go through `value::field_receiver`); pinned here so the family is
/// covered by one file. node: `(reading 'n')` on `undefined`.
#[test]
fn a_property_read_through_a_null_class_reference_throws() {
    agrees(
        "property through a null class reference",
        &format!(
            "{OXC}class D {{ n: number = 1; m(): number {{ return this.n; }} \
             r(...rest: number[]): number {{ return rest.length; }} }}\n\
             class B0 {{ c: D; }}\n\
             class T extends B0 {{ c: D; }}\n\
             const t = new T();\n\
             try {{ console.log(String(t.c.n)); }} \
             catch (e: any) {{ console.log(e.name + \": \" + e.message); }}\n\
             try {{ console.log(String(t.c.m())); }} \
             catch (e: any) {{ console.log(e.name + \": \" + e.message); }}\n\
             try {{ console.log(String(t.c.r(1, 2))); }} \
             catch (e: any) {{ console.log(e.name + \": \" + e.message); }}\n"
        ),
        &[
            "TypeError: Cannot read properties of null (reading 'n')",
            "TypeError: Cannot read properties of null (reading 'm')",
            "TypeError: Cannot read properties of null (reading 'r')",
        ],
    );
}
