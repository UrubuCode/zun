"use strict";
// Dynamic-access hazards. Every `run*` loop is a closure over a module-level
// binding (an `any` field of its environment), made of nothing but named
// reads, named writes and comparisons so that it compiles; the object is
// changed BETWEEN calls, from the top level, and the loop must see the change.
const N = 30000;
function out(name: string, v: any) { console.log(name + " " + String(v)); }

// getter
let getterCalls = 0;
const g: any = { get v() { getterCalls++; return 3; } };
const runGet = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (g.v === 3) a++; } return a; };
out("getter", runGet(N) + " calls=" + getterCalls);

// setter
let setSum = 0;
const s: any = { set v(x: number) { setSum += x; } };
const runSet = (n: number) => { for (let i = 0; i < n; i++) { s.v = i; } return 0; };
runSet(N);
out("setter", setSum);

// proxy
let gets = 0, sets = 0;
const p: any = new Proxy({ a: 1 }, { get(t: any, k: any) { gets++; return 7; }, set(t: any, k: any, v: any) { sets++; return true; } });
const runProxy = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { p.a = i; if (p.a === 7) a++; } return a; };
out("proxy", runProxy(N) + " gets=" + gets + " sets=" + sets);

// prototype chain and setPrototypeOf / prototype write
const base1: any = { inherited: 5 };
const child: any = Object.create(base1);
const runChain = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (child.inherited === 5) a++; if (child.missing === undefined) a++; } return a; };
const runInh9 = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (child.inherited === 9) a++; } return a; };
out("chain", runChain(N));
Object.setPrototypeOf(child, { inherited: 9 });
out("setPrototypeOf", runChain(N) + " " + runInh9(N));
const base2: any = { k: 1 };
const child2: any = Object.create(base2);
const runK = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (child2.k === 2) a++; } return a; };
out("protoWrite-before", runK(N));
base2.k = 2;
out("protoWrite-after", runK(N));
child2.k = 2;
base2.k = 3;
out("ownShadow", runK(N));

// defineProperty: data -> accessor, then non-writable
const dp: any = { a: 1 };
let dpCalls = 0;
const runA100 = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (dp.a === 100) a++; } return a; };
out("define-before", runA100(N));
Object.defineProperty(dp, "a", { get() { dpCalls++; return 100; }, configurable: true });
out("define-after", runA100(N) + " calls=" + dpCalls);
const nw: any = { a: 1 };
const runWrite = (n: number) => { for (let i = 0; i < n; i++) { nw.a = i; } return nw.a; };
out("writable", runWrite(N));
Object.defineProperty(nw, "a", { value: 5, writable: false });
let nwThrown = "";
try { runWrite(N); } catch (e: any) { nwThrown = e instanceof TypeError ? "TypeError" : String(e); }
out("nonWritable", nw.a + " " + nwThrown);

// delete and add
const d: any = { a: 1 };
const runUndef = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (d.a === undefined) a++; } return a; };
out("delete-before", runUndef(N));
delete d.a;
out("delete-after", runUndef(N));
d.a = 1;
out("re-add", runUndef(N));

// frozen and sealed
const fr: any = { a: 1 };
const runFr = (n: number) => { for (let i = 0; i < n; i++) { fr.a = i + 1; } return fr.a; };
out("fr-before", runFr(N));
Object.freeze(fr);
let frErr = "";
try { runFr(N); } catch (e: any) { frErr = e instanceof TypeError ? "TypeError" : String(e); }
out("frozen", fr.a + " " + frErr);
const se: any = { a: 1 };
Object.seal(se);
const runSe = (n: number) => { for (let i = 0; i < n; i++) { se.a = i; } return se.a; };
out("sealed", runSe(N));

// private field through an any parameter
class Priv { #x = 41; static read(o: any) { return o.#x; } }
const priv = new Priv();
const runPriv = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (Priv.read(priv) === 41) a++; } return a; };
out("private", runPriv(N));
let privErr = "";
try { Priv.read({}); } catch (e: any) { privErr = e instanceof TypeError ? "TypeError" : String(e); }
out("privateForeign", privErr);

// __proto__ and accessors installed later
const pr: any = { a: 1 };
const runFromProto = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (pr.fromProto === 3) a++; } return a; };
out("proto-before", runFromProto(N));
pr.__proto__ = { fromProto: 3 };
out("proto-after", runFromProto(N));
const late: any = { a: 1 };
let lateCalls = 0;
const runLate = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (late.a === 2) a++; } return a; };
out("late-before", runLate(N));
Object.defineProperty(late, "a", { get() { lateCalls++; return 2; }, configurable: true });
out("late-after", runLate(N) + " calls=" + lateCalls);

// receiver kinds
const fn: any = function namedFn(a: number, b: number) { return a + b; };
const str: any = "hello";
const nul: any = null;
const runFnLen = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (fn.length === 2) a++; } return a; };
const runStrLen = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (str.length === 5) a++; } return a; };
const runNullRead = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { if (nul.a === 1) a++; } return a; };
out("fnLength", runFnLen(N));
out("strLength", runStrLen(N));
let nullErr = "";
try { runNullRead(N); } catch (e: any) { nullErr = e instanceof TypeError ? "TypeError" : String(e); }
out("nullRead", nullErr);

// own data, the fast case, and the value kinds stored
const own: any = { a: 1, b: 2, c: 3, d: 4 };
const runOwn = (n: number) => { let a = 0; for (let i = 0; i < n; i++) { own.a = i; if (own.b === 2 && own.c === 3 && own.d === 4) a++; } return a + own.a; };
out("own", runOwn(N));
const runOwnBool = (n: number) => { for (let i = 0; i < n; i++) { own.b = true; } return own.b; };
out("ownBool", runOwnBool(N));
const runOwnStr = (n: number) => { for (let i = 0; i < n; i++) { own.b = "x"; } return own.b; };
out("ownStr", runOwnStr(N));
const runOwnObj = (n: number) => { for (let i = 0; i < n; i++) { own.b = own; } return own.b === own; };
out("ownObj", runOwnObj(N));
const runOwnFn = (n: number) => { for (let i = 0; i < n; i++) { own.b = fn; } return own.b === fn; };
out("ownFn", runOwnFn(N));
const runOwnNull = (n: number) => { for (let i = 0; i < n; i++) { own.b = null; } return own.b === null; };
out("ownNull", runOwnNull(N));
