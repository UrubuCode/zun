// A method called through `any` takes any number of arguments.
const c: any = { t: "t", f(...a: any[]) { return this.t + a.length + a[a.length - 1]; } };
console.log(c.f(1, 2, 3, 4, 5, 6), c.f(1, 2, 3, 4, 5, 6, 7), c.f(1, 2, 3, 4, 5, 6, 7, 8, 9, 10));
class K { sum(a: any, b: any, d: any, e: any, f: any, g: any, h: any) { return a + b + d + e + f + g + h; } }
const k: any = new K();
function inside() { return k.sum(1, 2, 3, 4, 5, 6, 7); }
console.log(inside());
const cb: any = { run(a: any, b: any, d: any, e: any, f: any, g: any, done: any) { return done(a + g); } };
console.log(cb.run(1, 0, 0, 0, 0, 2, (x: any) => "done " + x));
const arr: any = [];
console.log(arr.push(1, 2, 3, 4, 5, 6, 7, 8), arr.join());
const o: any = { n: null };
console.log(o.n?.f(1, 2, 3, 4, 5, 6, 7), c?.f(1, 2, 3, 4, 5, 6, 7), c.g?.(1, 2, 3, 4, 5, 6, 7));
let n = 0; const next = () => { n++; return c; };
console.log(next().f(1, 2, 3, 4, 5, 6, 7), n);
const key: any = ["f"][0]; const text: string = "f"; const sym: any = Symbol("q");
c[sym] = c.f;
console.log(c[key](1, 2, 3, 4, 5, 6), c[key](1, 2, 3, 4, 5, 6, 7), c[text](1, 2, 3, 4, 5, 6, 7, 8), c[sym](1, 2, 3, 4, 5, 6, 7));
