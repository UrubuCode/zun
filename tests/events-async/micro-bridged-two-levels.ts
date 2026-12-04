// The bridged callee calls another function that queues the microtask.
function inner(tag: number): number { queueMicrotask(() => { console.log("micro " + tag); }); return 1; }
function outer(tag: number): number { const r: number = inner(tag); console.log("outer " + tag); return r; }
function hot(tag: number): number {
  let s: number = 0;
  for (let i: number = 0; i < 1000; i = i + 1) { s = s + 1; }
  s = s + outer(tag);
  console.log("after outer " + tag);
  return s;
}
let t: number = 0;
for (let k: number = 0; k < 8; k = k + 1) { t = t + hot(k); }
console.log("done " + t);
