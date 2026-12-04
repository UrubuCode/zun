// A timer set inside a bridged callee fires after the script and after the
// microtasks, and the bridged call does not wait for it.
function arm(tag: number): number {
  setTimeout(() => { console.log("timer " + tag); }, 0);
  queueMicrotask(() => { console.log("micro " + tag); });
  return 1;
}
function hot(tag: number): number {
  let s: number = 0;
  for (let i: number = 0; i < 1000; i = i + 1) { s = s + 1; }
  s = s + arm(tag);
  console.log("after arm " + tag);
  return s;
}
let t: number = 0;
for (let k: number = 0; k < 8; k = k + 1) { t = t + hot(k); }
console.log("done " + t);
