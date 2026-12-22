// Splits the `virtual` row of `bench/dotnet/suite.ts` into its parts, scaled so
// a millisecond timer tick is not the measurement. `b_virtual` is the row as
// written; `b_direct` is the same loop calling a free function, which is what a
// devirtualised call costs before inlining; `b_none` is the loop with the call
// replaced by the constant the callee returns, which is the floor.
class Shape { area(): number { return 1; } }
class Sq extends Shape { area(): number { return 2; } }
function two(): number { return 2; }

function b_virtual(): number {
  const a: Shape = new Sq(); let s: number = 0; let i: number = 0;
  while (i < 30000000) { s = s + a.area(); i = i + 1; }
  return s;
}
function b_direct(): number {
  let s: number = 0; let i: number = 0;
  while (i < 30000000) { s = s + two(); i = i + 1; }
  return s;
}
function b_none(): number {
  let s: number = 0; let i: number = 0;
  while (i < 30000000) { s = s + 2; i = i + 1; }
  return s;
}
function timed(label: string, run: () => number): void {
  const t = performance.now(); const r = run(); const e = performance.now() - t;
  console.log(label + " " + e.toFixed(1) + " ms (" + r + ")");
}
timed("virtual", b_virtual);
timed("direct ", b_direct);
timed("none   ", b_none);
