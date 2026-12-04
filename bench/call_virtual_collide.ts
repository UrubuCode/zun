// Identical to `call_virtual.ts` except the method is named `step`, which a
// prelude class also defines. Virtual slots are assigned by method NAME across
// the module, so this collides; before the null-slot bridge it kept `run`
// interpreted (60.9 s against 0.4 s).
class Base { step(x: number): number { return x + 3; } }
class Derived extends Base { step(x: number): number { return x + 3; } }
function run(o: Base): number {
  let sum: number = 0;
  for (let i: number = 0; i < 100000; i = i + 1) { sum = o.step(sum); }
  return sum;
}
const o: Base = new Derived();
let total: number = 0;
for (let k: number = 0; k < 1500; k = k + 1) { total = total + run(o); }
console.log("call_virtual_collide=" + total);
