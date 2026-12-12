// A function converts through its own toString, valueOf or Symbol.toPrimitive.
const fn: any = function () { return "called"; };
fn.toString = function () { return "STR" + (this === fn); };
fn.valueOf = function () { return 42; };
console.log(`${fn}`, String(fn), +fn, fn + 1, fn * 2, fn > 41, [fn].join(), fn(), fn.toString());
const hinted: any = () => 1;
hinted[Symbol.toPrimitive] = (hint: string) => hint === "number" ? 7 : "hint:" + hint;
console.log(`${hinted}`, +hinted, hinted + "");
const bad: any = () => 1;
bad[Symbol.toPrimitive] = () => ({});
try { console.log(String(bad)); } catch (e: any) { console.log(e.name); }
const fallback: any = () => "src";
fallback.toString = 5;
fallback.valueOf = () => "value";
console.log(String(fallback));
console.log(Number(() => 1), (() => 1) + "");
const key: any = {}; key[fn] = 1;
console.log(Object.keys(key).join());
