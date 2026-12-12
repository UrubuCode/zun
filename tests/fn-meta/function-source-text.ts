// Function.prototype.toString answers the text a function or class was written as.
const arrow: any = () => 'meow';
function declared(a, b = 2) { return a + b; }
const object: any = { m(x) { return x; }, get q() { return 1; }, async k() {}, *[Symbol.iterator]() {}, "a b"() {}, f: function () { return 1; } };
class K { z(a) { return a; } static s() {} }
console.log(String(arrow), `${declared}`, "" + arrow, [arrow].join());
console.log(declared.toString(), Function.prototype.toString.call(declared));
console.log(object.m.toString(), object.k.toString(), object[Symbol.iterator].toString(), object["a b"].toString(), object.f.toString());
console.log((Object.getOwnPropertyDescriptor(object, "q") as any).get.toString());
console.log((K.prototype as any).z.toString(), String(K));
console.log(Math.max.toString(), String(parseInt), String(declared.bind(null)));
console.log(new Function("return (" + function (n) { return n * 2; } + ")(21)")());
