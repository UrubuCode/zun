"use strict";
// A loop that calls a function which throws, run often enough that the loop is
// compiled on its own while its function is still interpreted (loop replacement) and
// again once the whole function is compiled. The throw must leave the loop exactly
// as it does in the interpreter: the work done before the throwing iteration stays
// done, the work after it never happens, and the catch (outside the function, or
// around a call to it) sees the same exception. Self-checking: a wrong value throws.

class Box {
  v: number;
  seen: number;
  acc: number;
  constructor(v: number) { this.v = v; this.seen = 0; this.acc = 0; }
  get(): number { return this.v; }
  // Throws an object when `seen` reaches `limit`, otherwise answers `v`.
  step(limit: number): number {
    this.seen += 1;
    if (this.seen === limit) { throw new Error("step " + this.seen); }
    return this.v;
  }
  stepStr(limit: number): number {
    this.seen += 1;
    if (this.seen === limit) { throw "boom " + this.seen; }
    return this.v;
  }
}

function plain(b: Box, i: number, limit: number): number {
  if (i === limit) { throw new Error("plain " + i); }
  return b.v;
}

// The call never throws: the loop answers its sum.
function noThrow(b: Box, n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) { a = a + b.get(); }
  return a;
}
// The throw leaves the loop; `b.seen` is what survived of the work.
function methodThrow(b: Box, n: number, limit: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) { a = a + b.step(limit); }
  return a;
}
function strThrow(b: Box, n: number, limit: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) { a = a + b.stepStr(limit); }
  return a;
}
// The accumulator is published through the object each iteration, so what is left
// after the throw shows exactly which iterations ran.
function publish(b: Box, n: number, limit: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) { a = a + plain(b, i, limit); b.acc = a; }
  return a;
}
function nested(b: Box, n: number, limit: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) {
    for (let j = 0; j < 4; j++) { a = a + b.step(limit); }
  }
  return a;
}
function cont(b: Box, n: number, limit: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) {
    if (i % 3 === 0) { continue; }
    if (i > 100) { break; }
    a = a + plain(b, i, limit);
  }
  return a;
}
// The loop is inside a try of its own function: the whole region is protected.
function guarded(b: Box, n: number, limit: number): number {
  let a = 0;
  try {
    for (let i = 0; i < n; i++) { a = a + b.step(limit); }
  } catch (e) {
    return -a;
  } finally {
    b.v += 1000;
  }
  return a;
}
// The try is inside the loop, around the call.
function inside(b: Box, n: number, limit: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) {
    try { a = a + b.step(limit); } catch (e) { a = a + 100; }
  }
  return a;
}

function describe(e: any): string {
  return typeof e === "string" ? "str:" + e : "obj:" + e.message;
}

let log = "";
function note(s: string): void { log += s + ";"; }

function check(name: string, got: string, want: string): void {
  console.log(name + "=" + got);
  if (got !== want) { throw new Error(name + " expected " + want + " got " + got); }
}

// Run each shape several times: the first calls are interpreted (the loop is
// replaced), the later ones run the compiled function.
function drive(name: string, f: (b: Box) => number): string {
  let out = "";
  for (let k = 0; k < 6; k++) {
    const b = new Box(1);
    try { out += f(b) + "/" + b.seen + "/" + b.v + "/" + b.acc + " "; } catch (e) { out += "T(" + describe(e) + ")/" + b.seen + "/" + b.v + "/" + b.acc + " "; }
  }
  return out;
}

check("noThrow", drive("noThrow", (b) => noThrow(b, 60)), "60/0/1/0 ".repeat(6));
const t = "T(obj:step 40)/40/1/0 ";
check("method", drive("method", (b) => methodThrow(b, 60, 40)), t + t + t + t + t + t);
check("methodLate", drive("methodLate", (b) => methodThrow(b, 60, 99)), "60/60/1/0 ".repeat(6));
const s = "T(str:boom 40)/40/1/0 ";
check("string", drive("string", (b) => strThrow(b, 60, 40)), s + s + s + s + s + s);
const p = "T(obj:plain 30)/0/1/30 ";
check("publish", drive("publish", (b) => publish(b, 60, 30)), p + p + p + p + p + p);
const nn = "T(obj:step 33)/33/1/0 ";
check("nested", drive("nested", (b) => nested(b, 20, 33)), nn + nn + nn + nn + nn + nn);
const c = "T(obj:plain 31)/0/1/0 ";
check("continue", drive("continue", (b) => cont(b, 200, 31)), c + c + c + c + c + c);
const g = "-39/40/1001/0 ";
check("guarded", drive("guarded", (b) => guarded(b, 60, 40)), g + g + g + g + g + g);
check("inside", drive("inside", (b) => inside(b, 60, 40)), "159/60/1/0 ".repeat(6));

// A throw that nothing catches inside the function leaves it for the caller's try,
// and for a caller outside every try it ends the program (checked by the caller of
// this fixture, so only the caught shape is asserted here).
function outer(b: Box): string {
  try { return "" + methodThrow(b, 60, 25); } catch (e) { return "caught " + describe(e); }
}
let o = "";
for (let k = 0; k < 6; k++) { o += outer(new Box(2)) + " "; }
check("outer", o, "caught obj:step 25 caught obj:step 25 caught obj:step 25 caught obj:step 25 caught obj:step 25 caught obj:step 25 ");

note("done");
check("log", log, "done;");

// ---------------------------------------------------------------------------------
// The same shapes in functions that cannot be compiled whole (they cast to a class after
// the loop), so the loop is the only part that can run natively. The callees
// are compiled (`Counter`) or interpreted (`plainThrow`, which builds its message).
class MyErr {
  code: number;
  constructor(code: number) { this.code = code; }
}
class Counter {
  n: number;
  limit: number;
  acc: number;
  constructor(limit: number) { this.n = 0; this.limit = limit; this.acc = 0; }
  one(): number { return 1; }
  // A compiled callee whose throw comes from a call to an interpreted function.
  relay(): number { return thrower(this); }
  relayStr(): number { return throwerStr(this); }
}
function thrower(c: Counter): number {
  c.n += 1;
  if (c.n === c.limit) { throw new MyErr(c.n); }
  return 1;
}
function throwerStr(c: Counter): number {
  c.n += 1;
  if (c.n === c.limit) { throw "boom"; }
  return 1;
}
function plainThrow(c: Counter, i: number, limit: number): number {
  c.n += 1;
  if (i === limit) { throw new Error("plainThrow " + i); }
  return 1;
}

function rOk(c: Counter, n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) { a = a + c.one(); }
  const q: any = c;
  return a + (q as Counter).n * 0;
}
function rObj(c: Counter, n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) { a = a + c.relay(); c.acc = a; }
  const q: any = c;
  return a + (q as Counter).n * 0;
}
function rStr(c: Counter, n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) { a = a + c.relayStr(); c.acc = a; }
  const q: any = c;
  return a + (q as Counter).n * 0;
}
function rBridged(c: Counter, n: number, limit: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) { a = a + plainThrow(c, i, limit); c.acc = a; }
  const q: any = c;
  return a + (q as Counter).n * 0;
}
function rNested(c: Counter, n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) {
    for (let j = 0; j < 4; j++) { a = a + c.relay(); c.acc = a; }
  }
  const q: any = c;
  return a + (q as Counter).n * 0;
}
function rCont(c: Counter, n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) {
    if (i % 3 === 0) { continue; }
    if (i > 100) { break; }
    a = a + c.relay();
    c.acc = a;
  }
  const q: any = c;
  return a + (q as Counter).n * 0;
}
function rInside(c: Counter, n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) {
    try { a = a + c.relay(); } catch (e) { a = a + 100; }
    c.acc = a;
  }
  return a;
}
function rGuarded(c: Counter, n: number): number {
  let a = 0;
  try {
    for (let i = 0; i < n; i++) { a = a + c.relay(); c.acc = a; }
  } catch (e) {
    return -a;
  } finally {
    c.acc += 1000;
  }
  return a;
}

function describe2(e: any): string {
  if (typeof e === "string") { return "str:" + e; }
  if (e instanceof MyErr) { return "my:" + e.code; }
  return "err:" + e.message;
}
function drive2(f: (c: Counter) => number, limit: number): string {
  let out = "";
  for (let k = 0; k < 6; k++) {
    const c = new Counter(limit);
    try { out += f(c) + "/" + c.n + "/" + c.acc + " "; } catch (e) { out += "T(" + describe2(e) + ")/" + c.n + "/" + c.acc + " "; }
  }
  return out;
}
const six = (s: string): string => s + s + s + s + s + s;

check("rOk", drive2((c) => rOk(c, 60), 0), six("60/0/0 "));
check("rObj", drive2((c) => rObj(c, 60), 40), six("T(my:40)/40/39 "));
check("rObjLate", drive2((c) => rObj(c, 60), 99), six("60/60/60 "));
check("rStr", drive2((c) => rStr(c, 60), 40), six("T(str:boom)/40/39 "));
check("rBridged", drive2((c) => rBridged(c, 60, 30), 0), six("T(err:plainThrow 30)/31/30 "));
check("rNested", drive2((c) => rNested(c, 20), 33), six("T(my:33)/33/32 "));
check("rCont", drive2((c) => rCont(c, 200), 20), six("T(my:20)/20/19 "));
check("rInside", drive2((c) => rInside(c, 60), 40), six("159/60/159 "));
check("rGuarded", drive2((c) => rGuarded(c, 60), 40), six("-39/40/1039 "));

// A handler that lies wholly inside the loop body, next to a call that throws out of
// the loop; and a loop that sits inside a `try` of its own function. Neither region can
// run natively (a handler overlaps it, or its header is protected), so these pin that
// the interpreter's answer survives: the inner handler catches only its own fault, the
// call's throw leaves the loop, the enclosing `finally` still runs.
function rTryNull(c: Counter, n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) {
    let o: Counter | null = c;
    if (i % 7 === 3) { o = null; }
    try { a = a + o.limit * 0; } catch (e) { a = a + 1000; }
    a = a + c.relay();
    c.acc = a;
  }
  const q: any = c;
  return a + (q as Counter).n * 0;
}
function rFinally(c: Counter, n: number): number {
  let a = 0;
  for (let i = 0; i < n; i++) {
    try { a = a + 1; } finally { c.acc += 1; }
    a = a + c.relay();
  }
  const q: any = c;
  return a + (q as Counter).n * 0;
}
function rLoopInTry(c: Counter, n: number): number {
  let a = 0;
  try {
    for (let i = 0; i < n; i++) { a = a + c.relay(); c.acc = a; }
  } finally {
    c.acc += 5000;
  }
  const q: any = c;
  return a + (q as Counter).n * 0;
}
check("rTryNull", drive2((c) => rTryNull(c, 60), 40), six("T(my:40)/40/6039 "));
check("rTryNullLate", drive2((c) => rTryNull(c, 60), 99), six("9060/60/9060 "));
check("rFinally", drive2((c) => rFinally(c, 60), 40), six("T(my:40)/40/40 "));
check("rLoopInTry", drive2((c) => rLoopInTry(c, 60), 40), six("T(my:40)/40/5039 "));
