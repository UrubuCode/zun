// Overrides that take more, fewer or gathered parameters, called through the base class.
class A { a(x: any) { return "A" + x; } b(x: any, y: any) { return "A" + x + y; } c() { return "A"; } d(x: any = 1) { return "A" + x; } e(...r: any[]) { return "A" + r.length; } f(x: any) { return "A" + x; } n(x: number) { return x; } }
class B extends A { a(x: any, y?: any) { return "B" + x + y; } b(x: any) { return "B" + x; } c(x: any = 5) { return "B" + x; } d(x: any = 1, y: any = 2) { return "B" + x + y; } e(x: any) { return "B" + x; } f(...r: any[]) { return "B" + r.length; } n(x: any) { return typeof x as any; } }
const y: A = new B();
console.log('a(1)', y.a(1));
console.log('b(1, 2)', y.b(1, 2));
console.log('c()', y.c());
console.log('d()', y.d());
console.log('d(7)', y.d(7));
console.log('e(1, 2)', y.e(1, 2));
console.log('e()', y.e());
console.log('f(1)', y.f(1));
console.log('n(3)', y.n(3));
class M { m(a: any = 1, ...r: any[]) { return "A" + r.length; } k(a: any) { return arguments.length; } }
class N extends M { m(a: any = 1, b: any = 2, ...r: any[]) { return "B" + b + ":" + r.length; } k(a: any, b?: any) { return arguments.length * 10; } }
const z: M = new N(); console.log(z.m(4, 5, 6)); console.log(z.k(1));
