// A class field written `x = 1` (no annotation) reached by writes the type
// checker cannot see: an `as any` alias, an untyped constructor parameter, a
// computed key, `Object.assign`, `Object.defineProperty`, `Reflect.set`,
// `delete` and a write to a frozen instance.
//
// Zun lays a declared field out as a fixed slot with a machine type, so a
// foreign write has to be *representable* in that slot, where node and Bun
// store the value as itself. Each probe therefore prints the value, its
// `typeof` and one arithmetic use: a slot that coerced the value is invisible
// in the value alone (`String(NaN)` and a number are both plausible), and the
// type of the read is what a later expression consumes.
export {};

function show(label: string, value: any): void {
  console.log(label + "=" + String(value) + "|" + typeof value);
}

function attempt(label: string, body: () => any): void {
  try {
    show(label, body());
  } catch (e: any) {
    console.log(label + "!" + e.name);
  }
}

// ---------- 1. an `as any` alias writes a string ----------
class Aliased {
  x = 1;
}
const aliased = new Aliased();
attempt("alias_write", () => {
  (aliased as any).x = "text";
  return (aliased as any).x;
});
show("alias_read", aliased.x);
show("alias_plus", aliased.x + 1);
console.log("alias_concat=" + ("" + aliased.x));

// ---------- 2. an untyped constructor parameter: ordinary code, no cast ----------
class FromCtor {
  x = 1;
  constructor(v: any) {
    this.x = v;
  }
}
attempt("ctor_string", () => new FromCtor("text").x);
attempt("ctor_string_plus", () => new FromCtor("text").x + 1);
attempt("ctor_null", () => new FromCtor(null).x);
attempt("ctor_undefined", () => new FromCtor(undefined).x);
attempt("ctor_object", () => JSON.stringify(new FromCtor({ k: 1 }).x));
attempt("ctor_number", () => new FromCtor(7).x);

// A value that arrives through a parameter the checker *can* type is not a
// foreign write at all; it is here as the control.
class FromTypedCtor {
  x = 1;
  constructor(v: number) {
    this.x = v;
  }
}
show("ctor_typed", new FromTypedCtor(7).x);

// ---------- 3. the object surface after a foreign write ----------
class Surface {
  x = 1;
  y = 2;
}
const surface = new Surface();
(surface as any).x = "text";
console.log("keys=" + Object.keys(surface).join("|"));
console.log("in=" + ("x" in surface) + "," + ("z" in surface));
console.log("hasOwn=" + Object.hasOwn(surface, "x"));
console.log("entries=" + JSON.stringify(Object.entries(surface)));
console.log("values=" + JSON.stringify(Object.values(surface)));
console.log("spread=" + JSON.stringify({ ...surface }));
console.log("json=" + JSON.stringify(surface));
console.log("clone=" + JSON.stringify(structuredClone(surface)));
attempt("clone_read", () => structuredClone(surface).x);
let forin = "";
for (const k in surface) forin += k + ";";
console.log("forin=" + forin);

// ---------- 4. property descriptors of a declared field ----------
class Described {
  x = 1;
}
const described = new Described();
const descriptor: any = Object.getOwnPropertyDescriptor(described, "x");
console.log("descriptor=" + JSON.stringify(descriptor));
console.log(
  "configurable=" +
    (descriptor ? descriptor.configurable : "none") +
    ",enumerable=" +
    (descriptor ? descriptor.enumerable : "none") +
    ",writable=" +
    (descriptor ? descriptor.writable : "none"),
);
attempt("define_value", () => {
  Object.defineProperty(described, "x", { value: "text" });
  return (described as any).x;
});
show("define_read", described.x);

// ---------- 5. delete ----------
class Deleted {
  x = 1;
}
const deleted = new Deleted();
attempt("delete", () => delete (deleted as any).x);
show("after_delete_dynamic", (deleted as any).x);
show("after_delete_typed", deleted.x);
console.log("keys_after_delete=" + Object.keys(deleted).join("|"));
console.log("in_after_delete=" + ("x" in deleted));

// ---------- 6. a write to a frozen instance ----------
class Frozen {
  x = 1;
}
const frozen = new Frozen();
Object.freeze(frozen);
console.log("isFrozen=" + Object.isFrozen(frozen));
attempt("frozen_write", () => {
  (frozen as any).x = 5;
  return (frozen as any).x;
});
show("frozen_read", frozen.x);

// ---------- 7. Object.assign, Reflect.set, a computed key ----------
class Assigned {
  x = 1;
}
const assigned = new Assigned();
attempt("assign", () => {
  Object.assign(assigned as any, { x: "text" });
  return (assigned as any).x;
});
show("assign_read", assigned.x);

class Reflected {
  x = 1;
}
const reflected = new Reflected();
attempt("reflect_set", () => Reflect.set(reflected as any, "x", "text"));
show("reflect_read", reflected.x);

class Computed {
  x = 1;
}
const computed = new Computed();
const key = "x";
attempt("computed_write", () => {
  (computed as any)[key] = "text";
  return (computed as any)[key];
});
show("computed_read", computed.x);
