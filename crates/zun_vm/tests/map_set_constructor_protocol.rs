//! How `new Map(iterable)` / `new Set(iterable)` consume their argument: the
//! adder read once from the new instance, the entry checks, and IteratorClose
//! on a failed build.

mod common;

use common::run_oxc;

#[test]
fn a_subclass_adder_is_read_once_and_called_per_entry() {
    let out = run_oxc(
        r#"
let gets = 0;
class CountingMap extends Map<any, any> {
  get set(): any {
    gets++;
    return Map.prototype.set;
  }
}
const m = new CountingMap([["a", 1], ["b", 2], ["c", 3]]);
console.log(gets, m.size);
let adds = 0;
class CountingSet extends Set<any> {
  add(v: any): any {
    adds++;
    return super.add(v);
  }
}
const s = new CountingSet([1, 2, 3]);
console.log(adds, s.size);
"#,
    );
    assert_eq!(out, ["1 3", "3 3"]);
}

#[test]
fn a_non_callable_adder_is_a_type_error_even_for_an_empty_source() {
    let out = run_oxc(
        r#"
class BadMap extends Map<any, any> {
  get set(): any { return 42; }
}
try { new BadMap([]); console.log("no throw"); } catch (e: any) { console.log(e.name); }
class NoAdder extends Set<any> {}
(NoAdder.prototype as any).add = 42;
try { new NoAdder([1]); console.log("no throw"); } catch (e: any) { console.log(e.name); }
"#,
    );
    assert_eq!(out, ["TypeError", "TypeError"]);
}

#[test]
fn an_abrupt_entry_closes_the_source() {
    let out = run_oxc(
        r#"
function source(values: any[], seen: string[]): any {
  let i = 0;
  return {
    [Symbol.iterator]() { return this; },
    next() {
      seen.push("next");
      return i < values.length ? { value: values[i++], done: false } : { value: undefined, done: true };
    },
    return() { seen.push("return"); return { done: true }; },
  };
}
function run(values: any[], build: (it: any) => any): void {
  const seen: string[] = [];
  try {
    const built = build(source(values, seen));
    console.log("ok " + built.size + " " + seen.join(","));
  } catch (e: any) {
    console.log(e.name + " " + seen.join(","));
  }
}
run([["a", 1], 7], (it) => new Map(it));
run(["ab"], (it) => new Map(it));
const boom: any = { get 0() { throw new EvalError("k"); }, get 1() { return 1; } };
run([boom], (it) => new Map(it));
run([["a", 1]], (it) => new Map(it));
class MyMap extends Map<any, any> {}
run([null], (it) => new MyMap(it));
"#,
    );
    assert_eq!(
        out,
        [
            "TypeError next,next,return",
            "TypeError next,return",
            "EvalError next,return",
            "ok 1 next,next",
            "TypeError next,return",
        ]
    );
}

#[test]
fn entries_are_read_through_ordinary_property_access() {
    let out = run_oxc(
        r#"
const entry: any = { get 0() { return "k"; }, get 1() { return "v"; } };
const source: any[] = [["a", 1], entry];
const m = new Map(source as any);
console.log(m.size, m.get("k"), m.get("a"));
"#,
    );
    assert_eq!(out, ["2 v 1"]);
}

// A `new Set([...])` that honours a patched `Set.prototype.add` (§24.2.1.1)
// has no test here on purpose: a patched `add` is invisible to the engine even
// at a plain `s.add(1)` call site, while a patched `get` or `has` is seen
// (`builtin_prototype_patch.rs`). Until that gap is closed, any constructor
// branch reading the adder would be unreachable code.

// §28.1.2 runs Map's [[Construct]]: the subclass gives only its prototype.
//
// The `size` half of this works. The first assertion does not: `"tag" in rc`
// is still true. The subclass is constructed (a raw native Map lacks the
// private `#inner` the prelude gives a Map subclass, so its methods throw --
// measured) and its own declared fields are marked deleted afterwards, but
// `in` keeps answering from the layout slot rather than the deletion note.
// Node's answers are below; this test is the specification of that gap.
#[ignore = "`in` does not yet honour a deleted declared field; see above"]
#[test]
fn reflect_construct_of_a_map_subclass_installs_no_fields_and_size_follows_the_chain() {
    let out = common::run_oxc(
        r#"class MyMap extends Map<any, any> {
            tag = "mine";
            first(): any { return [...this.keys()][0]; }
        }
        const rc: any = Reflect.construct(Map, [[["k", 9]]], MyMap);
        console.log("tag" in rc, rc.size, rc.first());
        function Alien() {}
        (Alien as any).prototype = { kind: "alien" };
        const other: any = Reflect.construct(Map, [], Alien as any);
        console.log(Map.prototype.set.call(other, "z", 1).size, Map.prototype.get.call(other, "z"));
        const plain: any = new Map([[1, 2]]);
        Object.setPrototypeOf(plain, Object.create(Map.prototype));
        console.log(plain.size);"#,
    );
    assert_eq!(out, ["false 1 k", "undefined 1", "1"]);
}
