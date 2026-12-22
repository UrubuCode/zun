// `a.length` as a loop bound, the commonest loop in JavaScript. Paired with
// the other half of this pair and with `read_for.ts` as the floor; one
// program each, because timing variants together is not valid here
// (`bench/README.md`).
function run(a: number[]): number {
  let s: number = 0; let k: number = 0;
  while (k < 30000) { const n: number = a.length; for (let j: number = 0; j < n; j = j + 1) { s = s + a[j]; } k = k + 1; }
  return s;
}
const data: number[] = [];
for (let i: number = 0; i < 1000; i = i + 1) { data.push(i); }
const t = performance.now(); const r = run(data); const e = performance.now() - t;
console.log("len_hoist " + e.toFixed(1) + " ms (" + r + ")");
