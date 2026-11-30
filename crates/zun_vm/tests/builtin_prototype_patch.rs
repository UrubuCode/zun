//! A program that patches a built-in prototype method must see the patch from a
//! typed call site, which lowers straight to the native. `call_builtin` checks
//! the prototype object on each such call; that lookup is memoized per heap, so
//! these cases pin that the memo answers with the real prototype object, also
//! across collections that move it.

mod common;
use common::run_oxc;

#[test]
fn a_patched_map_get_wins_over_the_native_at_a_typed_call_site() {
    let out = run_oxc(
        r####"
const m = new Map<string, number>();
m.set("k", 1);
console.log("before", m.get("k"));
const original = Map.prototype.get;
let calls = 0;
(Map.prototype as any).get = function (this: Map<string, number>, k: string): any {
  calls = calls + 1;
  return original.call(this, k) as number + 100;
};
console.log("patched", m.get("k"), calls);
(Map.prototype as any).get = original;
console.log("restored", m.get("k"), calls);
"####,
    );
    assert_eq!(out, ["before 1", "patched 101 1", "restored 1 1"]);
}

#[test]
fn a_patched_set_has_wins_and_survives_collections() {
    let out = run_oxc(
        r####"
const s = new Set<number>();
s.add(1);
let seen = 0;
const original = Set.prototype.has;
(Set.prototype as any).has = function (this: Set<number>, v: number): boolean {
  seen = seen + 1;
  return original.call(this, v);
};
let hits = 0;
for (let i = 0; i < 3000; i++) {
  const junk: any = { a: [i, i + 1], b: "x" + i };
  if (s.has(1)) { hits = hits + junk.a[0] * 0 + 1; }
}
console.log(hits, seen);
"####,
    );
    assert_eq!(out, ["3000 3000"]);
}
