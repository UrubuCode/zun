// One call to a tiny function per iteration. Paired with `call_inline.ts`, the
// same arithmetic written in the loop body, so the difference is the call.
function add3(x: number): number { return x + 3; }
function run(): number {
  let sum: number = 0;
  for (let i: number = 0; i < 100000; i = i + 1) { sum = add3(sum); }
  return sum;
}
let total: number = 0;
for (let k: number = 0; k < 1500; k = k + 1) { total = total + run(); }
console.log("call_tiny=" + total);
