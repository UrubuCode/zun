// `arguments.length` counts only what the caller passed, however it called.
class K { m(a: any, b?: any, c?: any): any { return arguments.length; } r(a: any, b?: any, ...c: any[]): any { return arguments.length; } }
function fr(this: any, a?: any, b?: any, ...c: any[]): any { return arguments.length; }
function fn(this: any, a?: any, b?: any): any { return arguments.length; }
const t = new K(); const k: any = t; const a: any = fr; const b: any = fn;
const e: any = function (this: any, x?: any, y?: any, ...z: any[]): any { return arguments.length; };
console.log(k.m(1), t.m(1,2,3), k.r(1), t.r(1,2), k.r(1, 2, 3), t.r(1, 2, 3));
console.log(a(1), b(1), e(1), fr.call(1, 1), a.call(1, 1), a.apply(1, [1]), b.call(1, 1), e.call(1, 1));
console.log([1].map(a)[0], [1].map(e)[0], a(), e());
function mk() { const cap = 1; return function (x?: any, y?: any, z?: any) { return arguments.length + (cap - 1); }; }
const cl: any = mk(); console.log(cl(), cl(1), [1].map(cl)[0], cl.call(null, 1));
function mk2() { const cap = 1; return function (this: any, x?: any, y?: any, z?: any, w?: any) { return arguments.length + (cap - 1); }; }
const c2: any = mk2(); console.log(c2(), c2(1), [1].map(c2)[0], c2.call(null, 1));
