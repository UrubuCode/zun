// A proxy whose handler is a function, and `delete` of fields a class declares.
const p: any = new Proxy(() => {}, () => {}); console.log(typeof p, p());
const q: any = new Proxy({ a: 1 }, function () {}); console.log(q.a, "a" in q, Object.keys(q)); q.b = 2; console.log(q.b, delete q.b, q.b);
const r = Proxy.revocable({ z: 1 }, () => {}); console.log((r.proxy as any).z);
const e: any = new Error("m"); console.log("stack" in e, delete e.stack, e.stack, "stack" in e, Object.hasOwn(e, "stack"), Object.getOwnPropertyDescriptor(e, "stack")); e.stack = "s"; console.log(e.stack, "stack" in e);
class P { x = 1; y: number = 2; s = "t"; } const i: any = new P(); delete i.y; console.log(i.y, "y" in i, Object.hasOwn(i, "y"), Object.getOwnPropertyNames(i), Object.entries(i), Reflect.ownKeys(i)); for (const k in i) console.log(k);
const k = "s"; console.log(delete i[k], i.s, i, structuredClone(i)); i.y = 7; console.log(i.y, "y" in i, Object.keys(i)); const t = new P(); delete (t as any).y; console.log(t.y); t.y = 3; console.log(t.y, "y" in t);
const fz: any = Object.freeze(new P()); console.log(Reflect.deleteProperty(fz, "x"), fz.x);
const typed = new Error("m"); delete typed.stack; console.log(typed.stack);
const left = new P(); delete (left as any).x; console.log(JSON.stringify(left), { ...left });
