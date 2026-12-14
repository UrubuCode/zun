// The floor for call_t0.ts: the same Tier 0 loop with `add3`'s body inlined,
// so the difference between the two is one interpreted call.
function sink(...xs: number[]): number { return xs[0]; }
function run(n: number): number {
  let sum: number = 0;
  for (let i: number = 0; i < 1000000; i = i + 1) {
    if (i < -1000000) { sum = sink(i); }
    sum = sum + 3;
  }
  return sum + n * 0;
}
let total: number = 0;
for (let k: number = 0; k < 20; k = k + 1) { total = total + run(k); }
console.log("call_t0_floor=" + total);
