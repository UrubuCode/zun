"use strict";
class Node { v: number; next: Node | null; constructor(v: number) { this.v = v; this.next = null; } }
const live: any = { count: 0, node: null, other: null };
const churn = (n: number) => {
  let a = 0;
  let chain: Node | null = null;
  for (let i = 0; i < n; i++) {
    const t = new Node(i);
    t.next = chain;
    if ((i & 7) === 0) chain = null; else chain = t;
    live.count = i;
    live.node = t;
    const arr = [i, i + 1, i + 2];
    live.other = arr;
    if (live.count === i) a++;
    const u = new Node(i + 1);
    if (live.count === i) a++;
    live.node = u;
  }
  return a;
};
console.log(churn(3000));
console.log(live.count, live.node.v, live.node.next === null, live.other.length, live.other[2]);
const holder: any = { a: 0 };
const grow = (n: number) => {
  let r = 0;
  for (let i = 0; i < n; i++) {
    holder.a = new Node(i);
    const junk = new Node(i);
    if (holder.a !== undefined) r++;
    junk.v = r;
  }
  return r;
};
console.log(grow(3000), holder.a.v);
