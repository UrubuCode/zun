//! A typed-array element read is `undefined` outside the view, exactly as a
//! `number[]` element read is. Every consumer must see the same thing on both
//! element families (the `number[]` run is the oracle: sema types its reads the
//! same way) and on both tiers (Tier 0, and the JIT hook with threshold 2 after
//! a 200-iteration warm-up so the OSR region path runs too).
//!
//! The expected values are never written down here: they are whatever the same
//! program prints for a `number[]`, which matches `node` for every row below.

use zun_interp::{run_with, CaptureOutput};

/// One consumer: its label and a statement list over `a` (the array), `i` (the
/// index) and `k` (the iteration), printing through `show(label, value)` only on
/// the first and the last iteration so a 200-iteration loop stays readable.
const CONSUMERS: &[(&str, &str)] = &[
    ("raw", "show(\"raw\", k, a[i]);"),
    ("typeof", "show(\"typeof\", k, typeof a[i]);"),
    ("=== undefined", "show(\"=== undefined\", k, a[i] === undefined);"),
    ("concat", "show(\"concat\", k, \"x\" + a[i]);"),
    ("+ 1", "show(\"+ 1\", k, a[i] + 1);"),
    ("?? -1", "show(\"?? -1\", k, a[i] ?? -1);"),
    ("isNaN", "show(\"isNaN\", k, Number.isNaN(a[i]));"),
    ("json", "show(\"json\", k, JSON.stringify([a[i]]));"),
    ("template", "show(\"template\", k, `v=${a[i]}`);"),
    ("self !==", "show(\"self !==\", k, a[i] !== a[i]);"),
    ("local", "const b = a[i]; show(\"local\", k, b);"),
    ("local typeof", "const b = a[i]; show(\"local typeof\", k, typeof b);"),
    ("local === undefined", "const b = a[i]; show(\"local === undefined\", k, b === undefined);"),
    ("local v !== v", "const b = a[i]; show(\"local v !== v\", k, b !== b);"),
    ("local + 1", "const b = a[i]; show(\"local + 1\", k, b + 1);"),
    ("local ??", "const b = a[i]; show(\"local ??\", k, b ?? -1);"),
    ("neg", "show(\"neg\", k, -a[i]);"),
    ("bitor", "show(\"bitor\", k, a[i] | 0);"),
    ("bitxor", "show(\"bitxor\", k, (k ^ a[i]) * 3);"),
    ("lt", "show(\"lt\", k, a[i] < 1);"),
    ("eq number", "show(\"eq number\", k, a[i] === 2);"),
    ("sub", "show(\"sub\", k, a[i] - 1);"),
    ("max", "show(\"max\", k, Math.max(a[i], 1));"),
    ("sum", "let s = 0; s += a[i]; show(\"sum\", k, s);"),
    ("sum via local", "const b = a[i]; let s = 1; s += b; show(\"sum via local\", k, s);"),
    ("store u8", "const d = new Uint8Array(1); d[0] = a[i]; show(\"store u8\", k, d[0]);"),
    ("store f64", "const d = new Float64Array(1); d[0] = a[i]; show(\"store f64\", k, d[0]);"),
    ("index", "const t = [10, 20, 30, 40]; show(\"index\", k, t[a[i]]);"),
    ("ternary observed", "show(\"ternary observed\", k, a[i] > 1 ? a[i] : 10);"),
    ("ternary numeric", "let s = 1; s += a[i] > 1 ? a[i] : 10; show(\"ternary numeric\", k, s);"),
    ("ternary typeof", "show(\"ternary typeof\", k, typeof (k > 0 ? a[i] : 10));"),
    ("index typed", "const d = new Uint8Array(4); d[1] = 9; show(\"index typed\", k, d[a[i]]);"),
    ("index local", "const t = [10, 20, 30, 40]; const v = a[i]; show(\"index local\", k, t[v]);"),
    ("index store", "const d = new Uint8Array(4); d[a[i]] = 7; show(\"index store\", k, d[0] + d[1] + d[2] + d[3]);"),
    ("reassigned observed", "let m = a[0]; m = a[i]; show(\"reassigned observed\", k, m);"),
    ("reassigned typeof", "let m = a[0]; m = a[i]; show(\"reassigned typeof\", k, typeof m);"),
    ("reassigned numeric", "let m = a[0]; if (a[i] > m) m = a[i]; m += 1; m = m * 2; show(\"reassigned numeric\", k, m + 1);"),
    ("reassigned max", "let m = a[1]; m = a[i]; if (a[2] > m) m = a[2]; show(\"reassigned max\", k, m - 1);"),
];

const INDICES: [&str; 5] = ["0", "3", "4", "9", "-1"];

fn program(ctor: &str, ty: &str) -> String {
    let mut src = String::from(
        "function show(label: string, k: number, value: any): void {\n\
         \x20 if (k === 0 || k === 199) console.log(label, value);\n}\n",
    );
    for (n, (_, body)) in CONSUMERS.iter().enumerate() {
        src += &format!("function c{n}(a: {ty}, i: number, k: number): void {{ {body} }}\n");
    }
    src += &format!("function main(): void {{\n  {ctor}\n");
    for index in INDICES {
        src += &format!("  console.log(\"-- [{index}]\");\n");
        for n in 0..CONSUMERS.len() {
            src += &format!(
                "  {{ const i: number = {index}; for (let k = 0; k < 200; k++) c{n}(a, i, k); }}\n"
            );
        }
    }
    src + "}\nmain();\n"
}

fn run_both(src: &str) -> (Vec<String>, Vec<String>) {
    let bytes = zun_compiler::compile_with_oxc(src, true)
        .unwrap_or_else(|e| panic!("compiles: {e:?}\n{src}"))
        .write();
    let module = zun_vm::load(&bytes).unwrap();
    let mut plain = CaptureOutput::default();
    run_with(&module, &mut plain, None).expect("tier 0 runs");
    let mut hooked = CaptureOutput::default();
    zun_vm::execute_with(&bytes, &mut hooked).expect("hooked run");
    (plain.lines, hooked.lines)
}

fn typed(ty: &str, ctor: &str) -> (Vec<String>, Vec<String>) {
    run_both(&program(ctor, ty))
}

fn oracle() -> (Vec<String>, Vec<String>) {
    run_both(&program("const a: number[] = [1, 2, 3, 4];", "number[]"))
}

/// The typed array, on both tiers, prints what `number[]` prints.
fn check(ty: &str, ctor: &str) {
    let (tier0, hooked) = typed(ty, ctor);
    let (oracle_tier0, oracle_hooked) = oracle();
    assert_eq!(tier0, hooked, "{ty}: tiers disagree");
    assert_eq!(oracle_tier0, oracle_hooked, "number[]: tiers disagree");
    for (n, (typed_line, oracle_line)) in tier0.iter().zip(&oracle_tier0).enumerate() {
        assert_eq!(typed_line, oracle_line, "{ty}: line {n} differs from number[]");
    }
    assert_eq!(tier0.len(), oracle_tier0.len(), "{ty}: line count");
}

#[test]
fn uint8_array_reads_match_number_array() {
    check(
        "Uint8Array",
        "const a = new Uint8Array(4); a[0] = 1; a[1] = 2; a[2] = 3; a[3] = 4;",
    );
}

#[test]
fn uint16_array_reads_match_number_array() {
    check(
        "Uint16Array",
        "const a = new Uint16Array(4); a[0] = 1; a[1] = 2; a[2] = 3; a[3] = 4;",
    );
}

#[test]
fn uint32_array_reads_match_number_array() {
    check(
        "Uint32Array",
        "const a = new Uint32Array(4); a[0] = 1; a[1] = 2; a[2] = 3; a[3] = 4;",
    );
}

#[test]
fn float64_array_reads_match_number_array() {
    check(
        "Float64Array",
        "const a = new Float64Array(4); a[0] = 1; a[1] = 2; a[2] = 3; a[3] = 4;",
    );
}

/// The new native ids go through the binary format: emit, read back, verify (the
/// loader runs the verifier), and run. A cached `.zm` from before the natives
/// existed could not carry these ids, which is why the prelude cache is versioned.
#[test]
fn get_any_round_trips_through_the_module_format() {
    let src = "function f(a: Uint8Array, i: number): any { return a[i]; }\n\
               function main(): void { const a = new Uint8Array(2); a[1] = 7; \
               console.log(f(a, 1), f(a, 2)); }\nmain();\n";
    let bytes = zun_compiler::compile_with_oxc(src, true).expect("compiles").write();
    let reread = zun_module::Module::read(&bytes).expect("reads back").write();
    assert_eq!(bytes, reread, "emit -> read -> emit must be stable");
    let module = zun_vm::load(&bytes).expect("verifies");
    let mut out = CaptureOutput::default();
    run_with(&module, &mut out, None).expect("runs");
    assert_eq!(out.lines, vec!["7 undefined".to_string()]);
}
