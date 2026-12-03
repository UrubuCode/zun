// Function-compiled loop reading one array element per iteration. Paired with
// `elem_noread.ts`, which is the identical loop without the element read, so the
// difference is the per-element cost in situ (study item 4).
function run(a: number[]): number {
  let sum: number = 0;
  for (let i: number = 0; i < 100000; i = i + 1) { sum = sum + a[i & 15]; }
  return sum;
}
const data: number[] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
let total: number = 0;
for (let c: number = 0; c < 1500; c = c + 1) { total = total + run(data); }
console.log("elem_read=" + total);
