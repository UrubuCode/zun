// The index of function cells survives collections that move them.
const keep: any[] = [], s = new Set<any>(), w = new WeakMap<any, any>(); const mk = (i: number) => ({ i, f: () => i });
let junk: any[] = []; for (let i = 0; i < 600; i++) { const o = mk(i); keep.push(o.f); s.add(o.f); w.set(o.f, i); for (let k = 0; k < 20; k++) junk.push({ k, t: "x" + k, l: [k, i] }); if (junk.length > 5000) junk = []; }
let ok = 0, wk = 0; for (let i = 0; i < keep.length; i++) { if (s.has(keep[i])) ok++; if (w.get(keep[i]) === i && keep[i]() === i) wk++; } console.log(s.size, ok, wk); for (const f of keep.slice(0, 300)) s.delete(f); console.log(s.size, s.has(keep[0]), s.has(keep[599]));
