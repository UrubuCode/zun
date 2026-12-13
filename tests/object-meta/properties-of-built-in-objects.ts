// Properties a program gives to built-in objects of a known type, and text keys of an array.
const d = new Date(0); d.foo = true; console.log(d.foo, d.getTime(), (d as any).bar);
const e = new Error("x"); e.extra = [1]; console.log(e.extra, e.nothing);
const w = new WeakMap(); w.foo = 1; const r = new WeakRef({}); r.foo = 2; console.log(w.foo, r.foo);
const u = new URL("http://a/"); u.foo = "u"; console.log(u.foo, u.host);
const a = [1, 2]; a["00"] = 5; a[""] = 6; a["\n"] = 7; a["\\"] = 8; a["1"] = 9; console.log(Object.keys(a).length, a["00"], a[""], a["\n"], a["\\"], a["1"], a[1], a.length);
console.log(Function.prototype.toString.call(Date), String(Date));
const reg: any = new FinalizationRegistry(() => {}); reg.register({}); [reg].forEach((x) => x.register({})); console.log("ok");
const p: any = new Proxy(() => {}, () => {}); console.log(typeof p);
