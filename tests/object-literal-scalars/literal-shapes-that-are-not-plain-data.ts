// The members of an object literal that are not plain `name: value` data.
//
// Why this fixture exists: `zun_sema::scalar_literals` accepts a literal only
// when every member is a statically named data property, because that is the
// only shape with a one-to-one translation to locals. Each member kind below
// has semantics a local cannot carry, and each must leave the literal alone:
//
//   const o = { get x() { return 1 } };  o.x + o.x
//
//   node, Bun, Zun:  the getter runs twice
//
// `__proto__: v` sets the prototype rather than a property, a duplicate key
// means the last one wins, a method shorthand is a function member, a spread
// copies another object's keys, and a computed key is not known until run time.
// A pass that treated any of them as a data slot would answer plausibly and
// wrongly: a getter would run once, `__proto__` would become an own property.
export {};

// --- A getter runs on every read ---
let reads = 0;
const got = {
  get x(): number {
    reads += 1;
    return reads;
  },
};
console.log("getter=" + String(got.x) + String(got.x));
console.log("getter_reads=" + String(reads));

// --- A setter intercepts the write ---
let written = 0;
const set = {
  set v(n: number) {
    written = n * 2;
  },
};
set.v = 3;
console.log("setter=" + String(written));

// --- A method shorthand is a function member ---
const withMethod = {
  n: 2,
  double(): number {
    return this.n * 2;
  },
};
console.log("method=" + String(withMethod.double()));
console.log("method_type=" + typeof withMethod.double);

// --- `__proto__: v` sets the prototype; it is not an own property ---
const base = { greet: "hi" };
const derived: any = { __proto__: base, x: 1 };
console.log("proto_keys=" + Object.keys(derived).join(","));
console.log("proto_inherited=" + String(derived.greet));
console.log("proto_is_base=" + (Object.getPrototypeOf(derived) === base));

// --- A *shorthand* `__proto__` is an ordinary own property ---
const __proto__ = 5;
const shorthand: any = { __proto__ };
console.log("shorthand_keys=" + Object.keys(shorthand).join(","));
console.log("shorthand_value=" + String(shorthand.__proto__));

// --- A duplicate key: the last one wins, and there is one key ---
const dup: any = { x: 1, x: 2 };
console.log("dup=" + String(dup.x));
console.log("dup_keys=" + Object.keys(dup).join(","));

// --- A spread inside the literal copies another object's keys ---
const src = { a: 1, b: 2 };
const spread: any = { ...src, c: 3 };
console.log("spread_keys=" + Object.keys(spread).join(","));
console.log("spread_a=" + String(spread.a));

// --- A computed key is not known statically ---
const name = "dyn";
const computed: any = { [name]: 1, fixed: 2 };
console.log("computed_keys=" + Object.keys(computed).join(","));
console.log("computed_value=" + String(computed.dyn));

// --- An empty literal still is an object ---
const empty: any = {};
console.log("empty_keys=" + String(Object.keys(empty).length));
console.log("empty_json=" + JSON.stringify(empty));
