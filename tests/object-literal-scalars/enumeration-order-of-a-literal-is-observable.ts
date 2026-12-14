// Property enumeration order of an object literal is observable, so a literal
// that reaches any enumeration is not replaceable by locals.
//
// Why this fixture exists: `zun_sema::scalar_literals` turns `const o = {x, y}`
// into one local per property when nothing can observe the object. Locals have
// no key order, no key *set*, and no JSON form, so every enumerating operation
// has to force the pass to decline:
//
//   const o = { b: 1, a: 2 }; Object.keys(o).join(",")
//
//   node, Bun, Zun:  "b,a"   -- insertion order, not sorted
//
// A wrong scalarisation would not print the wrong order here; it would print
// nothing at all, or the keys of an empty object. Integer-like keys reorder
// before string keys, which is the part a per-property local could never
// reproduce, so it is pinned here too.
export {};

// --- Insertion order, including a key added later ---
const o = { b: 1, a: 2 };
console.log("keys=" + Object.keys(o).join(","));
console.log("values=" + Object.values(o).join(","));
console.log("entries=" + JSON.stringify(Object.entries(o)));
console.log("json=" + JSON.stringify(o));

// --- for..in walks the same order ---
let walked = "";
for (const k in o) {
  walked += k;
}
console.log("forin=" + walked);

// --- Integer-like keys come first, in numeric order ---
const mixed: any = { b: 1, 2: 2, a: 3, 1: 4 };
console.log("mixed_keys=" + Object.keys(mixed).join(","));
console.log("mixed_json=" + JSON.stringify(mixed));

// --- Spreading copies the keys, in order ---
const source = { x: 1, y: 2 };
const copy = { ...source };
console.log("copy_keys=" + Object.keys(copy).join(","));
console.log("copy_x=" + String(copy.x));

// --- Object.assign reads the source as an object ---
const target: any = {};
Object.assign(target, source);
console.log("assign_keys=" + Object.keys(target).join(","));

// --- A key count, which needs the object to exist ---
const counted = { p: 1, q: 2, r: 3 };
console.log("count=" + String(Object.keys(counted).length));
console.log("stringified=" + JSON.stringify(counted));

// --- getOwnPropertyNames and the descriptor of a plain data property ---
const described = { x: 1 };
console.log("names=" + Object.getOwnPropertyNames(described).join(","));
const d = Object.getOwnPropertyDescriptor(described, "x");
console.log("writable=" + String(d && d.writable));
console.log("enumerable=" + String(d && d.enumerable));
