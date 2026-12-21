//! Slice 2 of the module-JIT/OSR epic (docs/design/module-jit-osr.md):
//! loop-region eligibility. A method whose body is not eligible as a whole can
//! still have a hot loop region that is; `loop_region_eligible` is the gate the
//! OSR entry compiler (slice 3) will consume.

mod common;

use zun_module::Module;

/// RID of the first method named `name`.
fn rid_of(module: &Module, name: &str) -> u32 {
    module
        .tables
        .method_defs
        .iter()
        .position(|m| module.strings.get(m.name) == name)
        .map(|index| index as u32 + 1)
        .unwrap_or_else(|| panic!("no method named {name}"))
}

/// The target PC of the first backedge in a method body (the loop header).
fn first_backedge_target(module: &Module, rid: u32) -> usize {
    let method = &module.tables.method_defs[rid as usize - 1];
    let body = zun_module::read_body(&module.code, method.body_offset).expect("body");
    let instrs = zun_il::decode_all(body.code).expect("decode");
    let mut offset = 0usize;
    for instr in &instrs {
        let next = offset + instr.encoded_len();
        if let zun_il::Operand::Branch(displacement) = instr.operand {
            let target = next as i64 + i64::from(displacement);
            if target >= 0 && (target as usize) < offset {
                return target as usize;
            }
        }
        offset = next;
    }
    panic!("no backedge in method {rid}");
}

#[test]
fn pure_numeric_loop_region_is_eligible() {
    let module = common::compile(
        "function run(n: number): number { \
           let s: number = 0; \
           for (let i: number = 0; i < n; i = i + 1) { s = s + i * 2; } \
           return s; \
         } \
         function main(): number { return run(10); }",
    );
    let rid = rid_of(&module, "run");
    let header = first_backedge_target(&module, rid);
    assert!(
        zun_codegen::loop_region(&module, rid, header).is_some(),
        "loop region should resolve"
    );
    assert!(
        zun_codegen::loop_region_eligible(&module, rid, header),
        "a pure f64 loop region must be JIT-eligible"
    );
}

#[test]
fn loop_region_with_dynamic_op_is_ineligible() {
    // The loop body calls console.log — a dynamic builtin outside the typed JIT
    // subset — so the region is not eligible even though the arithmetic is.
    let module = common::compile(
        "function run(n: number): void { \
           for (let i: number = 0; i < n; i = i + 1) { console.log(i); } \
         } \
         function main(): void { run(3); }",
    );
    let rid = rid_of(&module, "run");
    let header = first_backedge_target(&module, rid);
    assert!(
        !zun_codegen::loop_region_eligible(&module, rid, header),
        "a loop region containing a dynamic call must not be eligible"
    );
}

#[test]
fn eligible_loop_region_inside_ineligible_entry() {
    // `<main>` carries dynamic head/tail (statics init, console.log) and is not
    // eligible as a whole, yet its numeric loop region is — exactly the case
    // OSR targets.
    let module = common::compile(
        "let sum: number = 0; \
         for (let i: number = 0; i < 1000; i = i + 1) { sum = sum + i; } \
         console.log(\"sum=\" + sum);",
    );
    let entry = module.entry_point.expect("entry point").rid();
    let whole_method_eligible = zun_codegen::eligible_methods(&module).contains(&entry);
    assert!(
        !whole_method_eligible,
        "the module entry is not eligible as a whole (dynamic head/tail)"
    );
    let header = first_backedge_target(&module, entry);
    assert!(
        zun_codegen::loop_region_eligible(&module, entry, header),
        "the entry's numeric loop region must be eligible"
    );
}

// ---------------------------------------------------------------------------
// A closure's environment cannot arrive at an OSR entry.
// ---------------------------------------------------------------------------

/// The shape the guard exists for: the closure is made **before** the loop and
/// only called inside it, so `op_make_closure`'s refusal to lower `mkclosure`
/// inside an OSR region never fires, and the entry prologue would define the
/// `Function` local's environment as the constant 0 — "no environment", which
/// for a closure means its captures are read off nothing.
///
/// Today the region is *also* refused because `zun_sema` types every closure as
/// `DYNAMIC_FUNCTION`, so the `call.indirect` token is rid 0. That is why this
/// asserts on `loop_region_rejections` (every reason) rather than on
/// `loop_region_eligible`: the guard has to be the reason that *survives* the
/// stage which makes the token concrete, and a test that only checked
/// ineligibility would still pass with the guard deleted.
#[test]
fn a_closure_call_in_a_loop_region_is_refused_for_its_osr_environment() {
    let module = common::compile(
        "function run(n: number, rounds: number): number { \
           const add = (v: number): number => v + n; \
           let s: number = 0; \
           for (let i: number = 0; i < rounds; i = i + 1) { s = s + add(i); } \
           return s; \
         } \
         function main(): number { return run(3, 10); }",
    );
    let rid = rid_of(&module, "run");
    let header = first_backedge_target(&module, rid);
    let reasons = zun_codegen::loop_region_rejections(&module, rid, header);
    assert!(
        reasons
            .iter()
            .any(|why| why.contains("cannot be re-entered at an OSR entry")),
        "a loop region in a closure-making method must be refused for its \
         environment, got {reasons:?}"
    );
    assert!(
        !zun_codegen::loop_region_eligible(&module, rid, header),
        "and therefore the region is not eligible"
    );
}

/// The control, and the reason the guard tests `MakeClosure` rather than any
/// function value: `const add = addTop` lowers to `ldftn` + `stloc`, a
/// `Function` local whose environment genuinely *is* 0, so
/// a one-word OSR entry re-enters it correctly. Refusing this would cost the one
/// function-value loop shape that compiles today — measured at 492 ms against
/// 1755 ms for the arrow above (2M iterations, release).
#[test]
fn a_plain_function_value_in_a_loop_region_keeps_its_osr_entry() {
    let module = common::compile(
        "function addTop(v: number): number { return v + 3; } \
         function run(rounds: number): number { \
           const add = addTop; \
           let s: number = 0; \
           for (let i: number = 0; i < rounds; i = i + 1) { s = s + add(i); } \
           return s; \
         } \
         function main(): number { return run(10); }",
    );
    let rid = rid_of(&module, "run");
    let header = first_backedge_target(&module, rid);
    let reasons = zun_codegen::loop_region_rejections(&module, rid, header);
    assert!(
        !reasons
            .iter()
            .any(|why| why.contains("cannot be re-entered at an OSR entry")),
        "a plain function value carries no environment to lose, got {reasons:?}"
    );
}

/// The over-refusal this used to pin is gone, and the reason it was defensible
/// has expired.
///
/// It asserted that a closure *anywhere* in the method refuses the region, and
/// its comment justified the breadth by saying the narrow rule — key on a
/// `Function`-kind local the region reads — "would also never fire", because
/// sema erased every closure to `DYNAMIC_FUNCTION` and such a local was an
/// `any`. That was true when it was written (`7fb371e6`, 2026-12-14) and stopped
/// being true two days later: `8b2999bd` added `zun_sema`'s `concrete_closure`
/// pass, which retypes a closure local to its own index when every mention is
/// the `let` and its calls, and `zun_ilgen` then stamps that local
/// `JitKind::Function`. So the narrow rule fires now, and the guard keys on it.
///
/// Measured over the 324 fixtures in `tests/`: 507 closure refusals became 33,
/// and 45 loops reaching native code became 64.
///
/// What still refuses, and is pinned by the test above this one, is a closure
/// the region actually reads — there the entry really would hand the body an
/// environment of 0. Only the loop that never touches it is admitted.
#[test]
fn a_closure_a_loop_never_calls_no_longer_refuses_the_region() {
    let module = common::compile(
        "function run(n: number, rounds: number): number { \
           const unused = (v: number): number => v + n; \
           let s: number = 0; \
           for (let i: number = 0; i < rounds; i = i + 1) { s = s + i * 2; } \
           return s + unused(1); \
         } \
         function main(): number { return run(3, 10); }",
    );
    let rid = rid_of(&module, "run");
    let header = first_backedge_target(&module, rid);
    let why = zun_codegen::loop_region_rejections(&module, rid, header);
    assert!(
        !why.iter().any(|why| why.contains("re-entered at an OSR entry")),
        "a closure the loop never reads must not refuse the region: {why:?}"
    );
}
