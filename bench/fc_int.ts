// Same loop with an integer counter and a float accumulator: the item-5 shape.
// One `conv` per iteration where the counter is read into the float body.
function run(): number {
  let sum: number = 0;
  for (let i: int = 0; i < 100000; i = i + 1) { sum = sum + ((i as number) * 3 - 1); }
  return sum;
}
let total: number = 0;
for (let c: number = 0; c < 1500; c = c + 1) { total = total + run(); }
console.log("fc_int=" + total);
