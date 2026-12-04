// Control for `field_read.ts`: same store, a constant instead of the field read.
class Cell { v: number = 3; w: number = 0; }
function run(c: Cell): number {
  let sum: number = 0;
  for (let i: number = 0; i < 100000; i = i + 1) { sum = sum + 3; c.w = sum; }
  return sum;
}
const cell: Cell = new Cell();
let total: number = 0;
for (let k: number = 0; k < 1500; k = k + 1) { total = total + run(cell); }
console.log("field_noread=" + total);
