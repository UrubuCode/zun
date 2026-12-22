// One variant per program, so tiering state from another loop cannot leak in:
// the previous combined harness measured the three against each other and gave
// contradictory orders between runs.
function run(a: number[]): number {
  let s: number = 0; let k: number = 0;
  while (k < 30000) { for (let j: number = 0; j < 1000; j = j + 1) { s = s + a[j]; } k = k + 1; }
  return s;
}
const data: number[] = [];
for (let i: number = 0; i < 1000; i = i + 1) { data.push(i); }
const t = performance.now(); const r = run(data); const e = performance.now() - t;
console.log("read_for " + e.toFixed(1) + " ms (" + r + ")");
