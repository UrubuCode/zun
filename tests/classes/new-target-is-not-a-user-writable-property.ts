// `new.target` inside a constructor must name the class that was instantiated,
// and a script must not be able to change it by writing to the prototype.
//
// Why this fixture exists: `new.target` was lowered to
// `box(this).constructor.__classDesc` -- two dynamic reads through the
// prototype chain -- so `C.prototype.constructor` was the engine's record of it,
// a property any program can assign:
//
//   class A { seen: any = null; constructor() { this.seen = new.target; } }
//   (A.prototype as any).constructor = B;
//   new A().seen === A        Zun: false     node, Bun: true
//
//   (C.prototype as any).constructor = { __classDesc: 5 };
//   typeof new C().t          Zun: "number"  node, Bun: "function"
//
// `typeof new.target` answering `"number"` is a value it cannot have in
// JavaScript: the second read found the forged `__classDesc` key on the
// program's own object. The answer is now one native read of the receiver's
// header rid (`newTarget.newTargetClass`), the fact the engine already stores
// and no program can write -- the same move the `WeakMap` value box got.
//
// The `new.target` paths that do not go through this lowering are exercised
// beside it (a plain function with and without `new`, a derived constructor, an
// arrow inside a constructor), because a lowering that answered `undefined`
// everywhere would satisfy the reproducer and break the language.
export {};

class A {
  seen: any = null;
  constructor() {
    this.seen = new.target;
  }
}
class B {}

// --- The reproducer: the record reassigned to another class ---
(A.prototype as any).constructor = B;
console.log("reassigned=" + (new A().seen === A));
console.log("not_b=" + (new A().seen === B));

// --- The worse shape: the record reassigned to a plain object carrying the key
// the second read looked for ---
class C {
  t: any = null;
  constructor() {
    this.t = new.target;
  }
}
(C.prototype as any).constructor = { __classDesc: 5 };
console.log("forged_typeof=" + typeof new C().t);
console.log("forged_is_c=" + (new C().t === C));

// --- An untouched class is unaffected and must stay so ---
class D {
  t: any = null;
  constructor() {
    this.t = new.target;
  }
}
console.log("plain_class=" + (new D().t === D));

// --- A derived constructor sees the most-derived class ---
class Base {
  t: any = null;
  constructor() {
    this.t = new.target;
  }
}
class Derived extends Base {}
console.log("derived=" + ((new Derived() as any).t === Derived));
console.log("derived_not_base=" + ((new Derived() as any).t === Base));
console.log("base=" + (new Base().t === Base));

// --- An arrow inside a constructor inherits it lexically ---
class Arrowed {
  t: any = null;
  constructor() {
    this.t = (() => new.target)();
  }
}
console.log("arrow=" + (new Arrowed().t === Arrowed));

// --- Reflect.construct with no explicit newTarget is the target itself ---
console.log("reflect=" + ((Reflect.construct(D, []) as any).t === D));

// --- A plain function: `undefined` when called, the function when constructed ---
function plain(this: any) {
  return new.target;
}
console.log("fn_call=" + String((plain as any)()));
console.log("fn_new=" + typeof new (plain as any)());

// --- An Error subclass constructor still answers its own class ---
class MyError extends Error {
  t: any = null;
  constructor() {
    super("x");
    this.t = new.target;
  }
}
console.log("error_subclass=" + ((new MyError() as any).t === MyError));
