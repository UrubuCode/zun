// A property access that is not a static name keeps an object literal an
// object.
//
// Why this fixture exists: `zun_sema::scalar_literals` resolves `o.x` to a
// local only because the name is in the IL. A key computed at run time has no
// slot to resolve to, and neither has a name the literal never had:
//
//   const o: any = { x: 1 }; const k = "x"; o[k]
//
//   node, Bun, Zun:  1
//
// `delete` is the sharper case. A local cannot be deleted, so a literal that
// reaches `delete` must stay an object or the deletion would silently do
// nothing and the later read would answer the old value instead of `undefined`.
// Adding a key the literal did not have is refused for the same reason: the
// pass has no slot for it, and reading it back must not find a stale one.
export {};

// --- A key read through a variable ---
const o: any = { x: 1, y: 2 };
const k = "x";
console.log("computed=" + String(o[k]));
console.log("literal_index=" + String(o["y"]));

// --- A key built at run time ---
const built = "x" + "";
console.log("built=" + String(o[built]));

// --- delete removes the property, and the read then answers undefined ---
const d: any = { x: 1, y: 2 };
console.log("before=" + String(d.x));
console.log("deleted=" + String(delete d.x));
console.log("after=" + String(d.x));
console.log("remaining=" + Object.keys(d).join(","));

// --- A name the literal never had ---
const grown: any = { x: 1 };
console.log("missing=" + String(grown.z));
grown.z = 2;
console.log("added=" + String(grown.z));
console.log("grown_keys=" + Object.keys(grown).join(","));

// --- `in` asks whether the key is there at all ---
const probed: any = { x: 1 };
console.log("has_x=" + ("x" in probed));
console.log("has_z=" + ("z" in probed));
delete probed.x;
console.log("has_x_after=" + ("x" in probed));

// --- A dash key is only reachable as an index ---
const dashed: any = { "a-b": 1 };
console.log("dashed=" + String(dashed["a-b"]));

// --- Reflect reads the object as an object ---
const reflected = { x: 1 };
console.log("reflect_get=" + String(Reflect.get(reflected, "x")));
console.log("reflect_keys=" + Reflect.ownKeys(reflected).join(","));
