// A promise created inside a bridged callee and handled by the caller: the reaction
// runs once, after the script's synchronous part, on the same scheduler.
function make(tag: number): Promise<number> { return Promise.resolve(tag * 10); }
function hot(tag: number): number {
  let s: number = 0;
  for (let i: number = 0; i < 1000; i = i + 1) { s = s + 1; }
  make(tag).then((v: number) => { console.log("then " + tag + " " + v); });
  console.log("after make " + tag);
  return s;
}
let t: number = 0;
for (let k: number = 0; k < 8; k = k + 1) { t = t + hot(k); }
console.log("done " + t);
