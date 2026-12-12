// Named properties defined on arrays, beside the elements.
const a: any = []; try { Object.defineProperty(a, "x", { value: 1, configurable: false }); console.log("ok", a.x); } catch (e: any) { console.log(e.message); }
const b: any = [1]; try { Object.defineProperty(b, "x", { value: 1 }); console.log("ok", b.x); } catch (e: any) { console.log(e.message); }
const c: any = [1]; try { Object.defineProperty(c, "y", { value: 2, enumerable: true }); console.log("ok", c.y, Object.keys(c).join()); } catch (e: any) { console.log(e.message); }
const m: any = new Map(); try { Object.defineProperty(m, "x", { value: 1 }); console.log("ok", m.x); } catch (e: any) { console.log(e.message); }
const o: any = {}; Object.defineProperty(o, "x", { value: 1 }); try { Object.defineProperty(o, "x", { value: 1 }); console.log("ok same"); } catch (e: any) { console.log(e.message); }
for (const t of [{}, []] as any[]) { try { Object.defineProperty(t, "k", { value: 1 }); console.log("ok", t.k); } catch (e: any) { console.log(e.message); } }
const r: any = [1, 2]; Object.defineProperty(r, "total", { configurable: true, get() { return this[0] + this[1]; } }); console.log(r.total, Object.keys(r).join(), r.length, JSON.stringify(r));
Object.defineProperty(r, "total", { value: 9, writable: false }); console.log(r.total, JSON.stringify(Object.getOwnPropertyDescriptor(r, "total")));
const fz: any = Object.freeze([1]); try { Object.defineProperty(fz, "z", { value: 1 }); console.log("bad"); } catch (e: any) { console.log(e.name); }
Object.defineProperties(r, { p: { value: 1, enumerable: true }, q: { value: 2 } }); console.log(Object.keys(r).join(), r.q, Object.getOwnPropertyNames(r).join());
const tagged: any = Object.defineProperty(["a"], "raw", { value: ["a"] }); console.log(tagged.raw[0], tagged.length);
const nw: any = []; Object.defineProperty(nw, "c", { value: 1, writable: false }); try { (function () { "use strict"; nw.c = 2; })(); } catch (e: any) { console.log(e.name); } console.log(nw.c);
