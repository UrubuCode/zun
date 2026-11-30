//! A named read or write of an own data property of a plain object takes an
//! inline fast path in the interpreter. Every case here is one the fast path
//! must decline or answer exactly as the general path does; the expected lines
//! are what Bun prints for the same program.

mod common;
use common::run_oxc;

const PROGRAM: &str = r####"
function step(o: any, n: number): number {
  let acc = 0;
  for (let i = 0; i < n; i++) { o.s = o.s + 1; acc = acc + o.s; }
  return acc;
}
function attempt(label: string, f: () => any): void {
  try { console.log(label, f()); } catch (e: any) { console.log(label, "threw", e.constructor.name); }
}

// 1. a plain own data property, read and written repeatedly
const a: any = { s: 1 };
console.log("plain", step(a, 5), a.s);

// 2. an own accessor: getter and setter run, with the object as receiver
const acc: any = { tag: "acc" };
const log: string[] = [];
Object.defineProperty(acc, "g", {
  get() { log.push("get:" + this.tag); return 7; },
  set(v: any) { log.push("set:" + v); },
  configurable: true,
});
acc.g = 3; acc.g = 4;
console.log("accessor", acc.g + acc.g, log.join(","));

// 3. an own data property shadows an inherited accessor, for reads and writes
const proto: any = {};
Object.defineProperty(proto, "p", { get() { return "proto-get"; }, set(_v: any) { log.push("proto-set"); }, configurable: true });
const child: any = Object.create(proto);
console.log("inherited read", child.p);
child.p = 1;
console.log("inherited setter ran", log.join(","));
Object.defineProperty(child, "p", { value: "own", writable: true, configurable: true, enumerable: true });
console.log("shadowed read", child.p);
child.p = "own2";
console.log("shadowed write", child.p, log.length);

// 4. delete: the property is gone, the inherited one shows through again
const d: any = Object.create({ k: "inherited" });
d.k = "own";
console.log("before delete", d.k);
delete d.k;
console.log("after delete", d.k);
d.k = "again";
console.log("re-add", d.k, Object.keys(d).join(","));

// 5. prototype mutated after a read: the read follows it
const pr: any = { v: 1 };
const o2: any = Object.create(pr);
console.log("proto read", o2.v);
pr.v = 2;
console.log("proto mutated", o2.v);
Object.setPrototypeOf(o2, { v: 3 });
console.log("proto replaced", o2.v);
o2.v = 4;
console.log("own wins", o2.v);

// 6. frozen, sealed, non-extensible, non-writable
const fz: any = Object.freeze({ s: 1 });
attempt("frozen write", () => { fz.s = 2; return fz.s; });
const sl: any = Object.seal({ s: 1 });
attempt("sealed overwrite", () => { sl.s = 2; return sl.s; });
attempt("sealed add", () => { sl.t = 2; return sl.t; });
const ne: any = Object.preventExtensions({ s: 1 });
attempt("non-extensible overwrite", () => { ne.s = 5; return ne.s; });
attempt("non-extensible add", () => { ne.t = 5; return ne.t; });
const nw: any = {};
Object.defineProperty(nw, "s", { value: 1, writable: false, enumerable: true, configurable: true });
attempt("non-writable write", () => { nw.s = 2; return nw.s; });
const fl: any = { s: 1 };
fl.s = 2;
Object.freeze(fl);
attempt("frozen after warm", () => { fl.s = 3; return fl.s; });

// 7. proxies: traps fire for every access
const traps: string[] = [];
const px: any = new Proxy({ s: 1 }, {
  get(t: any, k: any) { traps.push("get:" + String(k)); return t[k]; },
  set(t: any, k: any, v: any) { traps.push("set:" + String(k)); t[k] = v; return true; },
});
px.s = px.s + 1;
console.log("proxy", px.s, traps.join(","));

// 8. numeric-string keys are one property
const nk: any = { "1": "one" };
console.log("numeric keys", nk[1], nk["1"]);
nk[1] = "uno";
console.log("numeric keys 2", nk["1"], Object.keys(nk).join(","));

// 9. symbol keys
const sym = Symbol("k");
const sk: any = { s: 1 };
sk[sym] = "sym";
console.log("symbol", sk[sym], sk.s);

// 10. valueOf / toString on stored objects
const vo: any = { n: { valueOf() { return 41; } }, t: { toString() { return "str"; } } };
console.log("valueOf", vo.n + 1, "" + vo.t, +vo.n);

// 11. receivers the fast path must not answer for
const re: any = /a+/g;
re.lastIndex = 2;
console.log("regex", re.lastIndex, re.source, re.global);
const ar: any = [1, 2, 3];
ar.tag = "t";
ar.tag = "u";
console.log("array", ar.length, ar.tag);
const mp: any = new Map([[1, 2]]);
mp.extra = 1;
mp.extra = 2;
console.log("map", mp.size, mp.extra);
const ta: any = new Uint8Array(4);
ta.extra = "p";
console.log("typed", ta.length, ta.byteLength, ta.extra);
const fnv: any = function named() { return 1; };
fnv.own = 1;
fnv.own = 2;
console.log("function", fnv.name, fnv.length, fnv.own);
const bi: any = 10n;
console.log("bigint", typeof bi, bi.constructor === BigInt);
class K { x = 1; get y() { return this.x + 1; } }
const kk: any = new K();
kk.z = 5;
kk.z = 6;
kk.x = 10;
console.log("class instance", kk.x, kk.y, kk.z);

// 12. coercions of a property read as a number (unary plus and arithmetic)
const co: any = { s: "5", b: true, n: null, u: undefined, f: 1.5, i: 3, o: { valueOf() { return 9; } }, arr: [4] };
console.log("coerce", +co.s, +co.b, +co.n, +co.u, +co.f, +co.i, +co.o, +co.arr);
console.log("sum", co.s - 1, co.b * 2, co.f + co.i, co.i / 2);
attempt("bigint coerce", () => +({ v: 1n } as any).v);
attempt("symbol coerce", () => +({ v: Symbol("s") } as any).v);
"####;

#[test]
fn own_data_property_access_matches_the_general_path() {
    let expected: Vec<&str> = r####"
plain 20 6
accessor 14 set:3,set:4,get:acc,get:acc
inherited read proto-get
inherited setter ran set:3,set:4,get:acc,get:acc,proto-set
shadowed read own
shadowed write own2 5
before delete own
after delete inherited
re-add again k
proto read 1
proto mutated 2
proto replaced 3
own wins 4
frozen write threw TypeError
sealed overwrite 2
sealed add threw TypeError
non-extensible overwrite 5
non-extensible add threw TypeError
non-writable write threw TypeError
frozen after warm threw TypeError
proxy 2 get:s,set:s,get:s
numeric keys one one
numeric keys 2 uno 1
symbol sym 1
valueOf 42 str 41
regex 2 a+ true
array 3 u
map 1 2
typed 4 4 p
function named 0 2
bigint bigint true
class instance 10 11 6
coerce 5 1 0 NaN 1.5 3 9 4
sum 4 2 4.5 1.5
bigint coerce threw TypeError
symbol coerce threw TypeError
"####
    .trim()
    .lines()
    .collect();
    assert_eq!(run_oxc(PROGRAM), expected);
}
