// `recv.method(...args)` must behave the same inside a function as at top level.
class K {
  base = 10;
  rest(...a: any[]) { return a.length; }
  mix(a?: any, b?: any, ...r: any[]) { return this.base + ":" + a + ":" + b + ":" + r.length; }
  fwd(...a: any[]) { return this.mix(...a) + "/" + this.mix(0, ...a); }
  static st(...a: any[]) { return a.length; }
}
const k = new K();
const sp: any[] = [1, 2, 3];
console.log("top", k.rest(...sp), k.mix(...sp));
function inside() {
  return [k.rest(...sp), k.mix(...sp), k.mix(...[]), k.fwd(7, 8, 9), K.st(...sp, 4)].join(" ");
}
console.log(inside());
let calls = 0;
const get = () => { calls++; return k; };
function once() { return get().mix(...sp); }
console.log(once(), calls);
const arr: any[] = [5];
function arrays() { arr.push(...sp); return arr.join() + " " + arr.slice(...([1, 3] as [number, number])).join(); }
console.log(arrays());
const o: any = { t: 1, m(...a: any[]) { return this.t + a.length; } };
function dynamic() { return o.m(...sp, 0); }
console.log(dynamic());
function missing() { try { (o as any).nope(...sp); } catch (e: any) { return e.name; } }
console.log(missing());
