//! Tier 0 / Tier 1 equivalence for an object a callee returns, scalar-replaced
//! in the caller's frame.
//!
//! `zun_sema::scalar_literals` now also expands a call of a callee whose returned
//! expression is a plain data object literal (through `inline::LiteralCallees`),
//! but only for a binding it has proved local, so the allocation lands in the
//! caller's body only to disappear. The object is
//! replaced by one local per property exactly when every use of its binding is
//! a static-name read or write (the proof in `scalar_literals`); the loop that
//! held a `new.dynamic` -- pinned to Tier 0 -- becomes lowerable.
//!
//! Two kinds of assertion: `compiles` (the loop reaches native code and both
//! tiers agree) and `agrees` (both tiers answer as node does; used for every
//! observed result, whose call is kept, so no tier claim is made -- the claim
//! that the call survives lives in the `scalar_literals` unit tests).
//!
//! Every expected value was run through node on the same program.

use zun_interp::{run_with, CaptureOutput};

const OXC: &str = "//oxc\n";

fn compile(src: &str) -> Vec<u8> {
    if src.starts_with(OXC) {
        return zun_compiler::compile_with_oxc(src, true)
            .expect("compiles")
            .write();
    }
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    zun_ilgen::lower(&hir).write()
}

type Outcome = (Vec<String>, Result<(), String>);

fn run_plain(bytes: &[u8]) -> Outcome {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    let result = run_with(&module, &mut out, None)
        .map(|_| ())
        .map_err(|e| format!("{e:?}"));
    (out.lines, result)
}

fn run_hooked(bytes: &[u8]) -> (Outcome, u64, u64) {
    let mut out = CaptureOutput::default();
    let (result, transfers, deopts) = match zun_vm::execute_with_osr_counts(bytes, &mut out, 2) {
        Ok((_, transfers, deopts)) => (Ok(()), transfers, deopts),
        Err(e) => (Err(format!("{e:?}")), 0, 0),
    };
    ((out.lines, result), transfers, deopts)
}

fn run_both(name: &str, src: &str) -> (Vec<String>, u64, u64) {
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    let (hooked, transfers, deopts) = run_hooked(&bytes);
    assert_eq!(plain, hooked, "{name}: the hooked run differs from Tier 0");
    (plain.0, transfers, deopts)
}

fn compiles(name: &str, src: &str, want: &[&str]) {
    let (lines, transfers, deopts) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
    assert!(
        transfers > 0,
        "{name}: the loop never reached native code -- the callee's allocation \
         should have been proved local and removed"
    );
    assert_eq!(deopts, 0, "{name}: the loop must not deopt");
}

fn agrees(name: &str, src: &str, want: &[&str]) {
    let (lines, _, _) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
}

/// A 3000-iteration loop in `main` that binds `p = mk(i)` and runs `body`.
fn hot_loop(body: &str) -> String {
    format!(
        "function mk(x: number) {{ return {{ x: x, y: x * 2 }}; }}\n\
         function take(v: any): number {{ return 1; }}\n\
         function main() {{\n\
           let a = 0;\n\
           let i = 0;\n\
           let n = 3000;\n\
           while (i < n) {{ const p = mk(i); {body} i = i + 1; }}\n\
           print(a);\n\
         }}"
    )
}

/// Read by name only: the callee's literal is inlined, scalar-replaced, and the
/// loop compiles. node: sum of 3i over 0..3000 = `13495500`.
#[test]
fn an_object_returned_by_a_callee_and_read_by_name_compiles() {
    compiles(
        "returned and read",
        &hot_loop("a = a + p.x + p.y;"),
        &["13495500"],
    );
}

/// Written by name, then read. node: `21000`.
#[test]
fn a_returned_object_written_by_name_keeps_the_written_value() {
    compiles(
        "written then read",
        &hot_loop("p.x = 7; a = a + p.x;"),
        &["21000"],
    );
}

/// The control: an aliased result keeps its call (and the allocation inside the
/// callee), so the loop is *not* made to hold a `new.dynamic`; it still runs
/// and answers as node does. The tier claim lives in `scalar_literals`' unit
/// tests, which assert the call survives. node: `4498500`.
#[test]
fn an_aliased_returned_object_still_answers_correctly() {
    agrees("aliased", &hot_loop("const q = p; a = a + q.x;"), &["4498500"]);
    compiles("read", &hot_loop("a = a + p.x;"), &["4498500"]);
}

/// Identity and passing are observations. node: `3000`.
#[test]
fn a_compared_or_passed_returned_object_stays_an_object() {
    agrees(
        "identity",
        &hot_loop("const q = p; if (q === p) { a = a + 1; }"),
        &["3000"],
    );
    agrees("passed", &hot_loop("a = a + take(p);"), &["3000"]);
}

/// A computed read has no static name. node: `4498500`.
#[test]
fn a_computed_read_of_a_returned_object_stays_an_object() {
    agrees(
        "computed",
        &hot_loop("const k = \"x\"; a = a + p[k];"),
        &["4498500"],
    );
}

/// Whole-value observations through the prelude, both tiers and node agree.
#[test]
fn an_enumerated_returned_object_answers_as_an_object() {
    agrees(
        "enumeration",
        "//oxc\nfunction mk(x: number) { return { b: x, a: x + 1 }; }\n\
         const o = mk(1);\n\
         console.log(Object.keys(o).join(\",\"));\n\
         console.log(JSON.stringify(o));\n\
         console.log(JSON.stringify([mk(2)]));\n\
         console.log(String(mk(3) === mk(3)));\n",
        &["b,a", "{\"b\":1,\"a\":2}", "[{\"b\":2,\"a\":3}]", "false"],
    );
}

/// An object live across a `try` boundary survives the unwind. node: `caught34`.
#[test]
fn a_returned_object_survives_an_unwind() {
    agrees(
        "try/catch",
        "//oxc\nfunction mk(x: number) { return { x: x, y: x * 2 }; }\n\
         function across(n: number): string {\n\
           const o = mk(n);\n\
           let log = \"\";\n\
           try { o.x = o.x + 1; if (n > 0) { throw new Error(\"x\"); } o.y = 0; }\n\
           catch (_e) { log += \"caught\"; }\n\
           return log + String(o.x) + String(o.y);\n\
         }\n\
         console.log(across(2));\n\
         console.log(across(0));\n",
        &["caught34", "10"],
    );
}
