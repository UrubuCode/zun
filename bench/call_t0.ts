// Tier 0 call cost: one interpreted call to `add3` per loop iteration.
// Each method carries an unreachable `CallRest`, inside the loop where there is
// one, which the JIT declines ("opcode CallRest"). That keeps the caller's loop
// out of OSR and the callee off Tier 1, so the measured call really goes
// through the interpreter's `Call` arm into `call_inner`.
function sink(...xs: number[]): number { return xs[0]; }
function add3(x: number): number {
  if (x < -1000000) { return sink(x); }
  return x + 3;
}
function run(n: number): number {
  let sum: number = 0;
  for (let i: number = 0; i < 1000000; i = i + 1) {
    if (i < -1000000) { sum = sink(i); }
    sum = add3(sum);
  }
  return sum + n * 0;
}
let total: number = 0;
for (let k: number = 0; k < 20; k = k + 1) { total = total + run(k); }
console.log("call_t0=" + total);
