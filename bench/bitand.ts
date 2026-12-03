// `i & 15` on a `number`: the ToInt32 lowering uses a floating-point remainder
// per operand. Paired with `bitand_free.ts`, the identical loop without the
// bitwise operation.
function run(): number {
  let sum: number = 0;
  for (let i: number = 0; i < 100000; i = i + 1) { sum = sum + (i & 15); }
  return sum;
}
let total: number = 0;
for (let c: number = 0; c < 1500; c = c + 1) { total = total + run(); }
console.log("bitand=" + total);
