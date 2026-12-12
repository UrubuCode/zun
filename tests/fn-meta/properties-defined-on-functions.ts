// Object.assign and the define functions answer the function or class they were given.
function t(n: string, f: any) { try { console.log(n, f()); } catch (e: any) { console.log(n, e.message); } }
t("decl", () => { function q() { return 7; } const r: any = Object.assign(q, { p: 1 }); return typeof r + r.p + r() + (r === q); });
t("expr", () => { const r: any = Object.assign(function () { return 7; }, { p: 1 }); return typeof r + r.p + r(); });
t("arrow", () => { const r: any = Object.assign(() => 7, { p: 1 }); return typeof r + r.p + r(); });
t("any", () => { const f: any = () => 7; const r: any = Object.assign(f, { p: 1 }, { z: 2 }); return typeof r + r.p + r() + r.z; });
t("class", () => { class K {} const r: any = Object.assign(K, { p: 1 }); return typeof r + r.p + (r === K); });
t("src", () => { const f: any = () => 7; f.a = 1; return JSON.stringify(Object.assign({}, f)); });
function f(a: any): number { return 1; } const g: any = Object.defineProperty(f, "x", { value: 3, enumerable: true, configurable: true }); console.log(typeof g, g === f, (f as any).x, g.name);
const h: any = Object.defineProperties(f, { y: { value: 4, enumerable: true }, z: { get() { return 5; } } }); console.log(typeof h, h === f, (f as any).y, (f as any).z, Object.keys(f).join());
class K { static s = 1; static m() {} } const k: any = Object.defineProperties(K, { q: { value: 9, enumerable: true } }); console.log(k === K, (K as any).q, Object.keys(Object.getOwnPropertyDescriptors(K)).sort().join());
const c2: any = Object.defineProperty(K, "w", { value: 2 }); console.log(c2 === K, typeof c2, c2.w); const ar: any = Object.getOwnPropertyDescriptors([1]); console.log(Object.keys(ar).join(), ar[0].value);
const fz = Object.freeze(function () {}); console.log(typeof fz, Object.isFrozen(fz)); const as: any = Object.assign(function () { return 7; }, { p: 1 }); console.log(typeof as, as.p, as());
