// instanceof and inherited members over proxies and cut prototype chains.
class S1 { q: number = 1; } class S2 extends S1 {}
const px: any = new Proxy({}, { getPrototypeOf(_: any): any { return S2.prototype; } });
console.log(Object.getPrototypeOf(px) === S2.prototype, px instanceof S1, px instanceof S2, px instanceof Map);
const inst: any = new Proxy(new S2(), {}); console.log(inst instanceof S1, inst instanceof S2, inst instanceof Error);
const f: any = function () {}; const pf: any = new Proxy({}, { getPrototypeOf: () => f.prototype }); console.log(pf instanceof f);
const bare: any = Object.create(null); const ks: any = ["constructor", "toString", "valueOf", "hasOwnProperty", "nope"];
console.log(bare.constructor, bare.toString, ks.map((k: any) => typeof bare[k]).join(), bare instanceof Object, ({} as any) instanceof Object, ([] as any) instanceof Object, (f instanceof Object));
const child: any = Object.create(bare); console.log(child.constructor, child instanceof Object, typeof ({} as any)[ks[0]], Object.create({}).constructor === Object);
const pa: any = new Proxy([], {}); console.log(pa instanceof Array, pa instanceof Object, new Proxy(new Map(), {}) instanceof Map);
