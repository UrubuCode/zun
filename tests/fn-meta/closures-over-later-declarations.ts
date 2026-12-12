// A closure may read a binding declared after it; calling it too early throws.
function simple(): any { const h: any = () => w; const w: any = 5; return h(); }
console.log(simple());
function early(): any { const h = () => w; try { h(); } catch (e: any) { console.log(e.name, e.message); } const w = 1; return h(); }
console.log(early());
function mutual(n: number): boolean { const even = (x: number): boolean => x === 0 || odd(x - 1); const odd = (x: number): boolean => x !== 0 && even(x - 1); return even(n); }
console.log(mutual(10), mutual(7));
function nested() { function inner() { return () => v + 1; } const f = inner(); let v = 1; v = 41; return f(); }
console.log(nested());
function loops() { const fs: any[] = []; for (let i = 0; i < 3; i++) { fs.push(() => sq); const sq = i * i; } return fs.map((f) => f()).join(); }
console.log(loops());
function destructured(o: any) { const g = () => a + b + c; const { a, n: { b } } = o; const [c] = o.l; return g(); }
console.log(destructured({ a: 1, n: { b: 2 }, l: [3] }));
function shadowed() { const f = () => { const x = [1, 2]; return x.length; }; const x: number[] = [1, 2, 3]; return f() + x.length; }
console.log(shadowed());
function assigned() { const set = () => { late = 9; }; let late = 1; set(); return late; }
console.log(assigned());
function direct() { const f = () => q; try { console.log(q); } catch (e: any) { console.log(e.name); } const q = 2; return f() + q; }
console.log(direct());
async function later() { const run = async () => { await null; return done + 1; }; const p = run(); const done = 1; return p; }
later().then((v) => console.log("async", v));
function* gen() { const g = () => z; const z = yield 1; yield g(); }
const it = gen(); it.next(); console.log(it.next(8 as any).value);
function callsEarly() { const f = () => fn(); try { f(); } catch (e: any) { console.log(e.name); } const fn = () => "fn"; return f(); }
console.log(callsEarly());
class K { m() { const cb = () => this.v + off; const off = 2; return cb(); } v = 40; }
console.log(new K().m());
