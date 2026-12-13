// The same family as `inferred-field-foreign-writes.ts` for a field that is
// annotated `x: number = 1`. The annotation is what Zun has always turned into
// a typed slot, so these probes describe behaviour the project already ships;
// they are here so the unannotated spelling can be compared against them
// fixture by fixture instead of by memory.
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
  x: number = 1;
}
const aliased = new Aliased();
attempt("alias_write", () => {
  (aliased as any).x = "text";
  return (aliased as any).x;
});
show("alias_read", aliased.x);
show("alias_plus", aliased.x + 1);
console.log("alias_concat=" + ("" + aliased.x));

// ---------- 2. an untyped constructor parameter ----------
class FromCtor {
  x: number = 1;
  constructor(v: any) {
    this.x = v;
  }
}
attempt("ctor_string", () => new FromCtor("text").x);
attempt("ctor_string_plus", () => new FromCtor("text").x + 1);
attempt("ctor_null", () => new FromCtor(null).x);
attempt("ctor_undefined", () => new FromCtor(undefined).x);
attempt("ctor_number", () => new FromCtor(7).x);

// ---------- 3. the object surface after a foreign write ----------
class Surface {
  x: number = 1;
  y: number = 2;
}
const surface = new Surface();
(surface as any).x = "text";
console.log("keys=" + Object.keys(surface).join("|"));
console.log("in=" + ("x" in surface));
console.log("spread=" + JSON.stringify({ ...surface }));
console.log("json=" + JSON.stringify(surface));
console.log("clone=" + JSON.stringify(structuredClone(surface)));

// ---------- 4. descriptors, delete, freeze ----------
class Described {
  x: number = 1;
}
const described = new Described();
const descriptor: any = Object.getOwnPropertyDescriptor(described, "x");
console.log("descriptor=" + JSON.stringify(descriptor));
console.log(
  "configurable=" + (descriptor ? descriptor.configurable : "none"),
);
attempt("define_value", () => {
  Object.defineProperty(described, "x", { value: "text" });
  return (described as any).x;
});

class Deleted {
  x: number = 1;
}
const deleted = new Deleted();
attempt("delete", () => delete (deleted as any).x);
show("after_delete", (deleted as any).x);
console.log("keys_after_delete=" + Object.keys(deleted).join("|"));

class Frozen {
  x: number = 1;
}
const frozen = new Frozen();
Object.freeze(frozen);
attempt("frozen_write", () => {
  (frozen as any).x = 5;
  return (frozen as any).x;
});
show("frozen_read", frozen.x);

// ---------- 5. Object.assign and Reflect.set ----------
class Assigned {
  x: number = 1;
}
const assigned = new Assigned();
attempt("assign", () => {
  Object.assign(assigned as any, { x: "text" });
  return (assigned as any).x;
});

class Reflected {
  x: number = 1;
}
const reflected = new Reflected();
attempt("reflect_set", () => Reflect.set(reflected as any, "x", "text"));
show("reflect_read", reflected.x);
