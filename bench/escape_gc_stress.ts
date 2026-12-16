// Allocation-heavy code around scalar-replaced objects, for
// `ZUN_GC_VERIFY=1 ZUN_GC_STRESS=1`: objects built by a callee and only read by
// name disappear, while arrays, strings, escaping objects and closures around
// them keep the collector busy. Every line below is also what node prints.
function mk(x: number) {
  return { x: x, y: x * 2, tag: "t" + x };
}
function pair(a: number, b: number) {
  return { a: a, b: b };
}
function churn(n: number): number {
  let total = 0;
  const keep: any[] = [];
  for (let i = 0; i < n; i++) {
    const p = mk(i);
    const junk = [i, i + 1, i + 2].map((v) => v * 2);
    const q = pair(junk[0], junk[2]);
    total += p.x + p.y + q.a + q.b + p.tag.length;
    if (i % 50 === 0) {
      const e = mk(i);
      keep.push(e);
    }
  }
  let kept = 0;
  for (const k of keep) kept += k.x + k.tag.length;
  return total + kept;
}
function across(n: number): number {
  let s = 0;
  for (let i = 0; i < n; i++) {
    const o = mk(i);
    try {
      o.x = o.x + 1;
      if (i % 7 === 0) throw new Error("e" + i);
      s += o.x;
    } catch (e) {
      s += o.y + String((e as Error).message).length;
    }
  }
  return s;
}
console.log(churn(4000));
console.log(across(4000));
