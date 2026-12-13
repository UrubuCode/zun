// `new` and `instanceof` on a function declared in an enclosing function.
const t = (n: string, g: () => any) => { try { const v = g(); console.log(n, typeof v === "object" ? JSON.stringify(v) : v); } catch (e) { console.log(n, String(e)); } };
const R: any = {};
(function (): void {
  function T(this: any, x: any): void { this.b = x; }
  T.prototype.hi = function (this: any) { return "hi" + this.b; };
  function mk(x: any): any { return new T(x); }
  function mk2(x: any): any { return new (T as any)(x); }
  const mk4 = (x: any) => new (T as any)(x);
  const E: any = function (this: any, x: any): void { this.b = x; };
  function mk3(x: any): any { return new E(x); }
  R.mk = mk; R.mk2 = mk2; R.mk3 = mk3; R.mk4 = mk4; R.direct = new (T as any)(1); R.T = T; R.is = (v: any) => v instanceof T;
})();
t("mk", () => R.mk(5)); t("mk2", () => R.mk2(5)); t("mk3", () => R.mk3(5)); t("mk4", () => R.mk4(5)); t("direct", () => R.direct); t("hi", () => R.mk(6).hi()); t("is", () => [R.is(R.mk(1)), R.is({})].join());
function G(this: any, x: any) { this.g = x; } function mg(x: any): any { return new (G as any)(x); } t("top", () => mg(1));
const u = (n: string, g: () => any) => { try { console.log(n, g()); } catch (e) { console.log(n, String(e)); } };
(function (): void { function T(this: any, x: any): void { this.b = x; } function mk(x: any): any { return new T(x); } u("a", () => mk(1).b); })();
(function (): void { function T(this: any, x: any): void { this.b = x; } const mk = (x: any) => { const k: any = T; return new k(x); }; u("b", () => mk(1).b); })();
(function (): void { function T(x: any) { return x; } function mk(x: any): any { return T(x); } u("c", () => mk(1)); })();
(function (): void { function T(x: any) { return x; } function mk(): any { return typeof T; } u("d", () => mk()); })();
(function (): void { function T(this: any, x: any) { this.b = x; } function mk(): any { return typeof T; } u("e", () => mk()); })();
(function (): void { function Tee(this: any, x: any) { this.b = x; } function mk(): any { return typeof Tee; } u("f", () => mk()); })();
(function (): void { function T(this: any, x: any) { this.b = x; } const z = new (T as any)(3); u("g", () => z.b); u("h", () => new (T as any)(4).b); })();
