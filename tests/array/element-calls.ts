// Functions called as elements of an array: the array is `this`.
const fn: any = function (this: any) { return Array.isArray(this) + "r"; }; const t = (n: string, g: () => any) => { try { console.log(n, g()); } catch (e) { console.log(n, String(e)); } };
const l: any = [fn, 1, fn]; t("lit", () => l[0]()); t("lit2", () => l[2]()); const i: any = 2; t("var", () => l[i]()); const j = 0; t("num", () => l[j]()); t("str", () => l["0"]()); const q: any = []; q[1] = fn; t("set", () => q[1]()); t("arg", () => ([(a: any, b: any) => a + b] as any)[0](1, 2));
