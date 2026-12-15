// A closure's capture environment is a typed, shape-shared object rather than a
// string-keyed dictionary. These are the shapes that decide whether a capture
// may have an unboxed slot at all.

// 1. Definite assignment. A typed parameter the caller omitted keeps the
//    absent sentinel, so `k` reads back `undefined` despite being `number`.
//    An unboxed `f64` slot cannot hold that, and `newobj` *throws* on it, so
//    this capture must get an `any` slot. This is the one case that would turn
//    a performance change into a TypeError.
function byValueParam(k: number): () => number {
  return () => k;
}
const noArgs: any = byValueParam;
console.log("absent by value", (noArgs() as () => number)());

// The same binding mutated, so it is captured by cell instead.
function byCellParam(k: number): () => number {
  k = k + 1;
  return () => k;
}
const noArgsCell: any = byCellParam;
console.log("absent by cell", (noArgsCell() as () => number)());

// With the argument actually passed, the same closures answer normally.
console.log("present", byValueParam(7)(), byCellParam(7)());

// A defaulted parameter's cell is built before the default prologue runs, so it
// too sees the sentinel for a moment.
function defaulted(k: number = 4): () => number {
  k = k + 1;
  return () => k;
}
const noArgsDefault: any = defaulted;
console.log("default", (noArgsDefault() as () => number)(), defaulted(10)());

// 2. A capture-less arrow: the shared zero-field shape.
function nothing(): () => number {
  return () => 11;
}
console.log("capture-less", nothing()());

// 3. Every slot kind, definitely assigned, so each may be unboxed.
function kinds(): () => string {
  const n: number = 3;
  const s: string = "s";
  const b: boolean = true;
  const a: number[] = [1, 2];
  const o: any = { v: 9 };
  return () => n + "/" + s + "/" + b + "/" + a[1] + "/" + o.v;
}
console.log("kinds", kinds()());

// 4. A `Function`-typed by-value capture keeps the dictionary environment, all
//    or nothing, because a function value fits neither an unboxed nor an `any`
//    slot. A nested closure reads the parent in the parent's representation.
function higherOrder(f: (x: number) => number): () => number {
  const inner = (): number => f(2) + 1;
  return (): number => inner() + 1;
}
console.log("function capture", higherOrder((x: number) => x * 10)());

// 5. Forward capture: the closure is written above the declaration it reads.
function forward(): number {
  const read = () => w;
  const w: number = 5;
  return read();
}
console.log("forward", forward());

// 6. Inherited captures: a closure inside a closure re-reads the parent's
//    environment slot, by value and by cell.
function nested(a: number, b: string): () => string {
  let count: number = 0;
  const middle = (): (() => string) => {
    count = count + 1;
    return (): string => b + a + count;
  };
  const first = middle();
  middle();
  return first;
}
console.log("inherited", nested(1, "x")());

// 7. Per-iteration loop cells: each closure keeps its own iteration's value.
function perIteration(): number {
  const fs: (() => number)[] = [];
  for (let i: number = 0; i < 3; i = i + 1) {
    fs.push(() => i);
  }
  let total: number = 0;
  for (let j: number = 0; j < fs.length; j = j + 1) {
    total = total + fs[j]();
  }
  return total;
}
console.log("per-iteration", perIteration());

// 8. Many closures of the same shape share one class; creating a lot of them
//    must still answer per-closure values, and must survive collections.
function counters(n: number): number {
  const made: (() => number)[] = [];
  for (let i: number = 0; i < n; i = i + 1) {
    const base: number = i * 2;
    made.push(() => base + 1);
  }
  let sum: number = 0;
  for (let i: number = 0; i < made.length; i = i + 1) {
    sum = sum + made[i]();
  }
  return sum;
}
console.log("shared shape", counters(500));

// 9. A captured object is reachable only through the environment, so the
//    collector has to trace an environment's reference slots.
function retained(n: number): number {
  let last: any = null;
  for (let i: number = 0; i < n; i = i + 1) {
    const held: any = { v: i };
    const f = (): number => held.v;
    last = f;
  }
  return (last as () => number)();
}
console.log("traced", retained(2000));
