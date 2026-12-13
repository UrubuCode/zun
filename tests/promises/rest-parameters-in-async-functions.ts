// Rest parameters of nested async functions and generators.
const R: any = {};
(function (): void { async function f(a: any, ...args: any[]): Promise<any> { return JSON.stringify(args); } R.f = f; R.g = async (...args: any[]) => JSON.stringify(args); R.h = async function (a: any, b: any = 2, ...r: any[]) { await null; return JSON.stringify([a, b, r]); }; R.i = function* (a: any, ...r: any[]) { yield JSON.stringify(r); }; R.j = async function* (...r: any[]) { yield JSON.stringify(r); }; R.o = { async m(a: any, ...r: any[]) { return JSON.stringify(r); } }; R.p = (a: any, ...r: any[]) => JSON.stringify(r); })();
async function top(a: any, ...r: any[]) { return JSON.stringify(r); } R.top = top; class C { async m(a: any, ...r: any[]) { return JSON.stringify(r); } static async s(...r: any[]) { return JSON.stringify(r); } } R.c = new C(); R.C = C;
(async () => {
  console.log("f", await R.f(null, 1, 2), await R.f(), await R.f(null, [1]), await R.f.call(null, 0, 1, 2), await R.f.apply(null, [0, 1, 2]), await R.f(...[0, 1, 2]));
  console.log("g", await R.g(1, 2), await R.g()); console.log("h", await R.h(1), await R.h(1, 3, 4, 5)); console.log("i", [...R.i(0, 1, 2)].join());
  for await (const v of R.j(1, 2)) console.log("j", v); console.log("o", await R.o.m(0, 1, 2), R.p(0, 1, 2)); console.log("top", await R.top(0, 1, 2), await top(0, 1, 2), await R.c.m(0, 1, 2), await new C().m(0, 1, 2), await C.s(1, 2), await R.C.s(1, 2));
})();
(function () { const inner = (...q: any[]) => q.length; R.n = async (x: any, ...r: any[]) => { const l = inner(1, 2, 3); await null; return [l, inner(...r), r.length, (await (async (...z: any[]) => z.length)(1, 2))].join(); }; R.q = async (d: any = inner(1, 2), ...r: any[]) => d + ":" + r.length; R.s = async function (...r: any[]) { return arguments.length + ":" + r.length; }; })();
(async () => { console.log("n", await R.n(0, 1, 2), await R.q(), await R.q(undefined, 5, 6), await R.s(1, 2, 3), await R.s()); })();
