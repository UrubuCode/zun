// delete through a proxy.
const v: any = { D: 1, E: 2, F: 3 }; const s = Symbol("s"); v[s] = 1;
const p: any = new Proxy(v, { deleteProperty(t: any, k: any): boolean { console.log("trap", String(k)); return k === "no" ? false : Reflect.deleteProperty(t, k); } });
console.log(delete p.D, "D" in v); console.log(delete p["E"], "E" in v); console.log(Reflect.deleteProperty(p, "F"), "F" in v); console.log(delete p[s], s in v); try { delete p.no; } catch (e) { console.log(String(e)); } console.log(Reflect.deleteProperty(p, "no"));
const plain: any = new Proxy({ a: 1 } as any, {}); console.log(delete plain.a, "a" in plain); const arr: any = new Proxy([1, 2], {}); console.log(delete arr[0], 0 in arr); const typed = new Proxy({ z: 1 } as any, { deleteProperty: () => true }); console.log(delete typed.z); const fz: any = new Proxy(Object.freeze({ q: 1 }), {}); try { delete fz.q; } catch (e) { console.log((e as any).name); }
const r = Proxy.revocable({} as any, {}); r.revoke(); try { delete r.proxy.x; } catch (e) { console.log(String(e)); } export {};
