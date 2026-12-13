// Returning early from a derived constructor whose base is a run-time value.
const t = (n: string, g: () => any) => { try { console.log(n, g()); } catch (e) { console.log(n, String(e)); } };
const R: any = {}; (function () { class Y { n: any; constructor(type?: any, o: any = undefined) { this.n = arguments.length; } } class Z { n: any; constructor(a?: any, b?: any) { this.n = arguments.length; } m(a: any = 1) { return arguments.length; } } R.Y = Y; R.Z = Z; })();
class Base { b = 1; constructor(public opt?: any) {} } R.Base = Base;
(function () { const B: any = R.Base; class D extends B { #data: any; x = 5; constructor(early: any) { super(early); this.#data = "d"; if (early) return; this.x = 6; } get() { return this.#data + this.x; } } R.D = D; })();
t("early", () => new R.D(true).get()); t("late", () => new R.D(false).get());
(function () { const B: any = R.Base; class D extends B { constructor(k: any) { super(k); if (k === 1) return { other: 1 } as any; if (k === 2) return undefined; try { if (k === 3) return; } finally { this.f = "fin"; } [1].forEach(() => { return; }); } } R.F = D; })();
t("ret", () => [new R.F(1).other, new R.F(2).b, new R.F(3).f, new R.F(4).opt].join());
