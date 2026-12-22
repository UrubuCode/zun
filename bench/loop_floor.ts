// The arithmetic loop on its own, which is what both the `virtual` and the
// `array` rows reduce to once the call and the element read are accounted for.
// `.NET` runs the same shape at 1.37 ns per iteration.
function b_none(): number {
  let s: number = 0; let i: number = 0;
  while (i < 30000000) { s = s + 2; i = i + 1; }
  return s;
}
function b_none_for(): number {
  let s: number = 0;
  for (let i: number = 0; i < 30000000; i = i + 1) { s = s + 2; }
  return s;
}
function timed(label: string, run: () => number): void {
  const t = performance.now(); const r = run(); const e = performance.now() - t;
  console.log(label + " " + e.toFixed(1) + " ms (" + r + ")");
}
timed("while", b_none);
timed("for  ", b_none_for);
