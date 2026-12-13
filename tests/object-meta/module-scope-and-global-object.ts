// Names that no scope binds: the module's bindings are not properties of the global object.
var data: any = []; const typed = 4; let s = "m"; const g: any = globalThis;
const t = (n: string, f: () => any) => { try { console.log(n, f()); } catch (e) { console.log(n, String(e)); } };
t("in", () => ["data" in g, "typed" in g, g.data, g.hasOwnProperty("s"), Object.getOwnPropertyDescriptor(g, "data")].join()); t("keys", () => Object.keys(g).filter((k) => ["data", "typed", "s", "g", "t"].includes(k)).join()); t("typeof", () => new Function("return typeof data")());
g.data = 5; g["typed"] = "x"; g.s = 1; t("after", () => [JSON.stringify(data), typed, s, g.data, g.typed, g.s].join()); t("fn", () => new Function("return [data, typed, s].join()")()); (() => { t("inner", () => [JSON.stringify(data), typed, s].join()); })(); t("del", () => [delete g.data, "data" in g, JSON.stringify(data)].join());
Object.defineProperty(g, "zz", { get() { return 5; }, set(v) { g.got = v; }, configurable: true }); t("acc", () => new Function("return zz")()); t("acc2", () => new Function("return typeof zz + zz")()); t("set", () => { new Function("zz = 9")(); return g.got; });
t("builtins", () => new Function("return typeof console + typeof performance + typeof data")());
t("implicit", () => [new Function("x9 = 5; return x9")(), g.x9].join()); g.y9 = 1; t("write", () => [new Function("y9 = 7; return y9 + 1")(), g.y9].join()); t("compound", () => [new Function("y9 += 2; y9++; return y9")(), g.y9].join()); t("strict", () => new Function("'use strict'; zq = 1")()); t("fnval", () => [new Function("ff = function () { return 3 }; return ff()")(), typeof g.ff].join());
t("module strict", () => { (nope as any) = 1; }); t("module write", () => { y9 = 20; return g.y9; }); Object.defineProperty(g, "ro", { value: 1 }); t("ro", () => new Function("ro = 2; return ro")()); t("getter", () => { let n = 0; Object.defineProperty(g, "cnt", { get: () => ++n, configurable: true }); return [cnt, cnt, typeof cnt].join(); });
declare var y9: any, cnt: any, nope: any;
export {};
