// A WeakMap must return the object it was given, whatever keys that object has.
//
// Why this fixture exists: the ephemeron floor under `WeakMap` holds
// object -> object, so a stored value that is not an object is boxed into a
// hidden dynamic object. That box was marked by the string property `__wmv`,
// and `get` unwrapped **anything** carrying that key -- including the program's
// own object:
//
//   const val = { __wmv: 42, real: 1 };
//   wm.set(key, val); const got = wm.get(key);
//
//   Zun:        got === val -> false   got.real -> undefined   got -> 42
//   node, Bun:  got === val -> true    got.real -> 1           got -> the object
//
// Ordinary JavaScript: no cast, no function value, no exotic receiver. Any
// program whose stored object happened to have a property named `__wmv` got a
// different object back -- silent data corruption.
//
// The marker is now a nameless internal slot on the box (`DynamicObject::
// weak_value`), which no program can produce. Renaming the key was not an
// option: JS has computed keys, so no string is unreachable -- the sibling
// function-cell key `"\0fn"` was given a NUL prefix for this same reason and is
// still forged by `p["\0fn"] = fn`.
//
// The boxing path is exercised here too (a stored number, string and
// `undefined` round-trip), because a marker the reader never finds would pass
// the corruption checks by never boxing at all. `WeakSet` keys each member to
// itself and never boxes, and `WeakRef`/`FinalizationRegistry` hold their
// payloads in typed slots; all three were measured against node before the
// change and already agreed, and are kept here as the regression floor.
export {};

const wm = new WeakMap<object, any>();

// --- The reproducer: the box key beside other keys ---
const key: any = {};
const val: any = { __wmv: 42, real: 1 };
wm.set(key, val);
const got: any = wm.get(key);
console.log("same=" + (got === val));
console.log("real=" + String(got.real));
console.log("json=" + JSON.stringify(got));

// --- The worst shape: the box key is the object's only key ---
const onlyKey: any = {};
const only: any = { __wmv: 1 };
wm.set(onlyKey, only);
console.log("only_same=" + ((wm.get(onlyKey) as any) === only));
console.log("only_json=" + JSON.stringify(wm.get(onlyKey)));

// --- The box key holding an object: the old reader unwrapped one level, so it
// returned a wrong *object* rather than a wrong primitive ---
const nestedKey: any = {};
const inner: any = { deep: 7 };
const nested: any = { __wmv: inner };
wm.set(nestedKey, nested);
console.log("nested_same=" + ((wm.get(nestedKey) as any) === nested));
console.log("nested_inner=" + ((wm.get(nestedKey) as any) === inner));

// --- has / delete never read the value and were already right ---
const hasKey: any = {};
wm.set(hasKey, { __wmv: 42 } as any);
console.log("has=" + wm.has(hasKey));
console.log("delete=" + wm.delete(hasKey));
console.log("has_after=" + wm.has(hasKey));

// --- The boxing path itself still has to work ---
const numberKey: any = {};
const stringKey: any = {};
const undefinedKey: any = {};
wm.set(numberKey, 42);
wm.set(stringKey, "hello");
wm.set(undefinedKey, undefined);
console.log("number=" + String(wm.get(numberKey)));
console.log("string=" + String(wm.get(stringKey)));
console.log("undefined=" + String(wm.get(undefinedKey)));
console.log("undefined_has=" + wm.has(undefinedKey));

// --- WeakSet: a member carrying the key (never boxed, never affected) ---
const ws = new WeakSet<object>();
const member: any = { __wmv: 5 };
ws.add(member);
console.log("ws_has=" + ws.has(member));
console.log("ws_delete=" + ws.delete(member));
console.log("ws_has_after=" + ws.has(member));

// --- WeakRef: the target is held in a typed slot, so it is returned whole ---
const target: any = { __wmv: 9, other: 2 };
const ref = new WeakRef<any>(target);
console.log("ref_same=" + (ref.deref() === target));
console.log("ref_json=" + JSON.stringify(ref.deref()));

// --- FinalizationRegistry: the held value is an arbitrary boxed `Any`, not a
// keyed property; registering one shaped like the box must not throw ---
const registry = new FinalizationRegistry((held: any) => {
  console.log("held=" + JSON.stringify(held));
});
registry.register({ __wmv: 1 } as any, { __wmv: 3, tag: "h" } as any);
console.log("registered=true");
