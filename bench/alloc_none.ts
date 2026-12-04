// Control for `alloc_obj.ts`: one object allocated outside the loop.
class P { x: number = 0; y: number = 0; }
function run(): number {
  let sum: number = 0;
  const p = new P();
  for (let i: number = 0; i < 100000; i = i + 1) { p.x = i; sum = sum + p.x; }
  return sum;
}
let total: number = 0;
for (let k: number = 0; k < 150; k = k + 1) { total = total + run(); }
console.log("alloc_none=" + total);
