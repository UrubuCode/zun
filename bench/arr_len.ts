// Probe beside bench/arr_floor.ts: the canonical loop, bounded by `a.length`.
// `ArrayLength` is a host call on the hot path (translate/arrays.rs:10-20).
function read_for(a: number[]): number {
  let s: number = 0; let k: number = 0;
  while (k < 30000) { for (let j: number = 0; j < 1000; j = j + 1) { s = s + a[j]; } k = k + 1; }
  return s;
}
function read_len(a: number[]): number {
  let s: number = 0; let k: number = 0;
  while (k < 30000) { for (let j: number = 0; j < a.length; j = j + 1) { s = s + a[j]; } k = k + 1; }
  return s;
}
function timed(label: string, run: (a: number[]) => number, a: number[]): void {
  const t = performance.now(); const r = run(a); const e = performance.now() - t;
  console.log(label + " " + e.toFixed(1) + " ms (" + r + ")");
}
const data: number[] = [];
for (let i: number = 0; i < 1000; i = i + 1) { data.push(i); }
timed("read_for", read_for, data);
timed("read_len", read_len, data);
