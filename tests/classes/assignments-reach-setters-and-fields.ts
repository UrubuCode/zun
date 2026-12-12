// An assignment through `any` reaches declared fields and inherited setters, for functions too.
const R: any = {}; (function () { class A { } R.A = A; })();
Object.defineProperty(R.A.prototype, "onx", { get(): any { return "got"; }, set(v: any): void { console.log("setter", typeof v); }, configurable: true, enumerable: true });
const a: any = new R.A(); a.onx = 1; a.onx = () => 1; a["onx"] = function () {}; const k: any = "onx"; a[k] = () => 2; console.log(typeof a.onx, Object.keys(a).length);
const p: any = { set q(v: any) { console.log("q", typeof v); } }; const c: any = Object.create(p); c.q = () => 1; c.q = 2; console.log(Object.keys(c).length);
class B { set y(v: any) { console.log("y", typeof v); } } const b: any = new B(); b.y = () => 1; class D extends B {} const d: any = new D(); d.y = () => 1; d.own = () => 5; console.log(d.own());
class F { cb: any = null; n = 1; fire() { return typeof this.cb === "function" ? this.cb() : "none"; } }
const f: any = new F(); f.cb = () => "called"; console.log(f.fire(), typeof f.cb, Object.keys(f).join()); const kf: any = "cb"; f[kf] = () => "again"; console.log(f.fire(), Object.keys(f).join());
function mk(v: any) { class G { get x(): any { return "getter" + v; } get z(): any { return "z"; } } class H extends G { x(): any { return "method" + v; } } Object.defineProperty(H.prototype, "z", { value: () => "zz" }); return [G, H]; }
const [G, H] = mk(1) as any; console.log(new G().x, new H().x(), new H().z());
