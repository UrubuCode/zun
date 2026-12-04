// The same rule as `micro-bridged-callee.ts`, for the other bridge: a compiled
// caller reaching its callee through a *function value* (`CallIndirect`, which
// carries a closure environment and so takes its own bridge). A microtask the
// callee queues belongs to the program's queue, so every `micro` line follows
// every `sum` line -- never its own.
//
// The shape is narrow on purpose: `hot` must compile, so it holds no string
// concatenation, and the function value must be concrete and closure-free, so it
// is a plain function assigned to a local. A caller that stays interpreted, or a
// value the typed JIT refuses, would not reach the bridge at all.
function sched(tag: number): number { queueMicrotask(() => { console.log("micro " + tag); }); return 1; }
function hot(n: number): number {
  let g: (tag: number) => number = sched;
  let s: number = 0;
  for (let i: number = 0; i < n; i = i + 1) { s = s + g(i); }
  return s;
}
console.log("sum " + hot(4));
console.log("sum " + hot(4));
console.log("sum " + hot(4));
console.log("end");
