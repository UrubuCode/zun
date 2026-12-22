// The `array` row of `bench/dotnet/suite.ts`, scaled up, beside controls that
// remove one thing each. `.NET` runs `read` at 1.4 ns per iteration.
function read(a: number[]): number {
  let s: number = 0; let k: number = 0;
  while (k < 30000) { let j: number = 0; while (j < 1000) { s = s + a[j]; j = j + 1; } k = k + 1; }
  return s;
}
// The same loop with an integer index, to price the `numberToIndex` round trip.
function read_int(a: number[]): number {
  let s: number = 0; let k: number = 0;
  while (k < 30000) { for (let j: int = 0; j < 1000; j = j + 1) { s = s + a[j]; } k = k + 1; }
  return s;
}
// The realistic TypeScript shape: a `for` loop with a `number` counter.
function read_for(a: number[]): number {
  let s: number = 0; let k: number = 0;
  while (k < 30000) { for (let j: number = 0; j < 1000; j = j + 1) { s = s + a[j]; } k = k + 1; }
  return s;
}
// The same loop with no element read at all: the floor.
function none(a: number[]): number {
  let s: number = 0; let k: number = 0;
  while (k < 30000) { let j: number = 0; while (j < 1000) { s = s + 1; j = j + 1; } k = k + 1; }
  return s;
}
function timed(label: string, run: (a: number[]) => number, a: number[]): void {
  const t = performance.now(); const r = run(a); const e = performance.now() - t;
  console.log(label + " " + e.toFixed(1) + " ms (" + r + ")");
}
const data: number[] = [];
for (let i: number = 0; i < 1000; i = i + 1) { data.push(i); }
timed("read    ", read, data);
timed("read_int", read_int, data);
timed("read_for", read_for, data);
timed("none    ", none, data);
