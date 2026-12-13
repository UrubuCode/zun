// `arguments` in methods and constructors counts what the call wrote.
class T { n: any; f = side(1, 2); constructor(a?: any, o: any = 3) { this.n = arguments.length + ":" + [...arguments].join("|"); } m(a: any = 1) { return arguments.length; } p(a: number, b = 2) { return arguments.length + ":" + arguments[0]; } r(a: any, ...x: any[]) { return arguments.length; } z() { return arguments.length; } static s(a: any = 1, b?: any) { return arguments.length; } q(a: any = this.z()) { return arguments.length; } }
function side(a?: any, b?: any, c?: any) { return arguments.length; }
const x = new T(1), l = [7, 8, 9]; console.log(x.n, x.f, new T().n, new T(1, 2, 3).n, new (T as any)(...l).n);
console.log(x.m(), x.m(1), (x as any).m(1, 2), x.p(5), x.p(5, 6), x.r(1), x.r(1, 2, 3), x.z(), (x as any).z(1, 2), x.q(), x.q(side()), (x as any).m(...l), (x as any).r(1, ...l));
console.log(T.s(), T.s(1), T.s(1, 2), (T as any).s(1, 2, 3));
class U extends T { constructor(a?: any, b?: any) { super(a); this.n += "/" + arguments.length; } m(a: any = 1, b: any = 2) { return super.m(a) * 10 + arguments.length; } } console.log(new U().n, new U(1, 2).n, new U().m(), new U().m(1, 2)); const y: T = new U(); console.log(y.m(4));
