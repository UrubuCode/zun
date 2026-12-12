// Fields a derived constructor creates by assignment; inherited members are written, not redeclared.
class B { a = 1; w: any; _v = 0; constructor(fn?: any) { this.w = fn; } m() { return "B.m"; } set v(x: any) { this._v = x * 2; } get v() { return this._v; } }
class D extends B { constructor() { super(7); this.d = 2; this.a = 5; this.v = 4; this['q'] = "q"; if (this.a === 5) this.late = [1]; } sum() { return this.d + this.a; } }
const d: any = new D(); console.log(d.a, d.w, d.d, d.v, d.q, d.late, d.sum(), d.m());
class E2 extends D { constructor() { super(); this.d = 9; this.e = () => this.d; this.own = () => "own"; } }
const e: any = new E2(); console.log(e.d, e.e(), e.own(), e.sum(), e instanceof B, Object.keys(e).includes("e"));
class MyErr extends Error { constructor(m: string) { super(m); this.name = "MyErr"; this.code = "E_X"; this.message = m + "!"; } }
const x: any = new MyErr("bad"); console.log(x.name, x.code, x.message, String(x), x instanceof Error);
class Arr extends Array { constructor() { super(); this.tag = "t"; } } const ar: any = new Arr(); ar.push(1); console.log(ar.tag, ar.length);
class Mp extends Map { constructor() { super(); this.tag = "m"; } } const mp: any = new Mp(); mp.set(1, 2); console.log(mp.tag, mp.size);
const Mix = (Base: any) => class extends Base { constructor() { super(); this.mixed = true; } }; const mx: any = new (Mix(B))(); console.log(mx.mixed, mx.a);
class Ev extends EventTarget { constructor() { super(); this.n = 0; this.addEventListener("x", () => { this.n++; }); } } const ev: any = new Ev(); ev.dispatchEvent(new Event("x")); console.log(ev.n);
function Old(this: any) { this.o = 1; } class FromFn extends (Old as any) { constructor() { super(); this.f = 2; } } const ff: any = new FromFn(); console.log(ff.o, ff.f);
