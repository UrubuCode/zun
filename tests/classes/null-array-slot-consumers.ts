// Every operation that takes an array out of a *typed* field slot that was
// never assigned.
//
// Why this fixture exists: `new T().xs.length` on the class pair below
// **aborted the engine** -- `panicked at crates/zun_interp/src/value.rs:228:
// expected object, found Null`, from `Value::as_object` in the `ArrayLength`
// arm. Ordinary TypeScript, no cast anywhere, and the process died. The array
// arms (`length`, element read and write, `push`, `pop`) now take their
// receiver through `value::field_receiver` and raise a catchable `TypeError`.
//
// The field is declared on **both** ends of one class chain on purpose: with a
// single declaration `zun_sema::unset_fields::may_be_unset` widens the slot to
// a dynamic one, and the dynamic route already threw correctly. The pair is
// what keeps a typed `Array` slot that reads back as the null reference.
//
// Only the error *name* is printed, because the three runtimes word the
// message three ways and no engine can match both references at once:
//
//   node: TypeError: Cannot read properties of undefined (reading 'length')
//   Bun:  TypeError: undefined is not an object (evaluating 't.xs.length')
//   Zun:  TypeError: Cannot read properties of null (reading 'length')
//
// Zun follows node's wording, with one deliberate divergence in one word: a
// reference slot encodes absence as address zero and decodes it as `null`,
// where node and Bun have no typed slot and answer `undefined`. That is a
// layout decision, recorded in `docs/refactor-findings.md`. The exact strings
// for every arm are pinned by
// `crates/zun_vm/tests/equivalence_typed_slot_loads.rs`; what this fixture
// gates is that each operation *throws something catchable* rather than
// killing the process, in the one place that compares Zun against the two
// reference runtimes. `for...of` and `spread` also diverge from node in
// wording (node names the expression: `t.xs is not iterable`), which the
// equivalence test records.
export {};

class B0 { xs: number[]; }
class T extends B0 { xs: number[]; }

const t = new T();
const probe = (name: string, f: () => any) => {
  try {
    console.log(name, "=>", String(f()));
  } catch (e: any) {
    console.log(name, "!!", e.name);
  }
};

probe("length", () => t.xs.length);
probe("read", () => t.xs[0]);
probe("write", () => {
  t.xs[0] = 7;
  return "stored";
});
probe("push", () => t.xs.push(1));
probe("pop", () => t.xs.pop());
probe("join", () => t.xs.join(","));
probe("map", () => t.xs.map((x: number) => x + 1).length);
probe("forof", () => {
  let n = 0;
  for (const x of t.xs) {
    n = n + x;
  }
  return n;
});
probe("spread", () => [...t.xs].length);
// The slot survives every refusal above: a typed read still finds the
// unassigned reference, not a partial value. `== null` is the probe all three
// runtimes agree on; `String(t.xs)` and `typeof t.xs` are the ones that would
// print node's `undefined` against Zun's `null` and `object`.
probe("after", () => t.xs == null);
