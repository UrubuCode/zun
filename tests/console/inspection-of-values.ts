// console.log prints values the way Node's util.inspect does.
class K { a = 1; }
class L extends K { b = [1]; }
function named() {}
const loop: any = { x: 1 };
loop.self = loop;
console.log(new Map<any, any>([[1, "a"], ["k", { z: 1 }]]), new Set([1, "b"]), /a/g, 5n, new L(), K, L, named, () => 1);
console.log([undefined, null, , , 3], "str", ["str", 'it\'s', "a\nb"], [-0, NaN, Infinity], [Symbol("s")], [5n, true]);
console.log(new Date(0), [new Date(1)], new Date(NaN), [new Map()], Object.create(null), new WeakMap());
console.log({ named, [Symbol("q")]: 1, "a-b": 2, get g() { return 1; }, set s(v: any) {}, get b() { return 1; }, set b(v: any) {} });
console.log(loop, [[1, [2, [3, [4]]]]], { a: { b: { c: { d: 1 } } } }, { e: {}, f: [] });
console.log(new Uint8Array([1, 2]), Buffer.from("ab"), [Object(1), Object("s")]);
console.log(Array.from({ length: 30 }, (_, i) => i * 3), Array.from({ length: 120 }, () => 1));
console.log({ first: "a long enough string value", second: "another long string value", third: "and one more of them" });
console.log(["apple", "banana", "cherry", "dragonfruit", "elderberry", "fig", "grape", "honeydew"]);
console.log(Object.assign(() => 1, { p: 1 }), Object.assign([1, 2], { extra: true }), Object.assign(/r/, { q: 1 }));
