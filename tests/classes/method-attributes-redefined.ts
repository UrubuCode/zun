// A descriptor that names no value keeps the method it redefines.
function t(n: string, g: () => any) { try { console.log(n, g()); } catch (e) { console.log(n, String(e)); } }
class P { go(): any { return 1; } get acc(): any { return 2; } stay() { return 3; } }
const d = (o: any, k: string) => { const x: any = Object.getOwnPropertyDescriptor(o, k); return x && [typeof x.value, typeof x.get, x.writable, x.enumerable, x.configurable].join(); };
Object.defineProperty(P.prototype, "go", { enumerable: true });
t("call", () => (new P() as any).go()); t("typed", () => new P().go()); t("desc", () => d(P.prototype, "go")); t("keys", () => Object.keys(P.prototype).join());
t("read", () => typeof P.prototype.go); t("in", () => "go" in new P());
Object.defineProperty(P.prototype, "acc", { enumerable: true });
t("acc", () => (new P() as any).acc); t("acc typed", () => new P().acc); t("acc desc", () => d(P.prototype, "acc"));
Object.defineProperties(P.prototype, { stay: { enumerable: true } }); t("stay", () => (new P() as any).stay());
class Q extends P {} t("sub", () => (new Q() as any).go());
