// Parameter properties in classes that close over a function's variables.
const t = (n: string, g: () => any) => { try { console.log(n, g()); } catch (e) { console.log(n, String(e)); } };
(function () { const K: any = "kk"; class C { constructor(public z: any = K) {} } t("pp", () => new C().z); })();
(function () { const K: any = "kk"; class C { z: any; constructor(z: any = K) { this.z = z; } } t("ctor", () => new C().z); })();
(function () { const K: any = "kk"; class C { z: any; constructor(public y: any, z: any = K) { this.z = z; } } t("mix", () => new C(1).z); })();
(function () { const K: any = "kk"; class B { w: any; constructor(w: any) { this.w = w; } } class C extends B { constructor(public z: any = K) { super(z); } } t("sub", () => new C().z + new C().w); })();
(function () { const K: any = "kk"; class B { b: any; constructor(b: any) { this.b = b; } } class C extends B { own: any = "own"; constructor(readonly z: any = K, private q = 2) { super(z + "!"); this.own += this.z + this.q; } get() { return [this.b, this.z, this.q, this.own, K].join(); } } t("order", () => new C().get()); t("order2", () => new C(5, 6).get()); })();
(function () { const K: any = "kk"; class C { f: any = "f"; constructor(public z: any, { w = K }: any = {}) { this.f += this.z + w; } } t("pattern", () => new C(1).f); const M = (B: any) => class extends B { constructor(public m: any) { super(m, {}); } }; const X: any = M(C); t("mixin", () => { const x = new X(9); return [x.m, x.z, x.f].join(); }); })();
