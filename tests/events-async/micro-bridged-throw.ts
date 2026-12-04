// A bridged callee queues a microtask and then throws: the exception propagates to
// the compiled caller's handler and the microtask still runs later.
function boom(tag: number): number {
  queueMicrotask(() => { console.log("micro " + tag); });
  throw new Error("boom " + tag);
}
function hot(tag: number): number {
  let s: number = 0;
  for (let i: number = 0; i < 1000; i = i + 1) { s = s + 1; }
  try { s = s + boom(tag); } catch (e: any) { console.log("caught " + e.message); }
  console.log("after boom " + tag);
  return s;
}
let t: number = 0;
for (let k: number = 0; k < 8; k = k + 1) { t = t + hot(k); }
console.log("done " + t);
