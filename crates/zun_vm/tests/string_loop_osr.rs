//! String locals in a hot loop: the loop is transferred to native code (OSR) or
//! the whole method is compiled, strings are created inside it, and the output
//! equals the interpreter's. Run the file with `ZUN_GC_STRESS=1` to sweep the
//! string table at every interning, with `ZUN_GC_VERIFY=1` to catch a stale
//! handle.

use zun_interp::{run_with, CaptureOutput};

fn load(src: &str) -> zun_module::Module {
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let module = zun_ilgen::lower(&hir);
    zun_vm::load(&module.write()).unwrap()
}

/// Returns (plain output, hooked output, osr transfers).
fn run_both(src: &str, threshold: u32) -> (Vec<String>, Vec<String>, u64) {
    let module = load(src);
    let mut plain = CaptureOutput::default();
    run_with(&module, &mut plain, None).unwrap();

    let jit = zun_codegen::Jit::new(&module).unwrap();
    let hook = zun_vm::JitHook::with_threshold(jit, &module, threshold);
    let mut hooked = CaptureOutput::default();
    run_with(&module, &mut hooked, Some(&hook)).unwrap();
    (plain.lines, hooked.lines, hook.osr_transfers())
}

#[test]
fn string_local_in_an_osr_loop_matches_the_interpreter() {
    let src = "function main() { \
        let s: string = \"\"; let total: number = 0; let i: number = 0; \
        while (i < 4000) { \
          s = s + \"ab\"; \
          if (s.length > 24) { s = s.substring(7, 15); } \
          total = total + s.length + s.charCodeAt(0); \
          if (s === \"abababab\") { total = total + 1; } \
          i = i + 1; \
        } \
        print(total); print(s); }";
    let (plain, hooked, transfers) = run_both(src, 2);
    assert_eq!(plain, hooked);
    assert!(transfers > 0, "the string loop must have run natively");
}

#[test]
fn string_held_across_an_osr_loop_is_still_valid_after_it() {
    let src = "function main() { \
        const label: string = \"label \" + \"text\"; let acc: string = \"\"; let i: number = 0; \
        while (i < 3000) { \
          const t: string = label + \"#\"; \
          if (i % 1000 === 0) { acc = acc + t.substring(0, 3); } \
          i = i + 1; \
        } \
        print(acc); print(label); }";
    let (plain, hooked, transfers) = run_both(src, 2);
    assert_eq!(plain, hooked);
    assert!(transfers > 0);
}

#[test]
fn string_arguments_and_results_of_a_compiled_method_match() {
    let src = "function wrap(s: string, n: number): string { \
          let out: string = s; let i: number = 0; \
          while (i < n) { out = out + \"-\" + s.substring(0, 1); i = i + 1; } \
          return out; } \
        function main() { \
          let k: number = 0; let last: string = \"\"; \
          while (k < 50) { last = wrap(\"word\", k % 7); k = k + 1; } \
          print(last); }";
    let (plain, hooked, _) = run_both(src, 2);
    assert_eq!(plain, hooked);
    assert_eq!(plain, ["word"]);
}

#[test]
fn string_stored_in_a_field_survives_compiled_churn() {
    let src = "class Holder { name: string = \"\"; } \
        function churn(h: Holder, n: number): number { \
          let i: number = 0; let total: number = 0; \
          while (i < n) { const t: string = \"temp\" + \"orary\"; total = total + t.length; i = i + 1; } \
          return total; } \
        function main() { \
          const h = new Holder(); h.name = \"kept\" + \"-\" + \"name\"; let r: number = 0; let k: number = 0; \
          while (k < 20) { r = r + churn(h, 3000); k = k + 1; } \
          print(r); print(h.name); }";
    let (plain, hooked, _) = run_both(src, 2);
    assert_eq!(plain, hooked);
    assert_eq!(plain[1], "kept-name");
}

#[test]
fn rope_building_loop_in_an_osr_region_matches_the_interpreter_and_node() {
    // 12 000 bytes built by 6 000 appends (a rope from the 512th on), read in
    // the middle of the loop so the node is flattened and extended again. The
    // expected output is what node prints for the same program.
    let src = "function main() { \
        let s: string = \"\"; let total: number = 0; let i: number = 0; \
        let at: number = 0; let first: number = 0; let second: number = 0; \
        while (i < 6000) { \
          s = s + \"ab\"; \
          if (i % 500 === 0) { at = s.length - 1; total = total + s.charCodeAt(at); total = total + s.length; } \
          i = i + 1; \
        } \
        second = s.length - 2; \
        total = total + s.length; \
        total = total + s.charCodeAt(first) * 7; \
        total = total + s.charCodeAt(second); \
        print(total); \
        print(s.length); }";
    let (plain, hooked, transfers) = run_both(src, 2);
    assert_eq!(plain, hooked);
    assert_eq!(plain, ["79976", "12000"]);
    assert!(transfers > 0, "the string loop must have run natively");
}
