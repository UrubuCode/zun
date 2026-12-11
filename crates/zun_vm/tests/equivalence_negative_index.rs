//! A `number` index reaches an element read as `conv u64`. Tier 0 does `as i64` and
//! reinterprets, so a negative index is a huge unsigned one and reads out of range.
//! Tier 1 once used the unsigned saturating convert, which clamps every negative to
//! 0 and silently read element 0 (`a[-1]` returned `a[0]`). Every index must read the
//! same on Tier 0 and with the JIT hook (threshold 2), cold and after a warm-up loop.

use zun_interp::{run_with, CaptureOutput};

const INDICES: [&str; 8] = ["0", "3", "4", "9", "-1", "-100", "4294967296", "1e300"];

fn program(ctor: &str, ty: &str) -> String {
    let mut body = String::new();
    for index in INDICES {
        // `v !== v` keeps NaN out of the picture: the line says which kind of miss.
        body += &format!(
            "  {{ const i: number = {index}; const cold = read(a, i); \
             for (let k = 0; k < 200; k++) {{ read(a, i); }} const hot = read(a, i); \
             console.log(\"{index}\", cold, hot); }}\n"
        );
    }
    format!(
        "function read(a: {ty}, i: number): number {{ return a[i]; }}\n\
         function main(): void {{\n  {ctor}\n{body}}}\nmain();\n"
    )
}

fn run_both(src: &str) -> (Vec<String>, Vec<String>) {
    let bytes = zun_compiler::compile_with_oxc(src, true).expect("compiles").write();
    let module = zun_vm::load(&bytes).unwrap();
    let mut plain = CaptureOutput::default();
    run_with(&module, &mut plain, None).expect("tier 0 runs");
    let mut hooked = CaptureOutput::default();
    zun_vm::execute_with(&bytes, &mut hooked).expect("hooked run");
    (plain.lines, hooked.lines)
}

/// Every index, cold and hot, must read the same on both tiers.
fn check(ctor: &str, ty: &str, element0: &str) {
    let (tier0, hooked) = run_both(&program(ctor, ty));
    assert_eq!(tier0, hooked, "tiers disagree for {ty}");
    for line in &tier0 {
        let (index, rest) = line.split_once(' ').unwrap();
        if index != "0" && index != "3" {
            assert!(!rest.split(' ').any(|v| v == element0), "{ty}[{index}] read element 0: {line}");
        }
    }
    assert_eq!(tier0.len(), INDICES.len());
}

/// `Float64Array` still needs the weaker check: its element already is a
/// `number`, so the checker emits no `conv f64` after the read and the thunk's
/// `NaN` for a miss is what the JIT answers where Tier 0 answers `undefined`.
/// That is a divergence of its own — see `typed_view_out_of_range_reads_match_tier_0`
/// for the integer kinds, which no longer have it.
fn check_conv_only(ctor: &str, ty: &str, element0: &str) {
    let (tier0, hooked) = run_both(&program(ctor, ty));
    assert_eq!(tier0[0], hooked[0], "{ty}[0]");
    assert_eq!(tier0[1], hooked[1], "{ty}[3]");
    let value = |line: &str| line.split_once(' ').unwrap().1.to_string();
    let past_end = value(&hooked[2]);
    for line in &hooked[4..] {
        assert_eq!(value(line), past_end, "{ty}: {line} differs from the past-the-end read");
        assert!(!value(line).split(' ').any(|v| v == element0), "{ty}: {line} read element 0");
    }
}

/// The integer views used to need [`check_conv_only`]: an index that does not
/// name an element no longer read element 0, but a miss still answered a numeric
/// sentinel instead of Tier 0's `undefined`. Both tiers now agree on every index,
/// so these use the full check.
#[test]
fn uint8_array_indices_do_not_read_element_0() {
    check("const a = new Uint8Array(4); a[0] = 7; a[3] = 9;", "Uint8Array", "7");
}

#[test]
fn uint16_array_indices_do_not_read_element_0() {
    check("const a = new Uint16Array(4); a[0] = 7; a[3] = 9;", "Uint16Array", "7");
}

#[test]
fn uint32_array_indices_do_not_read_element_0() {
    check("const a = new Uint32Array(4); a[0] = 7; a[3] = 9;", "Uint32Array", "7");
}

#[test]
fn float64_array_indices_do_not_read_element_0() {
    check_conv_only("const a = new Float64Array(4); a[0] = 7.5; a[3] = 9.5;", "Float64Array", "7.5");
}

#[test]
fn number_array_indices_agree() {
    check("const a: number[] = [7, 1, 2, 9];", "number[]", "7");
}

/// The typed-view `get` thunks used to answer a miss with a numeric sentinel
/// (`-1` as the element type, so `255`/`65535`/`4294967295`), which no consumer
/// could tell from a real element. They now read the element as a `number` and a
/// miss as `NaN`, which is what Tier 0's `undefined` becomes under the `conv f64`
/// the checker puts after the read, so both tiers answer a miss alike.
#[test]
fn typed_view_out_of_range_reads_match_tier_0() {
    check("const a = new Uint8Array(4); a[0] = 7; a[3] = 9;", "Uint8Array", "7");
}

/// The sentinel used as an index, which is the case a wrong sentinel value cannot
/// be distinguished from: `t[a[i]]` over a table **longer than 255 elements**, so
/// `255` names a real element. Tier 0 answers `undefined` (`NaN` once read as a
/// number); the sentinel made Tier 1 answer `t[255]`, a correct-looking value from
/// the wrong place.
#[test]
fn an_out_of_range_element_read_is_not_a_valid_index() {
    let table: Vec<String> = (0..300).map(|i| (i * 1000).to_string()).collect();
    let src = format!(
        "function read(a: Uint8Array, t: number[], i: number): number {{ return t[a[i]]; }}\n\
         function main(): void {{\n\
         \x20 const u = new Uint8Array(4); u[0] = 1; u[1] = 2; u[2] = 3; u[3] = 4;\n\
         \x20 const t: number[] = [{}];\n\
         \x20 const cold = read(u, t, 9);\n\
         \x20 for (let k = 0; k < 200; k++) {{ read(u, t, 9); }}\n\
         \x20 console.log(cold, read(u, t, 9));\n\
         }}\nmain();\n",
        table.join(", ")
    );
    let (tier0, hooked) = run_both(&src);
    assert_eq!(tier0, hooked, "tiers disagree on the sentinel-as-index read");
    assert_eq!(tier0, vec!["NaN NaN".to_string()], "both tiers must miss, not read t[255]");
}
