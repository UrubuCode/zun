// Own properties defined over the declared members of an instance.
const t = (n: string, f: () => any) => { try { console.log(n, f()); } catch (e) { console.log(n, String(e)); } };
class My extends Error { constructor(m: string) { super(m); Object.defineProperty(this, "name", { value: "First", writable: true, configurable: true, enumerable: false }); } }
t("typed", () => { const e = new My("m"); const a = e.name; e.name = "Second"; return [a, e.name, String(e), (e.stack as string).split("\n")[0]].join(" | "); });
t("any", () => { const e: any = new My("m"); e.name = "Second"; return [e.name, String(e), Object.keys(e).join(), JSON.stringify(Object.getOwnPropertyDescriptor(e, "name"))].join(" | "); });
t("plain", () => { const e: any = new Error("m"); Object.defineProperty(e, "name", { value: "A", writable: true }); e.name = "B"; return [e.name, String(e)].join(" | "); });
t("message", () => { const e: any = new Error("m"); Object.defineProperty(e, "message", { value: "A", writable: true }); e.message = "B"; return [e.message, String(e)].join(" | "); });
t("computed", () => { const e: any = new My("m"); const k = "name"; e[k] = "C"; return [e[k], e.name].join(" | "); });
t("inside", () => { class In extends Error { constructor() { super("x"); Object.defineProperty(this, "name", { value: "A", writable: true }); this.name = "B"; } } const e = new In(); return [e.name, String(e)].join(" | "); });
t("field", () => { class F { x = 1; } const f: any = new F(); Object.defineProperty(f, "x", { value: 2, writable: true }); f.x = 3; const g = new F(); Object.defineProperty(g, "x", { value: 2, writable: true }); g.x = 3; return [f.x, g.x].join(" | "); });
export {};
