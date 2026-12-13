// The non-array reference slots: a `Map`, a `Set`, a class reference, and a
// function-typed field, each declared on both ends of one class chain (a
// single declaration is widened to a dynamic slot) and never assigned.
//
// Why this fixture exists: it is the rest of the family that
// `tests/classes/null-array-slot-consumers.ts` covers for arrays, and one of
// these aborted the engine. A member call on a null class reference was
// already a `TypeError`, but a call with a **rest parameter** was not:
// `CallVirtRest` read its receiver with `Value::as_object` and panicked on
// `null`, where the fixed-arity `CallVirt` arm had carried the check since
// nullable references landed.
//
// Only the error name is printed, as in the array fixtures: node says
// `Cannot read properties of undefined (reading 'get')`, Bun says
// `undefined is not an object (evaluating 'm.m.get')`. Zun's answers, pinned
// by `crates/zun_vm/tests/equivalence_typed_slot_loads.rs`:
//
//   a class-reference field -> node's wording with `null` for `undefined`
//   a Map/Set member        -> `invalid argument to built-in function`, which
//                              is reachable but not node's wording; the member
//                              name is not available on the builtin route
//   a call through the field -> `f is not a function` (node: `f.f is not a
//                              function`, naming the receiver expression)
export {};

class D { n: number = 1; m(): number { return this.n; } r(...rest: number[]): number { return rest.length; } }
class MB { m: Map<string, number>; }
class MD extends MB { m: Map<string, number>; }
class SB { s: Set<number>; }
class SD extends SB { s: Set<number>; }
class CB { c: D; }
class CD extends CB { c: D; }
class FB { f: () => number; }
class FD extends FB { f: () => number; }

const probe = (name: string, g: () => any) => {
  try {
    console.log(name, "=>", String(g()));
  } catch (e: any) {
    console.log(name, "!!", e.name);
  }
};

const m = new MD();
probe("map.get", () => m.m.get("k"));
probe("map.set", () => m.m.set("k", 1));
probe("map.size", () => m.m.size);

const s = new SD();
probe("set.has", () => s.s.has(1));
probe("set.add", () => s.s.add(1));
probe("set.size", () => s.s.size);

const c = new CD();
probe("ref.field", () => c.c.n);
probe("ref.method", () => c.c.m());
probe("ref.rest", () => c.c.r(1, 2));

const f = new FD();
probe("fn.call", () => f.f());
