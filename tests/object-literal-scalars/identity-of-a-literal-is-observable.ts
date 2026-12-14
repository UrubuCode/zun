// A `const` object literal keeps its identity, even when every property is read
// by name.
//
// Why this fixture exists: `zun_sema::scalar_literals` replaces an object
// literal with one local per property when *every* use of the binding is a
// static-name property read or write. The whole proof is the escape test, and
// identity is the cheapest way to break it: if the pass accepted a binding that
// is also compared, aliased or asked about its prototype, the object would
// simply not be there.
//
//   const o = { x: 1 }; const p = o;  o === p
//
//   node, Bun, Zun:  true   -- one object, two names
//
// A wrong scalarisation answers this silently: `p` would be a second copy of
// the locals and `o === p` would compare two things that no longer exist. Every
// line below reads the binding as a whole value, so the pass must decline each
// of them; the printed answers are only the proof that it did.
export {};

// --- Aliased, then compared ---
const o = { x: 1, y: 2 };
const alias = o;
console.log("alias_same=" + (alias === o));
alias.x = 9;
console.log("alias_write=" + String(o.x));

// --- Two literals with the same shape are two objects ---
const a = { x: 1 };
const b = { x: 1 };
console.log("distinct=" + (a === b));
console.log("not_equal=" + (a !== b));

// --- instanceof and the prototype chain ---
const plain = { x: 1 };
console.log("is_object=" + (plain instanceof Object));
console.log("proto_is_object=" + (Object.getPrototypeOf(plain) === Object.prototype));
console.log("has_own=" + Object.prototype.hasOwnProperty.call(plain, "x"));

// --- Identity through a collection ---
const key = { x: 1 };
const seen = new Set<object>();
seen.add(key);
seen.add(key);
console.log("set_size=" + String(seen.size));
console.log("set_has=" + seen.has(key));

// --- Returned, so the caller observes it ---
function make(): { x: number } {
  const r = { x: 5 };
  return r;
}
const returned = make();
console.log("returned_x=" + String(returned.x));
console.log("returned_is_object=" + (typeof returned === "object"));

// --- Passed as an argument ---
function readIt(v: { x: number }): number {
  return v.x;
}
const passed = { x: 7 };
console.log("passed=" + String(readIt(passed)));

// --- Captured by a closure, which outlives the binding's statement ---
function counter(): () => number {
  const state = { n: 0 };
  return function () {
    state.n = state.n + 1;
    return state.n;
  };
}
const next = counter();
console.log("closure=" + String(next()) + String(next()) + String(next()));
