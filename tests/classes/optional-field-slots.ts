// A class field declared with `?` must be able to hold an absent value.
//
// Why this fixture exists: `class C { a?: number; constructor(a?: number) {
// this.a = a; } }` -- strict-clean, idiomatic TypeScript, the exact shape
// people write -- **threw** on `new C()`:
//
//   Zun: TypeError: Cannot store undefined in the typed field `a`
//   node: undefined
//
// The `?` never reached sema. `zun_syntax::ast::ClassField` had no
// optionality flag at all, so `a?: number` and `a: number` were the same AST
// and the field kept a typed float slot, which has no representation for
// `undefined`. The flag now carries through to `Checker::widen_for_absent` --
// the same decision `T | null` already went through -- so an optional field of
// a non-reference type becomes a dynamic slot.
//
// One spelling below is deliberately probed with `== null` rather than
// printed: `a?: C` where `C` is a class keeps a **typed reference** slot, and
// a read of an unassigned reference answers `null` in Zun where node and Bun
// answer `undefined`. That is the same layout divergence recorded in
// `docs/refactor-findings.md` for `C | null`, and `== null` is the probe all
// three runtimes agree on. The exact per-tier outcomes are pinned by
// `crates/zun_vm/tests/equivalence_optional_class_fields.rs`; what this
// fixture gates is that none of these declarations throws where node returns
// a value, in the one place that compares Zun against both references.
export {};

// The reproducer: an optional field written from an optional parameter.
class C {
  a?: number;
  constructor(a?: number) {
    this.a = a;
  }
}
console.log("absent", String(new C().a));
const d = new C(5);
console.log("present", String(d.a));
d.a = undefined;
console.log("cleared", String(d.a));

// An optional field with an initializer: the initializer still applies, and
// the slot still admits `undefined` afterwards.
class WithInit {
  a?: number = 1;
}
const w = new WithInit();
console.log("init", String(w.a));
w.a = undefined;
console.log("init-cleared", String(w.a));

// A `#private` optional field, reached through the methods that own it.
class Priv {
  #a?: number;
  put(v?: number) {
    this.#a = v;
  }
  get() {
    return this.#a;
  }
}
const p = new Priv();
console.log("priv-absent", String(p.get()));
p.put(3);
console.log("priv-present", String(p.get()));
p.put();
console.log("priv-cleared", String(p.get()));

// A derived class redeclaring an optional field its base also declares. With
// a single declaration `zun_sema::unset_fields::may_be_unset` widens the slot
// anyway; the pair is what keeps a declaration-driven slot, so it is the shape
// that proves the `?` itself is doing the work. Before the fix the base's
// typed float slot made the read answer `0`, not `undefined`.
class Base {
  a?: number;
}
class Derived extends Base {
  a?: number;
}
const e = new Derived();
console.log("derived", String(e.a));
e.a = undefined;
console.log("derived-cleared", String(e.a));

// An optional method is a method, not a slot.
class Meth {
  m?(): string {
    return "called";
  }
}
const meth = new Meth();
// `meth.m!()` and `meth.m?.()` are both broken for reasons that have nothing
// to do with `?` on a field (they fail the same way on a non-optional method);
// see `docs/refactor-findings.md`. The guarded call is the portable spelling.
console.log("method", typeof meth.m, meth.m ? meth.m() : "absent");

// `declare a?: number` (no slot emitted) and `a!: number` (definite
// assignment) both already read back as absent.
class Declared {
  declare a?: number;
  b!: number;
}
const f = new Declared();
console.log("declare", String(f.a), "bang", String(f.b));

// An optional field whose type is a *class* keeps a typed reference slot, so
// only the `== null` answer is compared across runtimes (see the header).
class Ref {}
class HasRef {
  r?: Ref;
  constructor(r?: Ref) {
    this.r = r;
  }
}
console.log("ref-absent", new HasRef().r == null);
console.log("ref-present", new HasRef(new Ref()).r instanceof Ref);
