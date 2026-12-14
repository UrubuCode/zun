// An array element must be the object the program put there, whatever keys it
// has -- and an index defined with a getter must still read through it.
//
// Why this fixture exists: `Object.defineProperty(arr, "3", { get })` stores a
// one-slot *accessor record* in the element slot (the getter under its `"v"`
// key), and every element reader recognised that record by the string property
// `__elemAcc`. So a program's own object carrying that key was read as a
// record, and the readers asked it for a getter it did not have:
//
//   const arr: any[] = [{ __elemAcc: true, v: 5 }];
//
//   JSON.stringify(arr)             Zun: [null]  node, Bun: [{"__elemAcc":true,"v":5}]
//   JSON.stringify(arr.map(x => x)) Zun: [null]  node, Bun: [{"__elemAcc":true,"v":5}]
//   JSON.stringify(arr[0])          Zun and node: the object
//
// Direct indexing was already right, which is how the element readers were
// identified as the mistaken ones. The marker is now a nameless internal slot
// on the record (`DynamicObject::element_accessor`), which no program can
// produce -- the same fix the `WeakMap` value box got, for the same reason:
// JS has computed keys, so no string key is unreachable.
//
// The accessor path itself is exercised below too, because a marker the readers
// never find would pass the corruption checks by never reading an accessor.
export {};

// --- The reproducer ---
const arr: any[] = [{ __elemAcc: true, v: 5 }];
console.log("json=" + JSON.stringify(arr));
console.log("map=" + JSON.stringify(arr.map((x: any) => x)));
console.log("index=" + JSON.stringify(arr[0]));
console.log("same=" + (arr.map((x: any) => x)[0] === arr[0]));

// --- A non-boolean payload under the key: the old readers did not look at the
// value at all, only at the key's presence ---
const odd: any[] = [{ __elemAcc: "no", v: "kept" }, { __elemAcc: 0 }];
console.log("odd=" + JSON.stringify(odd));
console.log("odd_filter=" + JSON.stringify(odd.filter(() => true)));

// --- The worst shape: the key is the object's only key ---
const only: any[] = [{ __elemAcc: 1 }];
console.log("only=" + JSON.stringify(only));
console.log("only_slice=" + JSON.stringify(only.slice()));

// --- Reflection over such an object is unaffected and must stay so ---
const plain: any = { __elemAcc: true, v: 5 };
console.log("keys=" + JSON.stringify(Object.keys(plain)));
console.log("spread=" + JSON.stringify({ ...plain }));
console.log("entries=" + JSON.stringify(Object.entries(plain)));

// --- A sparse array holding one: the holes must stay holes ---
const sparse: any[] = [];
sparse[2] = { __elemAcc: true, v: 9 };
console.log("sparse=" + JSON.stringify(sparse));
console.log("sparse_len=" + sparse.length);
console.log("sparse_in=" + (0 in sparse) + "," + (2 in sparse));

// --- A typed array coerces its input to numbers, so such an object becomes
// NaN -> 0; it must not be read as a record either ---
const typed = new Uint8Array(2);
typed[0] = 7;
console.log("typed=" + JSON.stringify(Array.from(typed)));
const fromObject = Uint8Array.from([{ __elemAcc: true, v: 5 } as any, 3] as any);
console.log("typed_from=" + JSON.stringify(Array.from(fromObject)));

// --- The accessor path itself still has to work ---
const withGetter: any[] = [1, 2, 3];
Object.defineProperty(withGetter, "1", { get: () => 42, enumerable: true, configurable: true });
console.log("getter_index=" + String(withGetter[1]));
console.log("getter_map=" + JSON.stringify(withGetter.map((x: any) => x)));
console.log("getter_json=" + JSON.stringify(withGetter));

// --- ... and an accessor element whose getter is absent reads as undefined.
// Writing *through* a plain index (`arr[0] = 11`) is a separate, pre-existing
// gap -- Zun stores over the record instead of calling the setter, and node
// throws for a getter-only index -- so it is pinned in the Rust test rather
// than here, where it would read as a regression of this change ---
const setterOnly: any[] = [1];
Object.defineProperty(setterOnly, "0", {
  set: (_value: any) => {},
  configurable: true,
});
console.log("setter_read=" + String(setterOnly[0]));
