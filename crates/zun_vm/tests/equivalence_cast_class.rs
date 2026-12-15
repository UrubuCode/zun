//! Tier 0 / Tier 1 equivalence for `castclass`.
//!
//! `castclass` used to be refused outright (`opcode CastClass needs the exception
//! bridge`), so a method containing one stayed on Tier 0 whatever else it did. It
//! is now lowered: `null` and an instance of the class (or a subclass) pass after an
//! inline header test, and everything else takes one cold call into the host that
//! runs Tier 0's own check and raises Tier 0's own `TypeError`.
//!
//! What a fixture here has to show:
//!
//! - the cast methods are **eligible** with the bridge (`eligible_methods_bridged`),
//!   so the comparison below is not Tier 0 against Tier 0. The harness cannot observe
//!   method-level tiering (a program that declares a class reports no OSR
//!   transfers), so eligibility is asserted directly and the release CLI's
//!   `ZUN_JIT_TRACE` decline list carries the rest of the claim;
//! - the hooked run (compiled code after two calls) and the plain Tier 0 run print
//!   the same lines, including the **exact text** of the error a failing cast throws
//!   and whether it is a `TypeError` a script can catch;
//! - a reference live across the cast survives a moving collection (run the file
//!   with `ZUN_GC_STRESS=1 ZUN_GC_VERIFY=1`).
//!
//! The expected strings are Zun's, not node's: TypeScript erases `as`, so node never
//! throws where Zun's `castclass` does. They are what Tier 0 prints.

use zun_interp::{run_with, CaptureOutput};

fn compile(src: &str) -> Vec<u8> {
    zun_compiler::compile_with_oxc(src, true)
        .expect("compiles")
        .write()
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

fn run_hooked(bytes: &[u8]) -> Outcome {
    let mut out = CaptureOutput::default();
    let result = zun_vm::execute_with_osr_counts(bytes, &mut out, 2)
        .map(|_| ())
        .map_err(|e| format!("{e:?}"));
    (out.lines, result)
}

/// Every method named in `names` is JIT-eligible with the interpreter bridge, which
/// is the configuration the VM runs in.
fn assert_eligible(bytes: &[u8], names: &[&str]) {
    let module = zun_vm::load(bytes).unwrap();
    let eligible = zun_codegen::eligible_methods_bridged(&module, true);
    for name in names {
        let rid = module
            .tables
            .method_defs
            .iter()
            .position(|method| module.strings.get(method.name) == *name)
            .unwrap_or_else(|| panic!("no method `{name}`")) as u32
            + 1;
        let why = zun_codegen::method_rejections(&module, true, true).remove(&rid);
        assert!(
            eligible.contains(&rid),
            "`{name}` is not JIT-eligible: {why:?}"
        );
    }
}

fn agrees(name: &str, src: &str, eligible: &[&str], want: &[&str]) {
    let bytes = compile(src);
    assert_eligible(&bytes, eligible);
    let plain = run_plain(&bytes);
    let hooked = run_hooked(&bytes);
    assert_eq!(plain, hooked, "{name}: compiled run differs from Tier 0");
    assert_eq!(plain.0, want, "{name}: unexpected output");
    assert!(plain.1.is_ok(), "{name}: {:?}", plain.1);
}

const CLASSES: &str = "\
class Item {
  v: number;
  constructor(v: number) { this.v = v; }
  twice(): number { return this.v * 2; }
}
class Sub extends Item {
  constructor(v: number) { super(v); }
  twice(): number { return this.v * 3; }
}
class Other {
  w: number;
  constructor(w: number) { this.w = w; }
}
";

/// Instances, subclasses (a virtual call through the cast result), `null`, and
/// every wrong value an `any` can carry: a sibling class, a number, a string,
/// `undefined`, a plain object, an array, a boolean. The failing casts are caught
/// by a script `catch` and print the error's text and class.
#[test]
fn a_cast_of_every_kind_of_value_agrees_with_tier_0() {
    let src = format!(
        "{CLASSES}
function read(x: any): number {{
  const it = x as Item;
  return it.v + it.twice();
}}
function isNull(x: any): number {{
  const it = x as Item;
  return it === null ? 1 : 0;
}}
function probe(values: any[], rounds: number): string {{
  let ok = 0;
  let bad = 0;
  let nulls = 0;
  let last = \"\";
  for (let r = 0; r < rounds; r++) {{
    for (let i = 0; i < values.length; i++) {{
      try {{
        ok += read(values[i]);
      }} catch (e) {{
        bad += 1;
        last = String(e) + \"|\" + (e instanceof TypeError);
      }}
      try {{
        nulls += isNull(values[i]);
      }} catch (e) {{
        bad += 1;
      }}
    }}
  }}
  return ok + \",\" + bad + \",\" + nulls + \",\" + last;
}}
function main(): void {{
  const good: any[] = [new Item(1), new Sub(2), new Item(3)];
  console.log(probe(good, 300));
  const mixed: any[] = [new Item(1), new Other(2), new Sub(4), 7, \"s\", undefined, {{}}, [1], true, new Item(5)];
  console.log(probe(mixed, 300));
  const withNull: any[] = [new Item(1), null, new Sub(4)];
  console.log(probe(withNull, 300));
}}
main();
"
    );
    agrees(
        "casts of every kind of value",
        &src,
        &["read", "isNull"],
        &[
            "6000,0,0,",
            "10200,4200,0,TypeError: Cannot access a private member on an object whose class did not declare it|true",
            "5700,300,300,TypeError: Cannot read properties of null (reading 'v')|true",
        ],
    );
}

/// A failing cast, uncaught: the program ends in the same error with the same text
/// whichever tier ran the cast.
#[test]
fn an_uncaught_failing_cast_ends_the_program_alike() {
    let src = format!(
        "{CLASSES}
function asItem(x: any): Item {{ return x as Item; }}
function main(): void {{
  let total = 0;
  for (let i = 0; i < 20; i++) {{ total += asItem(new Sub(i)).v; }}
  console.log(total);
  console.log(asItem(new Other(1)).v);
}}
main();
"
    );
    let bytes = compile(&src);
    assert_eligible(&bytes, &["asItem"]);
    let plain = run_plain(&bytes);
    let hooked = run_hooked(&bytes);
    // Both end in a thrown error object; the debug text names its address and the
    // hosted entry point wraps it, so compare the shape, not the string. The text
    // of the error itself is pinned by the caught fixtures above.
    for (tier, outcome) in [("Tier 0", &plain), ("compiled", &hooked)] {
        assert_eq!(outcome.0, ["190"], "{tier}: output before the failing cast");
        let error = outcome.1.as_ref().expect_err("the second cast must throw");
        assert!(error.contains("Thrown(Object("), "{tier}: {error}");
    }
}

/// The cast result is held across allocations that collect. If it were not a
/// stack-map value, a compacting collection would move the object and the frame
/// would keep reading the old address. 40 x 2000 casts with an allocation each, and
/// a failing cast every fifth iteration in a second function.
#[test]
fn a_cast_result_survives_a_moving_collection() {
    let src = "\
class Cell {
  n: number;
  constructor(n: number) { this.n = n; }
}
function fresh(i: number): any { return new Cell(i); }
function sumCells(count: number): number {
  let total = 0;
  for (let i = 0; i < count; i++) {
    const c = fresh(i) as Cell;
    const d = new Cell(i + 1);
    total += c.n + d.n;
  }
  return total;
}
function failing(count: number): number {
  let bad = 0;
  for (let i = 0; i < count; i++) {
    try {
      const c = (i % 5 === 0 ? \"text\" : fresh(i)) as Cell;
      bad += c.n;
    } catch (e) {
      bad += 1000;
    }
  }
  return bad;
}
function main(): void {
  let r = 0;
  for (let k = 0; k < 40; k++) { r = sumCells(2000); }
  console.log(r);
  let f = 0;
  for (let k = 0; k < 40; k++) { f = failing(500); }
  console.log(f);
}
main();
";
    agrees("a cast across a collection", src, &["sumCells"], &["4000000", "200000"]);
}
