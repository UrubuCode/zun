// Upper bound, not the item-5 shape: counter and accumulator both integers, so
// the body arithmetic is integer too. The i32 accumulator wraps; the value is
// not comparable with the other two and is not meant to be.
function run(): int {
  let sum: int = 0;
  for (let i: int = 0; i < 100000; i = i + 1) { sum = sum + (i * 3 - 1); }
  return sum;
}
let total: int = 0;
for (let c: int = 0; c < 1500; c = c + 1) { total = total + run(); }
console.log("fc_allint=" + total);
