// An assignment runs the setter an object inherits from `Object.prototype`; a literal does not.
const seen: string[] = [];
Object.defineProperty(Object.prototype, "library", { configurable: true, get() { return "got"; }, set(v: any) { seen.push("set " + v); } });
Object.defineProperty(Object.prototype, "fixed", { configurable: true, get() { return 1; } });
const o: any = {}; o.library = 1; console.log(seen.join(), Object.keys(o).length, o.library);
o["library"] = 2; const k = "library"; o[k] = 3; console.log(seen.join(), Object.keys(o).length);
const lit: any = { library: 5, fixed: 6, f() { return 7; } }; console.log(lit.library, lit.fixed, lit.f(), Object.keys(lit).join(), seen.length);
const comp: any = { [k]: 8 }; console.log(comp.library, seen.length); const ak: any = k; const comp2: any = { [ak]: 9 }; console.log(comp2.library, seen.length);
const spread: any = { ...lit }; console.log(spread.library, seen.length);
class E extends Error { constructor(m: string) { super(m); const self: any = this; self.library = "x"; } }
new E("m"); console.log(seen[seen.length - 1]);
const bare: any = Object.create(null); bare.library = 4; console.log(bare.library, seen.length);
const arr: any = []; arr.library = "arr"; const fn: any = () => 1; fn.library = "fn"; const map: any = new Map(); map.library = "map"; console.log(seen.slice(4).join());
console.log(Reflect.set({}, "library", "r"), seen[seen.length - 1], JSON.parse('{"library":1}').library);
const over: any = { get a() { return 1; }, a: 2, b: 1, b: 3, c: () => 1, c: 4 } as any; console.log(over.a, over.b, over.c);
delete (Object.prototype as any).library; delete (Object.prototype as any).fixed; o.library = 10; console.log(o.library);
