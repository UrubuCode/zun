// A function that reads `this` must receive its arguments in order however it
// is called, and a function that does not must never see the receiver.
"use strict";
function decl(a?: any, b?: any) { return [a, b, this === undefined].join("|"); }
const v: any = decl;
const xs: any[] = [1, 2];
console.log(decl(1, 2), v(1, 2), v(...xs), decl(...(xs as [any, any])));
console.log(v.call(undefined, 1, 2), v.apply(undefined, xs), v.bind(undefined)(1, 2));
function meth(a?: any, b?: any) { return this.tag + "|" + a + "|" + b; }
const m: any = { tag: "M" };
m.f = meth;
console.log(m.f(1, 2));
["A", "B"].forEach(function (x: any, i: any) { console.log(x, i, typeof this); });
console.log(["A", "B"].map(v).join());
const f: any = (e: any, r: any) => e + "," + r;
console.log(Reflect.apply(f, undefined, ["E"]), Reflect.apply(f, { q: 1 }, ["E"]), f.bind({ q: 1 })("E"));
console.log(JSON.stringify({ a: 1, b: 2 }, function (k: any, x: any) { return k === "a" ? this.b : x; }));
const h: any = function () { return function () { return 7; }; };
console.log(typeof h.call({}), typeof h.apply({}, []), h.call({})());
const rest: any = function (...a: any[]) { const t: any = this; console.log("rest", a.length, a[0], t === undefined); };
Promise.resolve(1).then(rest);
