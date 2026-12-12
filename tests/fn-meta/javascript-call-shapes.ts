// JavaScript call shapes: extra, missing and function-valued arguments.
let log: string[] = []; const t = (n: any) => { log.push(String(n)); return n; };
function two(a: any, b: any) { return a + "," + b; }
function none() { return "none"; }
class C { m(a: any) { return "m" + a; } z() { return "z"; } static s(a: any) { return "s" + a; } constructor(public v?: any) {} o(a?: any, b?: any, ...r: any[]) { return [a, b, r.length].join("/"); } }
class D extends C { constructor(a: any) { super(a, t("sup")); } m(a: any) { return "D" + super.m(a, t("ms")); } }
const c = new C(1); const f2 = two, f0 = none; const arrow = (a: any) => "ar" + a;
console.log((two as any)(t(1), t(2), t(3)), (none as any)(t(4)), (c.m as any)(5), (c as any).m(t(6), t(7)), (f2 as any)(t(8), 9, t(10)), (f0 as any)(t(11)));
console.log((arrow as any)(t(12), t(13)), (C as any).s(1, t(14)), new D(3).v, new D(3).m(4), log.join(" "));
console.log(c.o(), c.o(1), c.o(1, 2), c.o(1, 2, 3, 4));
function r(...x: any[]) { return x.map((v) => typeof v).join(); }
const fn: any = function () { return 1; };
console.log(r(fn, 1, () => 2, two), (r as any).call(null, fn), [1].map(fn)[0], r(...[fn, "s"]));
function mid(a: any, b: any = 2, d?: any) { return [a, b, d].join(); }
console.log(mid(1), mid(1, undefined, 3), mid(1, 5));
function v1(): void { return console.log("void"); } const v2 = (): void => v1(); v1(); console.log(v2());
function fin(): void { try { return v1(); } finally { console.log("finally"); } } fin();
class A { async run() { await null; return 2; } async none() {} async *g() { yield 1; } }
new A().run().then((v) => console.log("async", v)); new A().none().then((v) => console.log("none", v));
