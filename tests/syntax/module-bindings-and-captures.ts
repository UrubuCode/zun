// Module bindings written from functions, closures and same-named locals.
let count = 1; let label = "top"; const table: any = { k: 1 };
function shadow() { let count = 10; const bump = () => { count++; }; bump(); for (let label = 0; label < 2; label++) { const f = () => { label = label + 0; }; f(); } return count; }
function shadowTable() { return (() => { let table = 5; const g = () => { table = 6; }; g(); return table; })(); }
console.log(shadow(), count, label, shadowTable(), JSON.stringify(table));
function readAll() { return count + label; }
const inc = () => { count++; label = "c"; }; inc(); console.log(readAll(), count, label);
function set() { count = 100; } set(); inc(); console.log(readAll(), count); (() => { (() => { count = 5; })(); })(); console.log(readAll(), count);
let arr: any[] = []; let map: Map<string, number> = new Map(); let obj = { a: 1 }; class K { v = 1; } let inst: K = new K(); let str = "s"; let nn = 0;
const add = (k: any) => { arr.push(k); map.set(k, 1); obj.a++; inst.v++; str += k; nn++; };
function reset() { arr = []; map = new Map(); obj = { a: 100 }; inst = new K(); inst.v = 50; str = "r"; nn = 7; }
function show(l: string) { console.log(l, arr.join(), map.size, obj.a, inst.v, str, nn); }
add("x"); show("1"); reset(); show("2"); add("y"); show("3"); console.log("top", arr.join(), map.size, obj.a, inst.v, str, nn);
arr = ["t"]; inst = new K(); show("4"); arr.push("u"); show("5"); for (const q of arr) console.log(q, arr.length);
const wf = function (cb: any): any { cb = "seen " + String(cb); const later = (): any => cb; return later(); };
const wg = (cb: any): any => { cb = "seen " + String(cb); const later = (): any => cb; return later(); };
const wh = (a: any): any => { const later = (): any => a; a = 5; return later(); };
console.log(wf(1), wg(2), wh(3));
const fa: any = [1,[2,[3]]]; console.log(JSON.stringify([fa.flat(), fa.flat(0), fa.flat(2), fa.flat(undefined), [1,[2]].flat(undefined)]));
