// A setter on Object.prototype takes the writes of instances and linked objects; literals define.
const seen: string[] = [];
Object.defineProperty(Object.prototype, "watched", { configurable: true, get() { return "got"; }, set(v: any) { seen.push(String(v)); } });
class C { a = 1; }
class D extends C {}
class E extends Error { constructor(m: string) { super(m); const self: any = this; self.watched = "e"; } }
const inst: any = new D(); inst.watched = 2;
const linked: any = Object.create({ z: 1 }); linked.watched = 3;
const bare: any = Object.create(null); bare.watched = 4;
const own: any = { watched: 5 }; own.watched = 6;
new E("m");
console.log(seen.join(), inst.watched, bare.watched, own.watched, Object.keys(inst).join());
delete (Object.prototype as any).watched;
inst.watched = 8;
console.log(inst.watched, seen.length);
