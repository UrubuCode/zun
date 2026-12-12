// Accessors and function-valued members, called and written through typed and dynamic receivers.
const object: any = { get f() { return () => 4; } };
console.log(object.f(), Object.create(object).f());
class K {
  v = 3;
  f: any = function (this: any, x: any) { return this.v + x; };
  a: any = () => this.v;
  get g() { return (x: any) => x + this.v; }
  get h() { return function (this: any) { return this.v; }; }
  get n() { return 5; }
  run() { return this.f(1) + this.a(); }
}
const k = new K();
const d: any = k;
console.log(k.g(1), k.h(), k.f(1), k.a(), k.run(), d.g(1), d.h(), d.f(1));
for (const write of [() => { d.n = 2; }, () => { d["n"] = 3; }, () => { (k as any).n = 4; }, () => { d.n(); }]) {
  try { write(); console.log("no error"); } catch (e: any) { console.log(e.name); }
}
class J extends K { set n(v: any) { console.log("set", v); } }
(new J() as any).n = 3;
const linked: any = Object.create(Object.defineProperty({}, "y", { get() { return 1; } }));
try { linked.y = 2; console.log("no error"); } catch (e: any) { console.log(e.name); }
console.log(Object.hasOwnProperty("nope"), K.hasOwnProperty("nope"), Function.prototype.isPrototypeOf(K), Object.prototype.isPrototypeOf(() => 1), Array.prototype.isPrototypeOf([]), Array.prototype.isPrototypeOf(5 as any));
const text = (o: any) => { try { return String(o); } catch (e: any) { return e.name; } };
console.log(text({ toString: 5, valueOf: () => "x" }), text({ toString: undefined, valueOf: () => 3 }), text({ toString: null }), text({}));
