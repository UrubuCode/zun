// for-of over a `: number[]` parameter whose binding is read numerically. Every
// function is called enough times to be compiled (whole method and loop OSR), and
// each result is printed from the first call and from the last, so a tier switch
// that changes a result shows up. The array is only annotated `number[]`: it may
// hold holes, a string put there through `any`, or change length while iterated,
// and every consumer must still behave as the language says.

const CALLS = 400;

function out(label: string, value: unknown): void {
  console.log(label + "=" + String(value));
}

// Run `fn` CALLS times and report the first and the last result.
function repeat(label: string, fn: () => unknown): void {
  const first = fn();
  let last: unknown = first;
  for (let i = 1; i < CALLS; i = i + 1) last = fn();
  out(label + ".first", first);
  out(label + ".last", last);
}

function sumOf(a: number[]): number {
  let s = 0;
  for (const x of a) {
    s += x;
  }
  return s;
}

function scaled(a: number[]): number {
  let s = 0;
  for (const x of a) {
    s = s + x * 2 - 1;
  }
  return s;
}

function countAbove(a: number[], limit: number): number {
  let n = 0;
  for (const x of a) {
    if (x > limit) n = n + 1;
  }
  return n;
}

// Strict equality sees the real value: a hole is `undefined`, never NaN.
function countUndefined(a: number[]): number {
  let n = 0;
  for (const x of a) {
    if (x === undefined) n = n + 1;
  }
  return n;
}

// String concatenation prints the real value.
function joined(a: number[]): string {
  let s = "";
  for (const x of a) {
    s = s + x + ",";
  }
  return s;
}

// A plain binding keeps the element as it is.
function firstKind(a: number[]): string {
  let kind = "none";
  for (const x of a) {
    const y = x;
    kind = typeof y;
    break;
  }
  return kind;
}

// An untyped accumulator: `+` is addition or concatenation by the element.
function anySum(a: number[]): unknown {
  let s: any = 0;
  for (const x of a) {
    s = s + x;
  }
  return s;
}

// The array grows while it is iterated: the length is live.
function growing(a: number[]): number {
  let s = 0;
  let pushed = 0;
  for (const x of a) {
    s += x;
    if (pushed < 3) {
      a.push(10);
      pushed = pushed + 1;
    }
  }
  return s;
}

// The array shrinks while it is iterated.
function shrinking(a: number[]): number {
  let s = 0;
  for (const x of a) {
    s += x;
    a.pop();
  }
  return s;
}

const plain: number[] = [1, 2, 3, 4, 5];
repeat("sum", () => sumOf(plain));
repeat("scaled", () => scaled(plain));
repeat("countAbove", () => countAbove(plain, 2));
repeat("countUndefined.plain", () => countUndefined(plain));
repeat("joined.plain", () => joined(plain));

// A sparse array: holes read as `undefined`.
function sparse(): number[] {
  const a: number[] = [];
  a[0] = 1;
  a[3] = 4;
  return a;
}
repeat("sum.sparse", () => sumOf(sparse()));
repeat("scaled.sparse", () => scaled(sparse()));
repeat("countAbove.sparse", () => countAbove(sparse(), 0));
repeat("countUndefined.sparse", () => countUndefined(sparse()));
repeat("joined.sparse", () => joined(sparse()));
repeat("firstKind.sparse", () => firstKind(new Array(2)));
repeat("anySum.sparse", () => anySum(sparse()));

// A string put in a `number[]` through `any`.
function withString(): number[] {
  const bag: any = [1, "2", 3];
  return bag;
}
repeat("firstKind.string", () => firstKind(withString()));
repeat("joined.string", () => joined(withString()));
repeat("anySum.string", () => anySum(withString()));
repeat("countUndefined.string", () => countUndefined(withString()));

// A live length.
repeat("growing", () => growing([1, 2, 3]));
repeat("shrinking", () => shrinking([1, 2, 3, 4, 5, 6]));
