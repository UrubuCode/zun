// A block at the top of a module has a scope of its own.
{ const s: number = 1; console.log("in block", s); } console.log("after block, typeof s:", typeof s);
class A { push(x: any): any { return "A.push " + String(x); } constructor(o?: any) {} } class B { cb: any; write(x: any): any { return "B.write " + String(x); } constructor(o?: any) { this.cb = o; } }
{ const s = new A(); console.log(s.push(0)); } { const s = new B({ cb: () => s.write(1) }); console.log(s.write(0), s.cb.cb()); }
const keep: any[] = []; { let n = 0; const inc = () => ++n; keep.push(inc); function inner() { return n * 10; } inc(); console.log(inner()); } { let n = "other"; keep.push(() => n); } console.log(keep[0](), keep[0](), keep[1]());
{ class Local { v = 7; get() { return this.v; } } const l = new Local(); console.log(l.get(), { l }.l.v); } var shared = 1; { var shared = 2; let x = shared; { let x = 5; console.log(x); } console.log(x); } console.log(shared);
{ const { a, b: [c] } = { a: 1, b: [2] }; console.log(a + c); } { const a = async () => { await null; console.log("async", a === a); }; a(); } for (const i of [1, 2]) { const i2 = i * 2; keep.push(() => i2); } console.log(keep[2]() + keep[3]()); function outer() { return typeof hidden; } { const hidden = 1; console.log(outer(), hidden); }
