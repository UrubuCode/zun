// Function.length stops at the first parameter with a default value.
const R: any[] = [];
function top(a: any, b = 1, c?: any) {} class K { m(a: any, b = 2) {} n(a: any, ...r: any[]) {} constructor(x: any, y = 1) {} static s(a = 1) {} }
(function () { function g(a: any, b: any = 1, c?: any) {} R.push((a: any = 1) => a, (a: any, b = "x") => a, (a: number, b: number = 2, c = 3) => a, g, function (this: any, a: any, { b } = {} as any) { this; }, async (a: any, b = 1) => a, function* (a: any, b = 1) {}, (a: any, b: any) => a, (...r: any[]) => r, (a: any, ...r: any[]) => r, (a: any, b = () => a) => b); })();
console.log(R.map((f) => f.length).join()); const T: any = top, KK: any = K; console.log(T.length, KK.length, new KK(1).m.length, new KK(1).n.length, KK.s.length, top.length);
const o: any = { m(a: any, b = 1) {}, set x(v: any) {} }; console.log(o.m.length, T.bind(null, 1).length);
class Q { constructor(a: any, b: any = 1, ...r: any[]) {} } const QQ: any = Q; console.log(QQ.length, ((a: any = 1, b: any) => a).length, (function (a: any, b = 1) { return arguments.length; }).length);
const opt: any = (a: any, b?: number, c = 1) => a; class OP { constructor(a: number, b?: string) {} m(a?: any) {} } const OPP: any = OP; console.log(opt.length, OPP.length, new OPP(1).m.length);
