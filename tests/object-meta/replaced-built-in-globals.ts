// Built-in globals replaced by assignment, and put back.
const g: any = globalThis; console.log(typeof performance, g.performance === performance, typeof performance.now());
const saved = performance; (performance as any) = undefined; console.log(typeof performance, typeof g.performance); (performance as any) = saved; console.log(typeof performance.now(), g.performance === performance);
function fake() { (performance as any) = { now: () => 42 }; } fake(); console.log(performance.now(), (() => performance.now())()); g.performance = saved; console.log(typeof performance.now());
const M = Map; (Map as any) = class { size = 7; }; console.log(new (Map as any)().size, new (g.Map)().size, new M([[1, 2]]).size); (Map as any) = M; console.log(new Map([[1, 2]]).get(1), new Map() instanceof Map);
const J = JSON; (JSON as any) = { stringify: () => "fake" }; console.log(JSON.stringify({ a: 1 })); (JSON as any) = J; console.log(JSON.stringify({ a: 1 }));
