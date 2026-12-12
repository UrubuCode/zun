// `constructor` of errors, built-ins, functions and classes is the global itself.
const e: any = new Error("x"); const t: any = new TypeError("y"); class My extends Error {} const m: any = new My("z"); const te = new TypeError("q");
console.log(e.constructor === Error, t.constructor === TypeError, m.constructor === My, typeof e.constructor, e.constructor.name, t.constructor.name, te.constructor === TypeError, te.constructor.name);
try { null!.x; } catch (z: any) { console.log(z.constructor === TypeError, z.constructor.name); }
const d: any = new Date(0); const mp: any = new Map(); const r: any = /a/; const a: any = []; const o: any = {}; const p: any = Promise.resolve(); const f: any = () => 1; const u: any = new Uint8Array(1);
console.log(d.constructor === Date, mp.constructor === Map, r.constructor === RegExp, a.constructor === Array, o.constructor === Object, p.constructor === Promise, f.constructor === Function, u.constructor === Uint8Array, (5 as any).constructor === Number, ("" as any).constructor === String);
const c = new e.constructor("again"); console.log(c.message, c instanceof Error, Object.getPrototypeOf(e) === Error.prototype, Error.prototype.constructor === Error);
class Plain {} console.log((Plain as any).constructor === Function, (Map as any).constructor === Function);
class Base { x = 1; }
class Derived extends Base {}
Object.defineProperty(Derived.prototype, "constructor", { value: Base, writable: true, enumerable: false, configurable: true });
const derived: any = new Derived();
const base: any = new Base();
console.log(derived.constructor === Base, base.constructor === Base, (new (class Other {})() as any).constructor.name);
