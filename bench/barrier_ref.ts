// One reference store into a long-lived object per iteration: the write
// barrier's path. Paired with `barrier_num.ts`, which stores a number into the
// same object instead, so the difference is the reference store.
class Node { next: Node | null = null; v: number = 0; }
function run(holder: Node, a: Node, b: Node): number {
  let n: number = 0;
  for (let i: number = 0; i < 100000; i = i + 1) { holder.next = a; holder.next = b; n = n + 1; }
  return n;
}
const holder: Node = new Node();
const a: Node = new Node();
const b: Node = new Node();
let total: number = 0;
for (let k: number = 0; k < 1500; k = k + 1) { total = total + run(holder, a, b); }
console.log("barrier_ref=" + total);
