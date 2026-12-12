// Fields of every kind keep the value stored in them, through collections too.
class H {
  p: Promise<number> = Promise.resolve(1); re: RegExp = /a(b)/g; s: symbol = Symbol("q"); b: bigint = 10n;
  fr: FinalizationRegistry<any> = new FinalizationRegistry((h: any) => {}); d: Date = new Date(5); late: Promise<any>; err: Error = new TypeError("t"); ab: ArrayBuffer = new ArrayBuffer(4);
  constructor() { this.late = new Promise((r: any) => setTimeout(() => r("late"), 1)); }
  sum(): any { return this.b * 2n; }
}
const h = new H();
console.log(typeof h.p, typeof h.re, typeof h.s, typeof h.b, typeof h.fr, h.re.test("xab"), h.re.lastIndex, h.s.toString(), h.sum(), h.b === 10n, h.d.getTime(), h.err.message, h.ab.byteLength);
h.p.then((v) => console.log("then", v)); h.late.then((v) => console.log(v)); (async () => console.log("await", await h.p))();
h.b = 3n; h.s = Symbol.iterator; h.re = /z/; console.log(h.b, h.s === Symbol.iterator, h.re.source, "xaz".replace(h.re, "!"), h.p === h.p);
class Dd extends H { own: bigint = 7n; } const dd: any = new Dd(); console.log(dd.own, dd.b, dd.p instanceof Promise);
for (let i = 0; i < 3000; i++) { const t: any = new H(); if (t.b !== 10n || !t.re.global) { console.log("lost", i); break; } } console.log("gc ok");
