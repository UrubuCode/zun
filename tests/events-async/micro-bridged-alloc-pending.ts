// A bridged callee that allocates heavily while promise reactions and microtasks
// queued by earlier iterations are still pending: nothing queued is lost or moved
// out from under the scheduler by the collections in between.
function churn(tag: number): number {
  let keep: number[] = [];
  for (let i: number = 0; i < 300; i = i + 1) { keep.push(i * tag); }
  let text: string = "";
  for (let j: number = 0; j < 40; j = j + 1) { text = text + "x"; }
  queueMicrotask(() => { console.log("micro " + tag + " " + keep.length + " " + text.length); });
  Promise.resolve(tag).then((v: number) => { console.log("then " + v + " " + keep[keep.length - 1]); });
  return keep.length;
}
function hot(tag: number): number {
  let s: number = 0;
  for (let i: number = 0; i < 1000; i = i + 1) { s = s + 1; }
  s = s + churn(tag);
  return s;
}
let t: number = 0;
for (let k: number = 0; k < 12; k = k + 1) { t = t + hot(k); }
console.log("done " + t);
