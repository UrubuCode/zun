// Parameter and pattern defaults, and computed pattern keys, close over outer variables.
function f() { const K: any = "kk";
 const t = (n: string, g: () => any) => { try { console.log(n, g()); } catch (e) { console.log(n, String(e)); } };
 t("arrow", () => { const g = (a: any = K) => a; return g(); });
 t("fnexpr", () => { const g = function (a: any = K) { return a; }; return g(); });
 t("method", () => { const o: any = { m(a: any = K) { return a; } }; return o.m(); });
 t("decl", () => { function g(a: any = K) { return a; } return g(); });
}
f();
const u = (n: string, g: () => any) => { try { console.log(n, g()); } catch (e) { console.log(n, String(e)); } };
(function () { const J = 5; class C { d(a = J) { return a; } } u("num", () => new C().d()); })();
(function () { const K: any = "kk"; class C { static s(a = K) { return a; } } u("static", () => C.s()); })();
(function () { const K: any = "kk"; class C { z: any; constructor(z: any = K) { this.z = z; } } u("ctor", () => new C().z); })();
(function () { const K: any = "kk"; class D { d({ q = K }: any = {}) { return q; } } u("destr", () => new D().d()); })();
(function () { const K: any = "kk"; class D { d({ q = K }: any) { return q; } } u("destr2", () => new D().d({})); })();
(function () { const K: any = "kk"; const g = ({ q = K }: any = {}) => q; u("destr arrow", () => g()); u("destr nested", () => { const h = ({ q = K }: any = {}) => q; return h(); }); u("arr", () => { const h = ([q = K]: any = []) => q; return h(); }); })();
(function () { const K: any = "kk"; u("gen", () => { function* g(a: any = K) { yield a; } return [...g()].join(); }); u("rest", () => { const h = (a: any = K, ...r: any[]) => a + r.length; return h(undefined, 1); }); u("self", () => { const h = (n: number, a: any = h): any => n ? h(0) : typeof a; return h(1); }); })();
(function () { let K: any = 1; u("mut", () => { const h = (a: any = K++) => a; h(); return h() + ":" + K; }); u("prev", () => { const h = (a: any, b: any = a + K) => b; return h(1); }); })();
(function () { const K: any = "kk"; const key: any = "w"; const o: any = { w: 7 };
 const a = () => { const { [key]: v, z = K } = o; return v + z; };
 const b = () => { const r: any[] = []; for (const { z = K } of [{}, { z: 1 }] as any) r.push(z); return r.join(); };
 const c = () => { const [p = K, [q = key] = []] = [] as any; return p + q; };
 let n: any; const d = () => { ({ n = K } = {} as any); return n; };
 const e = () => () => { const { z: { y = K } = {} as any } = {} as any; return y; };
 console.log(a(), b(), c(), d(), e()()); })();
