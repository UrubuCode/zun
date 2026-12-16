//! Named dynamic property access (`lddyn` / `stdyn`) in compiled loops, against the
//! output Node prints for the same program.
//!
//! `fixtures/dyn_access_hazards.ts` makes each of its loops a closure over a
//! module-level binding (an `any` field of the closure environment) and changes the
//! object between calls: a getter, a setter, a Proxy trap, a prototype walk,
//! `Object.setPrototypeOf`, `Object.defineProperty`, `delete`, a frozen and a sealed
//! object, a private `#field`, `__proto__`, and an accessor installed after the loop
//! first ran. The `.expected` files are Node's own output, so a divergence is a
//! wrong answer, not a changed golden.
//!
//! Each fixture runs three ways, because the claim is that the fast paths change
//! speed and nothing else: the default build, the build with its kill switch
//! (`ZUN_NO_DYN_FASTPATH`), and the default build with the collector verifying and
//! collecting at every allocation (`ZUN_GC_VERIFY`, `ZUN_GC_STRESS`).

use std::process::Command;

fn run(fixture: &str, env: &[(&str, &str)], trace: bool) -> (String, String) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(fixture);
    let mut command = Command::new(env!("CARGO_BIN_EXE_zun"));
    command.arg("run").arg(path);
    for (key, value) in env {
        command.env(key, value);
    }
    if trace {
        command.env("ZUN_JIT_TRACE", "1");
    }
    let out = command.output().expect("zun runs");
    assert!(
        out.status.success(),
        "{fixture} {env:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    (
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn expected(fixture: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(fixture);
    std::fs::read_to_string(path).expect("expected file").replace("\r\n", "\n")
}

/// The loops that did not compile, by the closure name that heads them.
fn declined(trace: &str, prefix: &str) -> Vec<String> {
    trace
        .lines()
        .filter(|line| line.contains("stays interpreted") && line.contains(prefix))
        .map(str::to_string)
        .collect()
}

#[test]
fn hazards_match_node_with_the_fast_paths_on_and_off() {
    let want = expected("dyn_access_hazards.expected");
    let (on, trace) = run("dyn_access_hazards.ts", &[], true);
    assert_eq!(on, want, "default build");
    let (off, _) = run("dyn_access_hazards.ts", &[("ZUN_NO_DYN_FASTPATH", "1")], false);
    assert_eq!(off, want, "kill switch");
    // Every `run*` loop compiles except the two whose stored value is a bare object or
    // function load, which are named so a third one cannot join them unnoticed.
    let stuck = declined(&trace, ":run");
    assert_eq!(stuck.len(), 2, "unexpected declines: {stuck:#?}");
    assert!(stuck.iter().any(|line| line.contains("runOwnObj")), "{stuck:#?}");
    assert!(stuck.iter().any(|line| line.contains("runOwnFn")), "{stuck:#?}");
}

#[test]
fn dynamic_access_around_allocation_survives_a_collection_at_every_allocation() {
    let want = expected("dyn_access_gc.expected");
    let (plain, _) = run("dyn_access_gc.ts", &[], false);
    assert_eq!(plain, want, "default build");
    let (stressed, _) = run(
        "dyn_access_gc.ts",
        &[("ZUN_GC_VERIFY", "1"), ("ZUN_GC_STRESS", "1")],
        false,
    );
    assert_eq!(stressed, want, "verified, collecting at every allocation");
}
