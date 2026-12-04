// One small object allocation per iteration; the object dies immediately.
// Paired with `alloc_none.ts`, the same arithmetic with no allocation, so the
// difference is the cost of `new` plus its share of minor collections.
class P { x: number = 0; y: number = 0; }
function run(): number {
  let sum: number = 0;
  for (let i: number = 0; i < 100000; i = i + 1) { const p = new P(); p.x = i; sum = sum + p.x; }
  return sum;
}
let total: number = 0;
for (let k: number = 0; k < 150; k = k + 1) { total = total + run(); }
console.log("alloc_obj=" + total);
