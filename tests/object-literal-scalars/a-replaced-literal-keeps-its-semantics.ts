// The literals `zun_sema::scalar_literals` *does* replace by locals must answer
// exactly as the object did.
//
// Why this fixture exists: the pass is the happy path of the four refusal
// fixtures beside it. Every binding here is only ever read or written by a
// static name, so each becomes one local per property and no object is
// allocated. What must survive the replacement:
//
//   const o = { x: 1 };  o.x = "text";  o.x
//
//   node, Bun, Zun:  "text"   -- a property is not typed by its initializer
//
// That one drove the design: a property that is ever written keeps an `Any`
// slot, because peeling `{ x: 1 }` to an `f64` local would coerce the later
// string to `NaN`. Evaluation order of the members, side effects inside them,
// and a member that throws half-way are the rest of what a per-property
// rewrite could quietly change.
export {};

// --- The shape the pass exists for ---
function sum(n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) {
    const o = { x: i, y: i * 2 };
    a += o.x + o.y;
  }
  return a;
}
console.log("sum=" + String(sum(5)));

// --- A write of another type: the property is not typed by its initializer ---
const retyped: any = { x: 1 };
retyped.x = "text";
console.log("retyped=" + String(retyped.x));
console.log("retyped_type=" + typeof retyped.x);

// --- Compound writes and increments ---
const counted = { n: 1 };
counted.n++;
counted.n += 10;
counted.n = counted.n * 2;
console.log("counted=" + String(counted.n));

// --- Members are evaluated in source order, once each ---
let trace = "";
function step(tag: string, value: number): number {
  trace += tag;
  return value;
}
const ordered = { a: step("a", 1), b: step("b", 2), c: step("c", 3) };
console.log("order_trace=" + trace);
console.log("order_values=" + String(ordered.a) + String(ordered.b) + String(ordered.c));

// --- A member that throws leaves the later members unevaluated ---
let before = "";
try {
  const thrown = {
    a: step("A", 1),
    b: (function (): number {
      throw new Error("boom");
    })(),
    c: step("C", 3),
  };
  before += String(thrown.a);
} catch (e) {
  before += "!";
}
console.log("throw_trace=" + trace);
console.log("throw_result=" + before);

// --- A nested literal stays an object, and is read through the outer one ---
const nested = { inner: { deep: 7 }, flag: true };
console.log("nested=" + String(nested.inner.deep));
console.log("nested_flag=" + String(nested.flag));

// --- Mixed value types in one literal ---
const mixed = { n: 1.5, s: "text", b: false };
console.log("mixed=" + String(mixed.n) + "," + mixed.s + "," + String(mixed.b));

// --- One literal per iteration is a fresh value ---
let last = 0;
for (let i = 0; i < 3; i++) {
  const fresh = { v: i };
  last = fresh.v;
}
console.log("fresh=" + String(last));

// --- A branch declares its own binding ---
function pick(c: boolean): number {
  if (c) {
    const o = { x: 1 };
    return o.x;
  }
  const o = { x: 2 };
  return o.x;
}
console.log("pick=" + String(pick(true)) + String(pick(false)));

// --- A rebound `let` is two different objects ---
let rebound = { x: 1 };
console.log("rebound_first=" + String(rebound.x));
rebound = { x: 2 };
console.log("rebound_second=" + String(rebound.x));
