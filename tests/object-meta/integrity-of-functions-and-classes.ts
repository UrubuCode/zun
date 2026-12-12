// Functions, classes and namespaces are extensible until a program says otherwise.
class K { static v = 1; }
const dynamic: any = K;
const f: any = function () { return 2; };
const state = (o: any) => [Object.isExtensible(o), Object.isSealed(o), Object.isFrozen(o)].map(Number).join("");
console.log(state(JSON), state(Math), state(K), state(dynamic), state(Map), state(f), state(() => 1));
console.log(Object.getPrototypeOf(JSON) === Object.prototype, Object.getPrototypeOf(Map) === Function.prototype);
console.log(Object.freeze(f) === f, state(f), f(), Object.freeze(K) === K, state(K), K.v);
const sealed: any = Object.seal(() => 3);
console.log(sealed(), state(sealed));
const closed: any = Object.preventExtensions(class Q { m() { return 4; } });
console.log(new closed().m(), Object.isExtensible(closed));
