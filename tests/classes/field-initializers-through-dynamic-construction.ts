// Field initializers run however the class is constructed: by name, through a value, by Reflect.
class My extends Error { list = [1]; code = "C"; } const m: any = new My("msg", { cause: 7 }); console.log(m.message, m.list, m.code, m.cause, m instanceof My);
class T2 extends TypeError { #p = [2]; get p() { return this.#p[0]; } } const t = new T2("tt"); console.log(t.message, t.p, t.name);
class Ar extends Array { extra = {}; } const a: any = new Ar(); a.push(3); console.log(a.length, typeof a.extra);
class Mp extends Map { extra = null; } const mp: any = new Mp([[1, 2]]); console.log(mp.size, mp.extra);
class Ev extends Event { data = [5]; } const e: any = new Ev("go"); console.log(e.type, e.data);
class ET extends EventTarget { seen = []; } const et: any = new ET(); console.log(et.seen.length);
class Pr extends Promise<any> { tag = null; } const p: any = new Pr((r: any) => r(1)); p.then((v: any) => console.log(v, p.tag));
class B { x: any; constructor(...xs: any[]) { this.x = xs.length; } } class D extends B { l = []; } console.log(new D(1, 2, 3).x);
class Opt { v: any; constructor(v: any = 9) { this.v = v; } } class O2 extends Opt { l = []; } console.log(new O2().v, new O2(1).v);
const glob = 5;
class K { n = null; l = []; o = {}; neg = -1; m = new Map(); u = undefined; g = glob; s = "s"; #p = [1, 2]; size() { return this.#p.length; } }
const holder: any = { K };
for (const k of [new K(), new holder.K(1, 2, 3), Reflect.construct(K, [9])] as any[]) console.log(k.n, k.l.length, typeof k.o, k.neg, k.m.size, k.u, k.g, k.s, k.size(), Object.keys(k).join());
