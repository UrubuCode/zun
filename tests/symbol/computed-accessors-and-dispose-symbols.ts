// Accessors under computed keys, the dispose symbols, and Function.prototype members of classes.
const key = "pair"; const sym = Symbol("s"); let stored: any = 1; const order: string[] = []; const k = (n: string) => { order.push(n); return n; };
const o: any = { get [key]() { return stored; }, set [key](v: any) { stored = v * 2; }, get [sym]() { return "sym:" + this.plain; }, plain: 7, get [1 + 2]() { return "three"; }, get [k("a")]() { return 1; }, [k("b")]: 2, get lit() { return 8; } };
o.pair = 5; console.log(o.pair, o[sym], o[3], order.join(), o.lit, Object.keys(o).join()); console.log(JSON.stringify(o)); const d: any = Object.getOwnPropertyDescriptor(o, "pair"); console.log(typeof d.get, typeof d.set, d.enumerable);
class Res { name: string; constructor(n: string) { this.name = n; } [Symbol.dispose]() { console.log("dispose", this.name); } async [Symbol.asyncDispose]() { console.log("async", this.name); return 1; } }
const r: any = new Res("r"); r[Symbol.dispose](); r[Symbol.asyncDispose]().then((v: any) => console.log("then", v)); console.log(typeof Symbol.dispose, Symbol.dispose === (Symbol as any)["dispose"]);
const plain: any = { [Symbol.dispose]() { return "pd"; } }; console.log(plain[Symbol.dispose]());
const C: any = class { static s() { return 1; } }; console.log(typeof C.call, typeof C.bind, typeof (Map as any).apply, typeof C.nope, C.s()); const slice: any = Function.call.bind(Array.prototype.slice); console.log(slice([1, 2, 3], 1).join()); const un: any = (Function.prototype as any).call.bind(String.prototype.toUpperCase); console.log(un("x"));
