// `get message()` in subclasses of Error, with and without a message given.
const R: any = {}; const t = (n: string, g: () => any) => { try { console.log(n, g()); } catch (e) { console.log(n, String(e)); } };
class E1 extends Error { get message(): any { return "mine"; } } class E2 extends Error { constructor(m: any) { super(m); } get message(): any { return "mine"; } } class E3 extends TypeError { code = 1; get message() { return "c" + this.code; } } class E4 extends E1 {}
R.E1 = E1; R.E2 = E2; R.E3 = E3; R.E4 = E4;
for (const k of ["E1", "E3", "E4"]) { t(k, () => new R[k]().message); t(k + "s", () => String(new R[k]())); t(k + "own", () => new R[k]().hasOwnProperty("message")); }
t("typed", () => new E1().message); t("typed3", () => new E3().message); t("given", () => new R.E2("given").message); t("givent", () => new E2("given").message); t("undef", () => new R.E2(undefined).message);
t("plain", () => new Error().message === "" && !new Error().hasOwnProperty("message")); class E5 extends Error {} t("none", () => new E5().message === ""); t("stack", () => new R.E1().stack.split("\n")[0]);
