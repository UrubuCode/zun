// `null` and `undefined` are two distinct values, and the IL now records which
// one each constant is. Nothing in that machinery may conflate them: typeof,
// strict and loose equality, String(), JSON.stringify and property defaults
// each tell them apart, in both the dynamic and the class-reference positions.

class Ref {
  v: number = 0;
  next: Ref | null = null;
}

// --- the two values are not the same value ---
const a: any = null;
const b: any = undefined;
console.log(typeof a, typeof b);
console.log(a === b, a == b, a === null, b === undefined);
console.log(String(a), String(b));
console.log(JSON.stringify(a), JSON.stringify(b));
console.log(JSON.stringify([a, b]));
console.log(JSON.stringify({ x: a, y: b }));

// --- a nullish guard accepts both, a strict one only its own ---
function describe(x: any): string {
  if (x === null) {
    return "null";
  }
  if (x === undefined) {
    return "undefined";
  }
  return "value:" + String(x);
}
console.log(describe(null), describe(undefined), describe(0), describe(""));

// --- nullish coalescing and optional chaining treat both as nullish ---
console.log(a ?? "fallback", b ?? "fallback", 0 ?? "fallback");
const holder: any = { inner: null };
console.log(holder.inner, holder.missing, holder.inner?.deep, holder.missing?.deep);

// --- a default parameter fires on undefined, not on null ---
function withDefault(x: any = "default"): string {
  return String(x);
}
console.log(withDefault(), withDefault(undefined), withDefault(null));

// --- a class reference's null is still the JS `null` when observed ---
const head: Ref = new Ref();
head.v = 7;
console.log(head.next === null, head.next === undefined, String(head.next));
console.log(typeof head.next, JSON.stringify(head.next));

// --- a null-terminated walk, the shape the JIT lowers as a zero handle ---
function length(start: Ref | null): number {
  let n: number = 0;
  let p: Ref | null = start;
  while (p !== null) {
    n = n + 1;
    p = p.next;
  }
  return n;
}
const mid: Ref = new Ref();
mid.next = head;
console.log(length(null), length(head), length(mid));

// --- the same walk with `any` links, the dynamic form of the same code ---
function sumAny(start: any): number {
  let total: number = 0;
  let p: any = start;
  while (p != null) {
    total = total + p.v;
    p = p.next;
  }
  return total;
}
let chain: any = null;
for (let i: number = 1; i <= 4; i = i + 1) {
  const node: any = { v: i, next: chain };
  chain = node;
}
console.log(sumAny(chain), sumAny(null), sumAny(undefined));

// --- loose equality: nullish equals nullish and nothing else ---
console.log(null == undefined, null == 0, undefined == 0, null == false);
