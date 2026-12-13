// instanceof over user, built-in and derived classes while no prototype is relinked.
class A {} class B extends A {} class C extends B { x = 1; } class E extends Error {} class M extends Map {} class Z {}
const v: any[] = [new A(), new B(), new C(), new E("m"), new M(), {}, [], () => 1, 1, null, "s", Object.create(B.prototype), new Uint8Array(1), Buffer.from("a"), new Date(), /x/, Promise.resolve(), new Map(), Object.create(null), 5n]; (v[2] as any).extra = 1;
const c: any[] = [A, B, C, E, M, Z, Object, Error, Map, Array, Function, Uint8Array, Buffer, Date, RegExp, Promise, Set, TypeError]; const show = (n: string) => { console.log(n); for (const k of c) console.log(k.name, v.map((x) => (x instanceof k ? 1 : 0)).join("")); };
show("plain"); const aliased: any = Error; console.log(new E("q") instanceof aliased, ([] as any) instanceof (globalThis as any).Array); (globalThis as any).Extra = Uint8Array; console.log(v[12] instanceof (globalThis as any).Extra);

class A2 extends Array {} class P2 extends Promise<any> {} class D2 extends Date {} class F2 extends Function {} class U2 extends Uint8Array {} const w: any[] = [new A2(), new D2(0), new U2(2), new String("q"), new Number(1), Object(1n)]; for (const k of [String, Array, Date, Uint8Array, Object, Number, BigInt, A2, D2, U2, Set] as any[]) console.log(k.name, w.map((x) => (x instanceof k ? 1 : 0)).join(""));
