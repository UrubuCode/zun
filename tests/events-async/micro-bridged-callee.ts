// A microtask queued inside a callee that the compiled caller reaches through the
// interpreter bridge belongs to the program's own queue: it runs after the script's
// synchronous part, in queue order, never at the end of the bridged call.
function sched(tag: number): number { queueMicrotask(() => { console.log("micro " + tag); }); return 1; }
function hot(tag: number): number {
  let s: number = 0;
  for (let i: number = 0; i < 1000; i = i + 1) { s = s + 1; }
  s = s + sched(tag);
  console.log("after sched " + tag);
  return s;
}
let t: number = 0;
for (let k: number = 0; k < 8; k = k + 1) { t = t + hot(k); }
console.log("done " + t);
