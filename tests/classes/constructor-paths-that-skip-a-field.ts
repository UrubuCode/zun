// A declared field keeps its typed slot only when *every* path through the
// constructor stores it.
//
// Why this fixture exists: `zun_sema::unset_fields::may_be_unset` decided that
// from whether a store appeared anywhere in the constructor body, which is a
// presence test, not a path test. The reproducer:
//
//   class C { a: number; constructor(a: number) { if (a === 3) return; this.a = a; } }
//   new C(3).a       // Zun: 0        node and Bun: undefined
//
// The store is there, so the field kept a typed float slot, and the instance
// that took the early return read that slot's zero. A typed zero is still a
// wrong value, just no longer a crash -- the defect issue #27 names.
//
// Every `skip-*` line below is a path that reaches the end of the constructor
// with the field unset: an early `return`, one nested a block deeper, one out
// of a loop body, a store in only one arm of a branch, a store only inside a
// loop that may run zero times, a short-circuited store, a store in a closure
// that is never called, and a `switch` with no `default`. All of them must read
// `undefined`, which is what Bun and Node both answer.
//
// Every `keep-*` line is a path that does store, and exists the other way
// round: the fixture gates that the path walk has not changed any answer that
// was already right. A `throw` ahead of the store is one of them -- a
// constructor that throws hands no object back, so nothing can read the slot.
//
// Three shapes store on every path and are **deliberately left widened**: a
// store inside a `try`, a `switch` whose every arm including `default` stores,
// and a store through `const self = this`. Crediting them would give the field
// a typed numeric slot, and a typed numeric slot silently runs `ToNumber` on
// the stored value -- so each would answer `NaN` where node and Bun answer the
// value. The `any-*` lines below are that counter-example: they print `x`, and
// they are what holds the widening in place until the coercion is fixed. See
// `docs/refactor-findings.md`.
//
// Node and Bun agree on every line here; none of the values is a divergence
// being pinned. The per-tier outcomes (Tier 0 and the bridged host) are pinned
// by `crates/zun_vm/tests/equivalence_unset_field_paths.rs`; what this fixture
// gates is the value itself, in the one place that compares Zun against both
// reference runtimes.
export {};

// The reproducer.
class EarlyReturn {
  a: number;
  constructor(a: number) {
    if (a === 3) return;
    this.a = a;
  }
}
console.log("skip-early-return", String(new EarlyReturn(3).a));
console.log("keep-early-return", String(new EarlyReturn(5).a));

// The same return, one block further in.
class NestedReturn {
  a: number;
  constructor(a: number) {
    {
      if (a === 3) {
        return;
      }
    }
    this.a = a;
  }
}
console.log("skip-nested-return", String(new NestedReturn(3).a));

// A return out of a loop body leaves the same hole as one at the top level.
class ReturnInLoop {
  a: number;
  constructor(n: number) {
    for (let i = 0; i < n; i++) {
      if (i === 2) return;
    }
    this.a = n;
  }
}
console.log("skip-return-in-loop", String(new ReturnInLoop(5).a));
console.log("keep-return-in-loop", String(new ReturnInLoop(1).a));

// A `break` and a `continue` stay inside the loop, so the store after it is
// still reached on every path.
class BreakInLoop {
  a: number;
  constructor(n: number) {
    for (let i = 0; i < n; i++) {
      if (i === 2) break;
      if (i === 1) continue;
    }
    this.a = n;
  }
}
console.log("keep-break-in-loop", String(new BreakInLoop(5).a));

// One arm of a branch is not every arm.
class OneArm {
  a: number;
  constructor(n: number) {
    if (n > 0) {
      this.a = n;
    }
  }
}
console.log("skip-one-arm", String(new OneArm(0).a));
console.log("keep-one-arm", String(new OneArm(4).a));

// Both arms are.
class BothArms {
  a: number;
  constructor(n: number) {
    if (n > 0) {
      this.a = n;
    } else {
      this.a = -1;
    }
  }
}
console.log("keep-both-arms", String(new BothArms(0).a));

// A loop body may run zero times.
class LoopOnly {
  a: number;
  constructor(n: number) {
    for (let i = 0; i < n; i++) {
      this.a = i;
    }
  }
}
console.log("skip-loop-only", String(new LoopOnly(0).a));
console.log("keep-loop-only", String(new LoopOnly(3).a));

// `cond && (this.a = n)` stores only when `cond` holds.
class ShortCircuit {
  a: number;
  constructor(n: number) {
    (n > 0) && (this.a = n);
  }
}
console.log("skip-short-circuit", String(new ShortCircuit(0).a));

// A closure that is never called stores nothing.
class InClosure {
  a: number;
  constructor(n: number) {
    const set = () => {
      this.a = n;
    };
    if (n > 10) set();
  }
}
console.log("skip-closure", String(new InClosure(1).a));

// A constructor that throws hands no object back, so the guard ahead of the
// store costs nothing.
class ThrowingGuard {
  a: number;
  constructor(n: number) {
    if (n < 0) throw new RangeError("negative");
    this.a = n;
  }
}
console.log("keep-throwing-guard", String(new ThrowingGuard(2).a));
try {
  new ThrowingGuard(-1);
} catch (e) {
  console.log("keep-throwing-guard-threw", (e as Error).name);
}

// A store in a `try` body can be cut short by a throw the `catch` swallows...
class TryBody {
  a: number;
  constructor(n: number) {
    try {
      if (n < 0) throw new RangeError("negative");
      this.a = n;
    } catch (e) {
      // swallowed on purpose: this is the path that leaves `a` unset
    }
  }
}
console.log("skip-try-body", String(new TryBody(-1).a));
console.log("keep-try-body", String(new TryBody(2).a));

// ...unless the handler stores too.
class TryAndCatch {
  a: number;
  constructor(n: number) {
    try {
      if (n < 0) throw new RangeError("negative");
      this.a = n;
    } catch (e) {
      this.a = 0;
    }
  }
}
console.log("keep-try-and-catch", String(new TryAndCatch(-1).a));

// `finally` runs on every way out of the statement, the early `return`
// included.
class StoringFinally {
  a: number;
  constructor(n: number) {
    try {
      if (n === 3) return;
    } finally {
      this.a = n;
    }
  }
}
console.log("keep-finally-early-return", String(new StoringFinally(3).a));
console.log("keep-finally", String(new StoringFinally(7).a));

// Every arm of the switch stores, `default` included, with an empty arm falling
// through into the next.
class EverySwitchArm {
  a: number;
  constructor(n: number) {
    switch (n) {
      case 1:
      case 2:
        this.a = 12;
        break;
      default:
        this.a = 99;
    }
  }
}
console.log("keep-switch", String(new EverySwitchArm(2).a), String(new EverySwitchArm(5).a));

// Without a `default` the discriminant may match nothing.
class SwitchWithoutDefault {
  a: number;
  constructor(n: number) {
    switch (n) {
      case 1:
        this.a = 1;
        break;
    }
  }
}
console.log("skip-switch-without-default", String(new SwitchWithoutDefault(9).a));
console.log("keep-switch-without-default", String(new SwitchWithoutDefault(1).a));

// An arm that breaks out before storing leaves the field unset.
class SwitchArmBreaks {
  a: number;
  constructor(n: number) {
    switch (n) {
      case 1:
        break;
      default:
        this.a = 99;
    }
  }
}
console.log("skip-switch-arm-breaks", String(new SwitchArmBreaks(1).a));
console.log("keep-switch-arm-breaks", String(new SwitchArmBreaks(2).a));

// `const self = this` stores the same slot.
class ThroughAlias {
  a: number;
  constructor(n: number) {
    const self = this;
    self.a = n;
  }
}
console.log("keep-alias", String(new ThroughAlias(6).a));

// A `return` inside a `try`, and one inside a switch arm, are paths out of the
// constructor and are counted -- the half that has to survive the widening of
// the stores in those same statements.
class ReturnInTry {
  a: number;
  constructor(n: number) {
    try {
      if (n === 3) return;
    } finally {
    }
    this.a = n;
  }
}
console.log("skip-return-in-try", String(new ReturnInTry(3).a));
console.log("keep-return-in-try", String(new ReturnInTry(7).a));

class ReturnInSwitch {
  a: number;
  constructor(n: number) {
    switch (n) {
      case 1:
        return;
    }
    this.a = n;
  }
}
console.log("skip-return-in-switch", String(new ReturnInSwitch(1).a));
console.log("keep-return-in-switch", String(new ReturnInSwitch(2).a));

// A `continue` inside a switch belongs to the enclosing loop, not to the
// switch, so it is not a path out of the constructor.
class ContinueInSwitch {
  a: number;
  constructor(n: number) {
    for (let i = 0; i < n; i++) {
      switch (i) {
        case 1:
          continue;
      }
    }
    this.a = n;
  }
}
console.log("keep-continue-in-switch", String(new ContinueInSwitch(3).a));

// The counter-example that holds the three widenings in place: each of these
// stores on every path, and each would print `NaN` with a typed numeric slot.
class AnyAlias {
  a: number;
  constructor(n: any) {
    const self = this;
    self.a = n;
  }
}
class AnySwitch {
  a: number;
  constructor(n: any) {
    switch (1) {
      case 1:
        this.a = n;
        break;
      default:
        this.a = n;
    }
  }
}
class AnyTry {
  a: number;
  constructor(n: any) {
    try {
      this.a = n;
    } catch (e) {
      this.a = 0;
    }
  }
}
class AnyFinally {
  a: number;
  constructor(n: any) {
    try {
    } finally {
      this.a = n;
    }
  }
}
console.log(
  "any-widened",
  String(new AnyAlias("x").a),
  String(new AnySwitch("x").a),
  String(new AnyTry("x").a),
  String(new AnyFinally("x").a),
);

// A store through a method the constructor calls is *not* followed: `init` can
// be overridden by a subclass, so the body that runs is not the one declared
// here. The field is widened, and `undefined` is what a subclass whose `init`
// stores nothing then reads -- the answer node and Bun give for both.
class ThroughInit {
  a: number;
  constructor(n: number) {
    this.init(n);
  }
  init(n: number) {
    this.a = n;
  }
}
class InitDoesNothing extends ThroughInit {
  init(n: number) {
    // deliberately stores nothing
  }
}
console.log("keep-init-method", String(new ThroughInit(8).a));
console.log("skip-init-overridden", String(new InitDoesNothing(8).a));
