// Control for `bitand.ts`: same loop shape, one f64 add instead of the bitwise op.
function run(): number {
  let sum: number = 0;
  for (let i: number = 0; i < 100000; i = i + 1) { sum = sum + (i + 15); }
  return sum;
}
let total: number = 0;
for (let c: number = 0; c < 1500; c = c + 1) { total = total + run(); }
console.log("bitand_free=" + total);
