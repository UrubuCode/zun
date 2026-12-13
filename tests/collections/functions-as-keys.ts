// Functions as Map and Set keys and in array searches; RegExp.prototype.toString through any.
const f = () => 1, g = function () {}; const t = (n: string, h: () => any) => { try { console.log(n, JSON.stringify(h())); } catch (e) { console.log(n, String(e)); } };
t("map ctor", () => { const m = new Map<any, any>([[f, 1], [g, f]]); return [m.get(f), m.has(g), m.get(g) === f, m.size, [...m.keys()][0] === f]; });
t("map any", () => { const l: any = [[f, 1]]; const m: any = new Map(l); m.set(f, 2); return [m.get(f), m.size, m.delete(f), m.size]; });
t("set", () => { const s = new Set<any>([f, g, f]); return [s.size, s.has(f), [...s][0] === f, s.delete(g), s.size]; }); t("set any", () => { const l: any = [f, f]; const s: any = new Set(l); s.add(f); return [s.size, s.has(f)]; });
t("weak", () => { const w = new WeakMap<any, any>([[f, 1]]); const s = new WeakSet<any>([g]); return [w.get(f), s.has(g), s.has(f)]; });
t("arr", () => { const a: any[] = [f, g]; return [a.indexOf(g), a.includes(f), a.lastIndexOf(f), a.findIndex((x) => x === g), a.filter((x) => x === f).length, a[0] === f]; });
t("group", () => { const m: any = (Map as any).groupBy([1, 2, 3], (x: any) => (x % 2 ? f : g)); return [m.get(f), m.get(g)]; });
t("foreach", () => { const r: any[] = []; new Map<any, any>([[f, g]]).forEach((v, k) => r.push(k === f, v === g)); new Set<any>([f]).forEach((v) => r.push(v === f)); return r; });
t("entries", () => { const [[k, v]] = new Map<any, any>([[f, g]]); return [k === f, v === g, new Map(Object.entries({ f })).get("f") === f]; });
const re: any = /a/g; t("re", () => [re.toString(), re.hasOwnProperty("lastIndex"), typeof re.toString, re.valueOf() === re, re.toLocaleString()]);
t("is", () => [Object.is(f, f), Object.is(f, g), Object.is([f][0], f)]); const mkc = (n: number) => () => n; const c1 = mkc(1), c2 = mkc(2); t("closures", () => { const s = new Set<any>([c1, c2, c1]); return [s.size, s.has(c2), s.has(mkc(1)), [c1, c2].indexOf(c2), c1 === c1]; });
t("many", () => { const s = new Set<any>(), l: any[] = []; for (let i = 0; i < 3000; i++) { const h = () => i; l.push(h); s.add(h); } let ok = 0; for (const h of l) if (s.has(h)) ok++; return [s.size, ok]; });
