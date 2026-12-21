// The `alloc` row of `bench/dotnet/suite.ts`, scaled up so one tick of a
// millisecond timer is not the measurement: 5 x 3,000,000 objects. Paired with
// `alloc_ctl.ts`, the identical loop with the allocation and the field read
// replaced by the constant the field holds, so the difference is the cost of
// one object in situ.
class Box { s: number = 1; }
function b_alloc(): number {
  let s: number = 0; let i: number = 0;
  while (i < 3000000) { const b = new Box(); s = s + b.s; i = i + 1; }
  return s;
}
let total: number = 0;
for (let r: number = 0; r < 5; r = r + 1) { total = total + b_alloc(); }
console.log("alloc=" + total);
