// Matched control for `alloc_probe.ts`: the identical loop with the allocation
// and the field read replaced by the constant the field holds.
function b_ctl(): number {
  let s: number = 0; let i: number = 0;
  while (i < 3000000) { s = s + 1; i = i + 1; }
  return s;
}
let total: number = 0;
for (let r: number = 0; r < 5; r = r + 1) { total = total + b_ctl(); }
console.log("ctl=" + total);
