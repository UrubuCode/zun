// An object is never a function because of the keys it carries.
//
// Why this fixture exists: a callable has no `Any` tag in this engine, so every
// function that rides an `any` lane (an array element, a dynamic call argument,
// a `Set`/`Map` entry) is wrapped in a hidden dynamic object. That box was
// marked by the string property `__boxedFn`, and the canonical identity cell by
// `"\0fn"`, and every reader treated anything carrying one as the function it
// held -- including the program's own object:
//
//   const o: any = {}; o.__boxedFn = function () { return 1; };
//
//   Zun:        typeof o -> "function"
//   node, Bun:  typeof o -> "object"
//
// On a typed class instance it cost more than `typeof`: a box is not a plain
// property holder, so every *dynamic* read of the instance answered `undefined`
// while the typed read stayed correct -- which is how the dynamic readers were
// identified as the mistaken ones.
//
// Ordinary JavaScript: no cast, no exotic receiver. The NUL prefix on `"\0fn"`
// bought nothing, since JS has computed keys and no string is unreachable:
// `faux["\u0000fn"] = f` forged the identity cell, and a `WeakMap` then handed
// back the callable in place of the stored object.
//
// The callable now lives in a nameless internal slot on the box
// (`DynamicObject::boxed_function`), which no program can produce, beside a
// second slot (`canonical_cell`) that keeps the identity cell apart from the
// boxes an array or a call mints per value. It is the same fix as
// `tests/gc-weak/weak-value-boxes-are-not-user-keys.ts` and
// `tests/array/element-accessor-records-are-not-user-keys.ts`.
//
// The boxing path is exercised here too (a function through an array, through
// `bind`, and as a `Set`/`Map` key), because a marker the readers never find
// would pass the corruption checks by never boxing at all.
export {};

// --- The reproducer: the box key on a plain object ---
const o: any = {};
o.__boxedFn = function () {
  return 1;
};
o.real = 3;
console.log("plain_typeof=" + typeof o);
console.log("plain_real=" + String(o.real));
console.log("plain_callable=" + String(typeof o.__boxedFn));

// --- The box key as the object's only key ---
const only: any = {};
only.__boxedFn = function () {
  return 1;
};
console.log("only_typeof=" + typeof only);
console.log("only_keys=" + Object.keys(only).join(","));

// --- A typed class instance: the dynamic read is what regressed ---
class K {
  v: number = 1;
}
const k: any = new K();
k.__boxedFn = function () {
  return 2;
};
console.log("inst_typeof=" + typeof k);
console.log("inst_v=" + String(k.v));

// --- The canonical cell key: a computed key, the same defect ---
const faux: any = {};
faux["\u0000fn"] = () => 7;
faux.real = 3;
console.log("faux_typeof=" + typeof faux);
console.log("faux_real=" + String(faux.real));

// --- A WeakMap must return the object it was given ---
const wm = new WeakMap<object, any>();
const key: any = {};
wm.set(key, faux);
console.log("wm_same=" + (wm.get(key) === faux));
console.log("wm_typeof=" + typeof wm.get(key));

// --- The boxing path itself still has to work ---
function make(n: number) {
  return function () {
    return n;
  };
}
const f = make(1);
const xs: any[] = [f, make(2)];
console.log("arr_call=" + String(xs[0]()));
console.log("arr_same=" + (xs[0] === f));
console.log("arr_typeof=" + typeof xs[0]);
console.log("arr_json=" + JSON.stringify(xs));

// --- One identity per callable, which is what the canonical cell is for ---
const set = new Set<any>();
set.add(f);
set.add(f);
console.log("set_has=" + set.has(f));
console.log("set_size=" + String(set.size));
const map = new Map<any, any>();
map.set(f, "v");
console.log("map_get=" + String(map.get(f)));

// --- A function argument through a dynamic lane ---
function take(g: any): number {
  return Number(g());
}
console.log("bound=" + String(take(f.bind(null))));
console.log("reflect=" + String(Reflect.apply(f, null, [])));
console.log("callback=" + [1, 2, 3].map((x: number) => x * 2).join(","));

// --- A real callable has no such property either ---
console.log("fn_key=" + String((f as any)["__boxedFn"]));
console.log("fn_keys=" + Object.keys(f).join(","));
