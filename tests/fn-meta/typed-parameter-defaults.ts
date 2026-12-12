// A typed parameter takes its default for an omitted or `undefined` argument,
// whether the call is typed, dynamic, spread or made by a native.
function n(a: number = 5): number { return a; }
function s(a: string = "x", b: string = a + "y"): string { return a + b; }
function b(a: boolean = true): boolean { return a; }
function arr(a: number[] = [1, 2]): number { return a.length; }
class P { v = 1; } function ob(p: P = new P()): number { return p.v; }
function mix(a: number, b: number = 2, ...r: any[]): string { return a + ":" + b + ":" + r.length; }
class K { m(a: number = 5, s: string = "q"): string { return a + s; } z: number; constructor(z: number = 9) { this.z = z; } static st(a: number = 4): number { return a; } }
const arrow = (a: number = 7, t: string = "t"): string => a + t;
const A: any[] = [n, s, b, arr, ob, arrow];
for (const f of A) console.log(f(), f(undefined));
console.log(n(undefined), s(undefined, "k"), b(undefined), arr(undefined), ob(undefined), arrow(undefined, "z"));
const k: any = new K(); console.log(k.m(), k.m(undefined, undefined), k.m(1), k.m(undefined, "r"), k.z, new K(undefined).z);
const st: any = K.st; console.log(st(), st(undefined), K.st(undefined));
const mx: any = mix; console.log(mx(1), mx(1, undefined, 3), mix(1, undefined), n.call(null), n.apply(null, []), n.bind(null)());
console.log([undefined, 3].map(n as any).join());
let t = 0; for (let i = 0; i < 20000; i++) { t += n() + n(i) + n(undefined); } console.log(t);
