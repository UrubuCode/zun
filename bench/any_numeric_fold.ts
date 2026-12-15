// `any` arithmetic over operands that are statically `number`
// (`zun_sema::numeric_fold`). Three kernels, each hot enough to reach Tier 1:
//   scalar   a += o.x          -- a scalar-replaced literal read back through `any`
//   arith    s = ((s as any) + ((i as any) * (0.5 as any))) as number
//   compare  if ((i as any) < (lim as any)) c++
// A/B inside one binary: run with and without ZUN_NO_NUMERIC_FOLD=1.
function scalar(n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) {
    const o = { x: i, y: i };
    a += o.x;
  }
  return a;
}
function arith(n: number): number {
  let s = 0;
  for (let i = 0; i < n; i++) {
    s = ((s as any) + ((i as any) * (0.5 as any))) as number;
  }
  return s;
}
function compare(n: number): number {
  let c = 0;
  const lim = n / 2;
  for (let i = 0; i < n; i++) {
    if ((i as any) < (lim as any)) c++;
  }
  return c;
}
const N = 3000000;
let t = Date.now();
const r1 = scalar(N);
const t1 = Date.now() - t;
t = Date.now();
const r2 = arith(N);
const t2 = Date.now() - t;
t = Date.now();
const r3 = compare(N);
const t3 = Date.now() - t;
console.log("scalar", r1, t1 + "ms", "arith", r2, t2 + "ms", "compare", r3, t3 + "ms");
