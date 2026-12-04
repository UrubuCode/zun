// Control for `call_tiny.ts`: the callee's body written in the loop.
function run(): number {
  let sum: number = 0;
  for (let i: number = 0; i < 100000; i = i + 1) { sum = sum + 3; }
  return sum;
}
let total: number = 0;
for (let k: number = 0; k < 1500; k = k + 1) { total = total + run(); }
console.log("call_inline=" + total);
