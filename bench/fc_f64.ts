// Function-compiled counter loop, f64 counter. The inner loop is small and the
// function is called many times, so nearly all iterations run in
// function-compiled code rather than in the OSR-compiled form.
function run(): number {
  let sum: number = 0;
  for (let i: number = 0; i < 100000; i = i + 1) { sum = sum + (i * 3 - 1); }
  return sum;
}
let total: number = 0;
for (let c: number = 0; c < 1500; c = c + 1) { total = total + run(); }
console.log("fc_f64=" + total);
