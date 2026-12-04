// One virtual call per iteration, on a receiver whose static type is the base
// class. Paired with `call_tiny.ts` history and `call_inline.ts`: the callee
// body is the same `x + 3`.
class Base { zzBump3(x: number): number { return x + 3; } }
class Derived extends Base { zzBump3(x: number): number { return x + 3; } }
function run(o: Base): number {
  let sum: number = 0;
  for (let i: number = 0; i < 100000; i = i + 1) { sum = o.zzBump3(sum); }
  return sum;
}
const o: Base = new Derived();
let total: number = 0;
for (let k: number = 0; k < 1500; k = k + 1) { total = total + run(o); }
console.log("call_virtual=" + total);
