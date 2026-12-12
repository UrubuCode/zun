// Messages that name the class involved.
"use strict";
class A { constructor(o?: any) {} }
const byValue: any = A;
for (const run of [() => (A as any)(), () => byValue(), () => (A as any)(1, 2)] as any[]) {
  try { run(); } catch (e: any) { console.log(e.name, e.message); }
}
class Q {}
const targets: any[] = [new Q(), {}, [], new Map(), new (class Named {})()];
for (const target of targets) {
  Object.defineProperty(target, "x", { value: 1, configurable: false });
  try { delete target.x; } catch (e: any) { console.log(e.message); }
}
const env: any = {};
function define(target: any, name: string, store: any) {
  Object.defineProperty(target, name, { enumerable: true, configurable: true, get() { return store[name]; }, set(v: any) { store[name] = String(v); } });
}
define(env, "A", { A: "vA" }); define(env, "L", { L: [1, { z: 2 }] }); define(env, "U", {});
console.log(JSON.stringify(env), JSON.stringify({ env }));
