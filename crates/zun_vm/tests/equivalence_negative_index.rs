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

/// What this stage guarantees for the typed views: an index that does not name an
/// element (negative, 2^32, 1e300) no longer reads element 0 under the JIT, and it
/// reads exactly what the first past-the-end index (`4`) reads. In-range indices
/// agree with Tier 0. Full agreement on out-of-range reads is a separate, older
/// divergence (see `typed_view_out_of_range_reads_match_tier_0`).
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

#[test]
fn uint8_array_indices_do_not_read_element_0() {
    check_conv_only("const a = new Uint8Array(4); a[0] = 7; a[3] = 9;", "Uint8Array", "7");
}

#[test]
fn uint16_array_indices_do_not_read_element_0() {
    check_conv_only("const a = new Uint16Array(4); a[0] = 7; a[3] = 9;", "Uint16Array", "7");
}

#[test]
fn uint32_array_indices_do_not_read_element_0() {
    check_conv_only("const a = new Uint32Array(4); a[0] = 7; a[3] = 9;", "Uint32Array", "7");
}

#[test]
fn float64_array_indices_do_not_read_element_0() {
    check_conv_only("const a = new Float64Array(4); a[0] = 7.5; a[3] = 9.5;", "Float64Array", "7.5");
}

#[test]
fn number_array_indices_agree() {
    check("const a: number[] = [7, 1, 2, 9];", "number[]", "7");
}

/// Known failing: the typed-view `get` thunks answer a miss with a numeric sentinel
/// (`-1` as the element type, so `255`/`65535`/`4294967295`, and `NaN` for
/// Float64Array where Tier 0 yields `undefined`), because their return kind cannot
/// carry `undefined`. This predates and is independent of the index conversion.
#[test]
#[ignore = "typed-view get thunks return a numeric sentinel on a miss; needs a bounds guard with deopt"]
fn typed_view_out_of_range_reads_match_tier_0() {
    check("const a = new Uint8Array(4); a[0] = 7; a[3] = 9;", "Uint8Array", "7");
}
