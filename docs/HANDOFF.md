# Handoff — Tier 1 call and dynamic-access work

State of the optimisation series as of `e867eb1d` (2026-12-16), written so the
work can be picked up from a clean machine with no session history.

Read `PLAN.md` for the architecture and `CLAUDE.md` for the rules. This file
only covers what this series did, what is left, and the traps that cost real
time.

## What landed

Each of these is one commit, gated independently. Every speed figure is an A/B
**inside one binary** through a kill switch read once per process — never two
separately built binaries, whose code layout differs enough to invent a result.

| Commit | Change | Measured |
|---|---|---|
| `25c3e3c3` | Shape-keyed typed capture environments (`zun_ilgen/src/env_shape.rs`) | closure creation 4.5–8.6x |
| `96079047` | Prelude cache reaches the prelude; synthetic classes excluded from the class-list test | — |
| `8e43109a` | Tier 0 plain-handle fast path | — |
| `daf3d963` | Indexed fast JIT entry | — |
| `4e05843e` | Local-0 `Object` stamp for `EnvPlan::Typed` | hot closure 3357 → 2960 ms |
| `413fbd68` | A `Function` slot fits exactly or the engine refuses | — |
| `00504692` | Class record known by a typed slot, not a forgeable `__classDesc` | — |
| `d4d2504a` | Numeric fold over provably-numeric `any` (`zun_sema/src/numeric_fold.rs`) | 30x / 33x / 86x |
| `d912f0dc` | Per-rid method facts in the module format (`BodyFacts`) | — |
| `b19e94ef` | Inliner accepts an argument it cannot evaluate twice | 473 → 338 ms |
| `9e5eac04` | Tier 1 lowers `CastClass`; `RaiseCache` | passing cast 6.9x; **failing cast 15–17% slower** |
| `ed342995` | Escape analysis: an object a tiny callee returns is scalarised | 21255 → 11 ms |
| `c4e4df0e` | A call through a known function value is a direct native `call fref` | 7437 → 239 ms, floor 238 ms |
| `94e5c336` | A named read of an `any` field reaches Tier 1 | read 1472 → 348 ms, write 1435 → 457 ms |
| `e867eb1d` | OSR tests hold a method on Tier 0 explicitly instead of tricking the compiler | `zun_vm --lib` 18 failures → 6 |
| `8b2999bd` | A closure whose callee is provably single is called by its own token | 7647 → 135 ms, floor 77 ms |

Conformance moved 321/266 → **324/269**, with `zun_divergent` 21,
`zun_error` 14 and `bun_node_diverge` 20 unchanged throughout.

### Correctness defects fixed along the way

None of these were on the original plan; they were found while gating it.

- `__classDesc` let any object forge a class (`typeof` said "function",
  `=== Pt` was true).
- `packs_into` lied about `Function` values: a closure came back as
  `FunctionHandle { method_rid: 0, environment: 0 }`.
- `link` dropped the `closure_env` header flag, so an `eval`'d closure lost its
  environment.
- A stale prelude cache was masking a failing test. `PRELUDE_CACHE_VERSION`
  fingerprints the prelude **source**, so a compiler-output change without a
  version bump is silently skipped.
- `op_cast_class` was a placeholder that checked nothing.
- `items[i] as Item` was read as `f64`.
- `Err(_) => 0` on two bridge paths returned a silent zero to compiled code and
  parked no fault.

## Stage 1c-S6 in detail — concrete closure type in sema

Landed as `8b2999bd`. The working tree is clean; nothing is left uncommitted.

A prove-or-bail pass (kill switch `ZUN_NO_CONCRETE_CLOSURE`) that gives a
closure local a concrete callee type when every mention of the slot is either
its single `let` or a call it rewrites. That makes ordinary TypeScript closures
reach the native indirect path from `c4e4df0e`.

Measured, three arms in one binary, 2000 × 10 000 iterations:

| arm | ms |
|---|---|
| pass on | 135 |
| `ZUN_NO_CONCRETE_CLOSURE=1` | 7647 |
| pass on, `ZUN_JIT_NO_NATIVE_INDIRECT=1` | 3988 |
| direct-call floor (no closure) | 77 |

The third arm is the point: the concrete token alone is worth about 2x, and the
native lowering supplies the rest.

Sema was not the only blocker. A closure local is typed `Function(DYNAMIC)`,
which ilgen stamps `JitKind::Other`, so `stloc` of the `mkclosure` result was
refused and every closure-making method stayed interpreted even with a concrete
token. The pass therefore spans sema and ilgen.

Deliberately left on the old path: a self-recursive closure, a closure in a
field, array or module-level binding, a call from inside a nested closure, any
bare read of the slot, `f(f(1))`, closures returning void/objects/functions,
arity mismatch, and a `this`-taking function expression.

## What is left

### Stage 1c-S5 — `Function` values at the OSR boundary

**Recommendation: do not build it as framed.** An analysis of the code found
four stacked gates, not one, and no program in `tests/` or `bench/` whose
runtime depends on the stuck shape.

- `osr_closure_environment_rejection` (`zun_codegen/src/eligible.rs:1009`) is
  purely syntactic: any `MakeClosure` anywhere in the body rejects **every**
  loop region of that method. It does not look at the region or at local kinds.
- The gates, in the order they fire: (1) that eligibility refusal; (2) the VM
  kind whitelist in `jit_hook.rs` `build_osr_loop_untraced`, which has no
  `Function` arm; (3) `packs_into` / `fits_one_function_word`, which is false
  for any closure; (4) exit write-back.
- Gate 4 is the dangerous one. `store_osr_locals` writes one word per local and
  `try_loop_osr` overwrites every interpreter local on **every** exit — normal,
  deopt and throw. So even a correct entry would hand Tier 0 a closure stripped
  of its environment after the loop, diverging from Tier 0 with no fault at the
  transfer point. Entry and exit must land together or not at all.
- `tests/osr_local_representation.rs` pins today's behaviour by asserting
  `transfers == 0`. If this is ever built, that assertion must be **replaced by
  a real equivalence check plus a positive transfer count**, not deleted.

The separable, near-zero-risk piece worth doing on its own: narrow the
over-refusal so it fires only when the body has `MakeClosure` **and** either a
`Function`-kind local or a `mkclosure` inside the region. That unlocks a
closure-making method whose closures are never held in a live local — an inline
`xs.map(v => ...)` followed by an unrelated hot loop. Gates 2 and 3 still refuse
anything actually holding a function, so it is sound. The stale comment at
`eligible.rs:1005-1008` should be fixed with it; gate 2 contradicts it.

Before building anything larger, run the probe: one call to a method that both
makes a closure and holds the hot loop, against the same total work split over
many calls. That gap is the entire ceiling. Then scan the corpus with
`ZUN_JIT_TRACE=1` for `a closure environment cannot be re-entered` on a loop
that accounts for real time. If only a purpose-built benchmark shows it, record
a measured refusal and stop. The probe and scan script were prepared but not
run.

### Stage 4 — rest/spread families

Not started. Its value was doubtful from the outset and it may well end in a
measured refusal. Measure before building.

## Open issues filed from this work

- **#217** — `zun build --trim` writes an unloadable module when the program
  contains a closure (`malformed bytecode: file is truncated`). Pre-existing;
  a no-closure control trims and runs fine.
- **#218** — A failed checked cast reports "Cannot access a private member",
  which describes a different error. Message only; control flow is correct.
- **#219** — **A mismatching unbox no longer fails the run.** Passing a bool
  where a number is expected through `any` returns `Void` on Tier 0 instead of
  raising the uncatchable error. Tier 0 is the always-correct reference, so this
  is it accepting what it should refuse. Not bisected; `ZUN_NO_NUMERIC_FOLD`,
  `ZUN_NO_EXTRA_INLINE` and `ZUN_NO_ESCAPE_ANALYSIS` would make a bisect cheap.
  **This is the most serious item in this list.**

A fourth defect is unfiled: a Cranelift relocation panic
(`compiled_blob.rs:142`, `TryFromIntError(PosOverflow)` in `X86PCRel4`) when
running the full `../rts/bench/analytic.ts`. Reported as reproducing 2/2 on an
unmodified binary, but not reproduced independently, so it is recorded here
rather than filed.

## Kill switches

Every optimisation in this series has one, read once per process via
`OnceLock`, so an A/B is two runs of the same build:

```
ZUN_NO_TYPED_ENV_KIND       ZUN_NO_NUMERIC_FOLD      ZUN_NO_EXTRA_INLINE
ZUN_NO_ESCAPE_ANALYSIS      ZUN_JIT_NO_CASTCLASS     ZUN_JIT_NO_NATIVE_INDIRECT
ZUN_NO_DYN_FASTPATH         ZUN_NO_CONCRETE_CLOSURE
```

## Measurement discipline — read before trusting any number

These are the mistakes that actually happened in this series, each costing a
cycle or producing a false green.

- **Compare lists, not counts.** A commit shipped with a Tier 1 coverage
  regression — a closure arrow body went from compiling to declining — while
  every gate was green, because nothing in the gate measured tier coverage. The
  `ZUN_JIT_TRACE` decline list is now part of the gate.
- **The trace says `stays interpreted`.** Grepping for `declin|refus|not
  lowered` matches a couple of lines by accident and makes a decline-list diff
  look clean when nothing was compared. Grep `^\[jit\]` and diff the whole list.
  A successful compile prints nothing.
- **Run the whole `zun_vm --lib` suite.** Twelve OSR failures and the #219
  defect both sat visible in suites that the gate did not run.
- **Compare all four conformance numbers**, not just pass. A fix once moved a
  fixture from divergent to runtime error while the totals stayed put.
- **A changed conformance Total means a missing fixture file**, not a
  regression — usually a tarball built from a stale HEAD.
- **Verify every probe actually ran.** A probe pointing at a path that does not
  exist reports milliseconds and looks like an enormous win. Check the stdout is
  what you expect and the wall time is non-trivial.
- **Make the probe prove correctness, not just speed.** The closure benchmark
  computes the same sum through the closure and through a direct call and prints
  whether they are equal; a fast path calling the wrong callee would show up.
- **`find -newer` passes vacuously.** Confirm a rebuild with a changed
  `md5sum` plus a `zun disasm` probe.
- **Two of the OSR tests were already vacuous.** The compiler monomorphises
  `any`-taking functions, so the program ran `probe$mono$object_number`, not
  `probe`: they asserted a true precondition about a method nobody calls. When
  asserting on a rid, check which rid actually runs.

### Environmental failures — never report these as passing

- `cargo test -p zun_cli --test aot` fails to link (`rust-lld` cannot find
  `-lgcc_s`/`-lc`) on the Colab build VMs. The linker search path is what is
  missing, not the packages.
- The six `ffi::tests` in `zun_vm --lib` fail because they `dlopen` the test
  executable. They fail identically on old trees.

## Architectural drift recorded

- A direct `call fref` (`c4e4df0e`) is **not patchable by an atomic pointer
  swap**, so that call site does not participate in JIT entry redirection the
  way a bridged one does. The guard, not the pointer, is what keeps it correct
  when the callee changes. This is a knowing exception to the invariant in
  `CLAUDE.md`.
- A failing `CastClass` is 15–17% slower than before `9e5eac04`. Shipped
  knowingly; the passing path is 6.9x faster.
