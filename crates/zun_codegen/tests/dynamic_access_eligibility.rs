//! `lddyn` / `stdyn` have a Tier 1 lowering (a call into the interpreter's own arms),
//! so a method mixing typed and dynamic code is eligible with the bridge and only
//! then. The runtime equivalence of the lowering, which needs the VM's helper, lives
//! in `zun_vm` (`jit_bridge::tests`); this pins what is admitted and what is not.
mod common;
use common::*;

fn rid(module: &zun_module::Module, name: &str) -> u32 {
    module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == name)
        .unwrap_or_else(|| panic!("method `{name}` not found")) as u32
        + 1
}

fn bridged(module: &zun_module::Module) -> std::collections::HashSet<u32> {
    zun_codegen::eligible_methods_bridged(module, true)
}

#[test]
fn a_typed_and_dynamic_mix_is_eligible_with_the_bridge() {
    let module = compile(
        "function read(o: any, n: number): number { let s = 0; let i = 0; while (i < n) { s = s + (o.s as number); i = i + 1; } return s; }\n\
         function write(o: any, v: number): number { o.t = v; return v; }\n\
         function main(): number { return 0; }",
    );
    let eligible = bridged(&module);
    assert!(eligible.contains(&rid(&module, "read")), "named read");
    assert!(eligible.contains(&rid(&module, "write")), "named write");
}

#[test]
fn a_dynamic_access_needs_the_bridge() {
    let module = compile(
        "function read(o: any): number { return o.s as number; }\nfunction main(): number { return 0; }",
    );
    let read = rid(&module, "read");
    assert!(bridged(&module).contains(&read));
    assert!(
        !zun_codegen::eligible_methods_with_literals(&module, true).contains(&read),
        "without the host helper there is nothing to call"
    );
    assert!(
        !zun_codegen::eligible_methods_for_aot(&module).contains(&read),
        "an AOT image has no interpreter to answer the access"
    );
}

#[test]
fn a_bridged_result_with_an_any_consumer_is_eligible() {
    // `acc + o.s` on an `any` accumulator is an `addAny` builtin. It is declared
    // `[Opaque, Opaque] -> Opaque`, so the generic bridge lowers it, and its result
    // meets an `any` local -- a consumer that takes one. Both the access and the
    // consumer are admitted.
    //
    // This test asserted the opposite until the generic bridge landed: it was
    // written while `addAny` had no Tier 1 form at all, and nothing updated it, so
    // it sat red. The bridge made the method legitimately eligible.
    //
    // The refusal it used to pin is deliberately not re-pinned here. The obvious
    // replacement, a bridged result meeting a typed operator, is admitted by
    // whole-method eligibility and refused by the loop-region check -- an asymmetry
    // recorded in `known-drift.md` rather than frozen into a fixture.
    let module = compile(
        "function sum(o: any): number { let acc: any = 0; acc = acc + o.s; return acc as number; }\nfunction main(): number { return 0; }",
    );
    let sum = rid(&module, "sum");
    assert!(
        bridged(&module).contains(&sum),
        "the bridge lowers addAny and an any local consumes its result"
    );
}
