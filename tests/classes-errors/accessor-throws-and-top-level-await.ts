class D { get path(): any { throw new Error("boom"); } set v(x: any) { throw new Error("set" + x); } get [Symbol.iterator](): any { throw new Error("it"); } }
const d: any = new D(); const key: any = "path"; const lit: any = { get g() { throw new Error("lit"); } };
const t = (f: any) => { try { f(); return "none"; } catch (e: any) { return e.message; } finally { } };
try { d.path; console.log("after"); } catch (e: any) { console.log("caught", e.message); }
try { d[key]; } catch (e: any) { console.log("caught", e.message); } try { d.v = 3; } catch (e: any) { console.log("caught", e.message); } try { lit.g; } catch (e: any) { console.log("caught", e.message); }
console.log(t(() => d.path), t(() => (d as D).path));
function mk(): any { const f: any = function () { return 1; }; f.foo = "bar"; return f; } const o: any = { m: function (): any { return mk(); } };
const g: any = o.m(); console.log(g(), g.foo, g.nope, typeof g); g.z = 5; const held: any[] = [g]; console.log(held[0].z, held[0].foo, Object.keys(held[0]).join());
console.log(await 1, await { a: 1 }.a, await Promise.resolve("p"), await null, await { then(r: any) { r("th"); } } as any);
try { await Promise.reject(new Error("rj")); } catch (e: any) { console.log(e.message); }
