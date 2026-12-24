//! What a module-scope binding's *storage* must not change about its meaning.
//!
//! A top-level `let`/`const` is a local of the module entry that is also
//! mirrored into the realm global store, so function bodies can read it by
//! name. Sema replaces that mirror for some bindings -- with the literal
//! itself, or with a static field of the synthetic `<Module>` type -- and each
//! replacement is observable from more places than the read it optimises:
//! through `globalThis`, through `delete`, through `eval`, and before the
//! initializer has run at all.
//!
//! Each test below names what node answers. Where Zun differs, it says so
//! rather than reading as an endorsement: the point is that a future change to
//! the storage shows up here as a diff.

mod common;
use common::*;

#[test]
fn a_folded_module_binding_is_not_a_property_of_globalthis() {
    // A module `let`/`const` is not a property of the global object, whatever
    // its storage. Node: undefined, 7.
    assert_eq!(
        run_source(
            "let K = 7;\n\
             const C = true;\n\
             function read(): number { return K; }\n\
             print(typeof (globalThis as any).K);\n\
             print(read());"
        ),
        ["undefined", "7"]
    );
}

#[test]
fn a_folded_module_binding_survives_deleting_its_globalthis_mirror() {
    // `delete globalThis.K` cannot affect a module binding: node answers 7.
    // Before the fold the read was a realm-store lookup, so deleting the
    // mirror made it answer `undefined`; folding the read is what makes this
    // agree with node.
    assert_eq!(
        run_source(
            "let K = 7;\n\
             function read(): number { return K; }\n\
             delete (globalThis as any).K;\n\
             print(read());"
        ),
        ["7"]
    );
}

#[test]
fn a_static_field_module_binding_shares_one_value_with_every_scope() {
    // The field is the binding's storage, so a write from one function is seen
    // by another function and by module scope. Node: 3, 3.
    assert_eq!(
        run_source(
            "let K = 1;\n\
             function bump(): void { K = K + 1; }\n\
             function read(): number { return K; }\n\
             bump();\n\
             bump();\n\
             print(read());\n\
             print(K);"
        ),
        ["3", "3"]
    );
}

#[test]
fn a_static_field_module_binding_is_not_a_property_of_globalthis() {
    // A binding that lives in `<Module>` writes no realm entry, so
    // `globalThis.K` answers `undefined` -- which is what node answers for a
    // module `let`. A realm-mirrored binding still leaks its value (see
    // `a_folded_module_binding_is_still_mirrored_onto_globalthis`), so this is
    // the one storage shape that does not.
    assert_eq!(
        run_source(
            "let K = 1;\n\
             function bump(): void { K = K + 1; }\n\
             bump();\n\
             print(typeof dynamic_get(globalThis, \"K\"));\n\
             print(K);"
        ),
        ["undefined", "2"]
    );
}

#[test]
fn a_module_binding_cannot_be_reached_by_name_from_a_generated_function() {
    // `new Function` bodies are compiled in global scope, where a module
    // binding is out of scope: node throws a ReferenceError for both spellings
    // and so does Zun, whether the binding is realm-mirrored or lives in a
    // static. This is the dynamic-lookup exposure, and neither storage shape
    // widens or narrows it.
    for binding in ["let K = 1;", "let K: number = 1;"] {
        let error = run_source_expect_error(&format!(
            "{binding}\n\
             function bump(): void {{ K = K + 1; }}\n\
             bump();\n\
             const generated: any = new Function(\"return K;\");\n\
             print(generated() as number);"
        ));
        assert!(error.contains("ReferenceError"), "{binding}: {error}");
    }
}

#[test]
fn a_module_binding_read_before_its_initializer_does_not_throw() {
    // The temporal dead zone: node throws a ReferenceError for every line
    // below. Tier 0 implements no TDZ for a module binding read from inside a
    // function, and the answer it gives instead depends on the storage:
    //
    //   realm store (nothing proved)   -> `undefined`, the unset entry
    //   folded literal                 -> the literal
    //   `<Module>` static (unwritten)   -> `undefined` in Tier 0, and the `f64`
    //                                     0.0 in Tier 1 (the two tiers
    //                                     disagree; see
    //                                     `zun_codegen/tests/
    //                                     equivalence_module_bindings.rs`)
    //
    // The second and third answers predate this change -- the annotated
    // spellings `let K: number = 7` and `let K: number = 1` already gave them,
    // and so does a plain `class Holder { static seed: number = 2.0 }`. Pinned
    // here so a real TDZ for module bindings lands as a visible diff rather
    // than a silent one. Note the declared `number` return of `peek` does not
    // stop `undefined` coming out: that is the same hole.
    assert_eq!(
        run_source(
            "function peek(): number { return K; }\n\
             print(peek());\n\
             let K = 7;\n\
             print(peek());"
        ),
        ["7", "7"],
        "a folded binding answers its literal"
    );
    assert_eq!(
        run_source(
            "function peek(): number { return K; }\n\
             function bump(): void { K = K + 1; }\n\
             print(peek());\n\
             let K = 7;\n\
             bump();\n\
             print(peek());"
        ),
        ["undefined", "8"],
        "an unwritten <Module> static answers undefined in Tier 0"
    );
    assert_eq!(
        run_source(
            "function peek(): any { return K; }\n\
             function set(s: string): void { K = s; }\n\
             print(typeof peek());\n\
             let K = 7;\n\
             print(typeof peek());"
        ),
        ["undefined", "number"],
        "an unset realm entry answers undefined"
    );
}

// ------------------------------------------- writes the storage proof must see
//
// The two unannotated mechanisms rest on enumerating every assignment to the
// binding. Each program below writes it from a position the walk reached only
// after this change; before, the binding folded to its literal and the read
// answered the wrong number.

#[test]
fn a_write_inside_a_template_interpolation_is_seen_by_every_read() {
    // Node answers 2 and "2". The interpolation is an expression inside a
    // template literal, a position no walk over statement lists visits, so the
    // fold used to answer 1 here.
    assert_eq!(
        run_with_std(
            "let K = 1;\n\
             function read(): number { return K; }\n\
             const s: string = `${K = 2}`;\n\
             print(read());\n\
             print(s);"
        ),
        ["2", "2"]
    );
}

#[test]
fn a_write_in_a_nested_arrow_parameter_default_is_seen_by_every_read() {
    // Node answers 2. A parameter default of a function *expression* is not in
    // its body's statement list, and the walk's closure arm only entered the
    // body.
    assert_eq!(
        run_with_std(
            "let K = 1;\n\
             function read(): number { return K; }\n\
             const set: any = (a: any = (K = 2)): any => a;\n\
             set();\n\
             print(read());"
        ),
        ["2"]
    );
}

#[test]
fn a_top_level_destructure_rebinding_the_name_is_what_a_read_answers() {
    // `var K = 1; var [K] = ["text"];` declares one binding twice, so the
    // literal of the first declaration is not what a read answers: node says
    // `text`. The markers cannot say which declaration a write reached, so a
    // name more than one top-level statement declares is refused outright.
    assert_eq!(
        run_with_std(
            "var K = 1;\n\
             function read(): any { return K; }\n\
             var [K] = [\"text\"];\n\
             print(read() as string);"
        ),
        ["text"]
    );
}

#[test]
fn a_write_through_eval_is_seen_by_every_read() {
    // `eval` takes a string, so no walk over the AST can enumerate what it
    // writes. Both unannotated mechanisms are refused for a program that
    // mentions `eval(` or `Function(` at all -- the same gate that keeps every
    // realm mirror -- which is what lets this answer node's 2.
    assert_eq!(
        run_with_std(
            "let K = 1;\n\
             function read(): number { return K; }\n\
             eval(\"K = 2\");\n\
             print(read());"
        ),
        ["2"]
    );
}

#[test]
fn a_prelude_declared_name_keeps_one_value_across_scopes() {
    // `count` is a local of several prelude functions. The marker walk reads
    // the whole compiled source, so those locals used to refuse the user's
    // binding of that name; the prelude's markers are now kept apart. Node
    // answers 3, 3 -- the same as `K` in
    // `a_static_field_module_binding_shares_one_value_with_every_scope`, which
    // is the point: the storage must not depend on the name.
    assert_eq!(
        run_with_std(
            "let count = 1;\n\
             function bump(): void { count = count + 1; }\n\
             function read(): number { return count; }\n\
             bump();\n\
             bump();\n\
             print(read());\n\
             print(count);"
        ),
        ["3", "3"]
    );
}

#[test]
fn a_closure_above_the_declaration_writes_the_binding_the_module_reads() {
    // An object-literal method is nested in no function, and the name is not in
    // scope where it is written. Node: 1, 0, 1.
    assert_eq!(
        run_source(
            "const o = { bump() { calls++; } };\n\
             let calls = 0;\n\
             o.bump();\n\
             print(calls);\n\
             calls = 0;\n\
             print(calls);\n\
             o.bump();\n\
             print(calls);"
        ),
        ["1", "0", "1"]
    );
}
