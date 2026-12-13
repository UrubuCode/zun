// Parameters assigned and captured, beside defaults, rests and patterns.
const t = (n: string, f: () => any) => { try { console.log(n, f()); } catch (e) { console.log(n, String(e)); } }; const ty = (x: any) => typeof x + ":" + x;
function mk(): any {
  function a(n: any, o: any = 1) { const b = ty(n); n = n + 1; return [b, (() => n)(), o]; }
  function b(n: any = 5) { const b = ty(n); n++; const g = () => n; n++; return [b, g(), n]; }
  function c(n: any, ...r: any[]) { const b = ty(n) + ty(r.length); n = "z"; r = [9]; return [b, (() => n + r.join())()]; }
  function d(n: any, o: any = n) { const b = ty(o); n = 7; o = 8; return [b, (() => n + o)()]; }
  function e(n: any, o: any = () => n) { const b = o(); n = 3; return [b, o(), (() => n)()]; }
  function f(this: any, n: any, o: any = 2) { n = this.k + n; return [(() => n + this.k)(), o]; }
  const h = (n: any, o = "d") => { const b = ty(n); n += o; return [b, (() => n)()]; };
  const i = (n: number, o: number = 4) => { n = n * o; const g = () => { n++; return n; }; g(); return [g(), n]; };
  function* j(n: any, o: any = 1): any { yield ty(n); n = n + o; const g = () => n; yield g(); }
  async function k(n: any, o: any = 1) { const b = ty(n); n = o; await null; return [b, (() => n)()].join(); }
  function l(n: any, { x, y = 3 }: any = {}) { const b = ty(n) + ty(y); n = x; y = 4; return [b, (() => [n, y].join())()]; }
  function m(n: any, o: any = 1) { if (n > 0) { n = n - 1; return m(n, () => n); } return typeof o === "function" ? o() : o; }
  return { a, b, c, d, e, f, h, i, j, k, l, m, k2: 100 };
}
const q = mk(); t("a", () => q.a(-1).join()); t("a2", () => q.a(-1, 2).join()); t("b", () => q.b().join() + q.b(1).join()); t("c", () => q.c(1, 2, 3).join()); t("d", () => q.d(1).join() + q.d(1, 2).join()); t("e", () => q.e(1).join()); t("f", () => q.f.call({ k: 10 }, 1).join()); t("h", () => q.h("s").join()); t("i", () => q.i(2).join()); t("j", () => [...q.j(1)].join()); t("l", () => q.l(1, { x: 2 }).join() + q.l(1).join()); t("m", () => q.m(3)); q.k(1).then((v: any) => console.log("k", v));
class C { m(n: any, o: any = 1) { const b = ty(n); n = n + o; return [b, (() => n)()].join(); } static s(n: any, ...r: any[]) { const b = ty(n); n = r.length; return [b, (() => n)()].join(); } constructor(n: any, o: any = 1) { const b = ty(n); n = 2; console.log(b, (() => n)(), o); } } t("cm", () => new C(1).m(3)); t("cs", () => C.s(3, 4)); function top1(n: any, o: any = 1) { const b = ty(n); n = 2; return [b, (() => n)(), o].join(); } t("top", () => top1(1)); export {};
