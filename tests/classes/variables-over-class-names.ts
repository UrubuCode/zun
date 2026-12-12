// A variable hides the class or built-in of its name, in `new` and in static access.
class Foo { a: any; static tag = "outer static"; static make() { return "outer make"; } constructor(a: any, b: any) { this.a = "outer"; } }
const reg: any = { Foo: function (this: any): any { return { a: "inner" }; }, Bar: class { a = "bar"; } };
reg.Foo.tag = "inner static"; reg.Foo.make = () => "inner make";
(function (): void { const Foo: any = reg.Foo; const f: any = new Foo(1); console.log(f.a, Foo.tag, Foo.make(), ({} as any) instanceof Foo, typeof Foo); })();
(function (): void { const { Foo } = reg; console.log(new Foo().a); const g = () => new Foo(1, 2, 3).a; console.log(g()); })();
function param(Foo: any): any { return new Foo(1).a; } console.log(param(reg.Bar), new Foo(1, 2).a);
{ const Foo: any = reg.Bar; console.log(new Foo().a); }
const Event: any = class { z: any = 1; constructor(a?: any) {} };
const ev = new Event("foo"); console.log(ev.timeStamp, ev.z, ev instanceof Event);
function inner() { const e = new Event("x"); return [e.z, e.type, e instanceof Event].join(); } console.log(inner());
const { URL } = { URL: class { q = 2; } } as any; const u = new URL("not a url"); console.log(u.q, u.href);
const Own: any = class { a = 1; }; console.log(new Own(1, 2).missing, new Own().a);
(function (): void { const { Foo } = reg; console.log(new Foo().a); })();
(function (): void { const { Foo } = reg; const g = () => new Foo().a; console.log(g()); })();
(function (): void { const Foo: any = reg.Foo; const g = () => new Foo().a; console.log(g()); })();
