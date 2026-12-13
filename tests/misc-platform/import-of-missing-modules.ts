// import() of any expression, and of a module that does not exist.
const t = (n: string, p: Promise<any>) => p.then((v: any) => console.log(n, "ok", typeof v), (e: any) => console.log(n, e instanceof Error, e.name, e.code));
t("literal", import("./definitely-missing.mjs")); const u: any = "./nope-" + 1 + ".mjs"; try { t("any", import(u)); } catch (e) { console.log("sync", String(e)); }
(async () => { try { await import("./gone.mjs"); } catch (e: any) { console.log("await", e.name, e.code); } console.log("end"); })();
