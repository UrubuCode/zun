// Escape analysis (`zun_sema::inline` + `zun_sema::scalar_literals`): an object
// returned by a tiny callee and only read by name in the caller's frame.
//   inlined   const p = mk(i); a += p.x + p.y        -- no allocation once inlined
//   escaping  const p = mk(i); keep = p; a += p.x    -- the control: p escapes
// A/B inside one binary: run with and without ZUN_NO_ESCAPE_ANALYSIS=1.
function mk(x: number) {
  return { x: x, y: x * 2 };
}
function inlined(n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) {
    const p = mk(i);
    a += p.x + p.y;
  }
  return a;
}
function escaping(n: number): number {
  let a = 0;
  let keep: any = null;
  for (let i = 0; i < n; i++) {
    const p = mk(i);
    keep = p;
    a += p.x;
  }
  return a + (keep === null ? 0 : 1);
}
const N = 3000000;
let t = Date.now();
const r1 = inlined(N);
const t1 = Date.now() - t;
t = Date.now();
const r2 = escaping(N);
const t2 = Date.now() - t;
console.log("inlined", r1, t1 + "ms", "escaping", r2, t2 + "ms");
