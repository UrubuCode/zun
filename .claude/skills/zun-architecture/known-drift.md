# Known drift from the declared architecture

Audit snapshot: 2026-11-12, with a fix pass the same day. Line numbers move;
re-locate with a search before acting. Mark an entry FIXED (with the commit)
instead of deleting it.

Revisited 2026-12-08 at `78abd232`: the Cranelift section had two entries that
were no longer true, and this file's findings from that session are appended at
the end under "Session 2026-12-08". Everything else in the lists below was
re-checked and still holds.

Conformance at `78abd232`: **150/182 (82.4%)** fixtures pass, with 20 Zun
divergences and 12 Zun runtime errors. That list was byte-identical, fixture by
fixture, across all six commits of the 2026-12-08 session - which is itself a
finding about the suite, recorded at the end of this file.

Conformance (2026-11-12 snapshot): **135/168 (80.4%)** fixtures exit 0 (at
`2d417873`), and the same
135 pass under `ZUN_GC_STRESS=1` with a byte-identical pass set. The 120 -> 135
run of 2026-11-13..15 is summarised in the memory file `zun-conformance-push`;
every commit in it carries a pass-set diff, a stdout diff against a binary
built from its parent, and a stress run.

**Measure proximity, not error counts.** A failing fixture's visible error
count is a *floor*, not a total: these are 80-160 line probe programs with
chains of independent failures, so clearing one root cause advances a fixture
and parks it on the next, unrelated one. Error *messages* mislead too - five
identical "private fields require an instance receiver" lines in
`class-private-brands-and-statics` were three different bugs (static-private
`this`, nested-class receiver, computed key). The useful metric is output
lines produced versus `node`'s:
`z=$(zun run F | wc -l); n=$(node F | wc -l)`. As of `551837f2` the fixtures
closest to passing are `structured-clone` 66%, `error-types-and-subclassing`
62%, `weak-collections-and-refs` 56%, `scoping-functions-and-calls` 41%;
about 40 fixtures are still at 0% because they fail to compile.

It survived lifting the heap-pinning
policy, and the same 120 then passed under `ZUN_GC_STRESS=1` and `=4` as well
(a collection at every allocation, with released memory poisoned), which was
117 *with* the heap pinned. Getting there: the audit fix pass
took 118 (at `ef117cff`) to 120; making the garbage collector actually run cost
13 fixtures and recovered 5 (`e77901ec`); rooting the calling frame across a
native call brought 7 back (`dfb7a142`); pinning the heap during a native call,
re-keying a moved generator's side tables and treating an array field as a
reference slot brought the last 6 back (`020e678b`). Measure with `zun run` per
fixture and a per-fixture timeout: three fixtures used to hang forever, so a
harness without one never finishes.

## Concept-level (decides whether the premise is exercised)

- **PARTLY FIXED - Tiering reach.** Corrected 2026-12-10; two of this entry's
  three claims were stale and had already cost work.
  - **Stale: "about 297x".** `bench/README.md:27-50` records the top-level loop
    being OSR-compiled out of the module entry frame as of 2026-12-01, at about
    **2.4x** the in-function loop (6.5 ns vs 2.7 ns per iteration), not 297x.
  - **Stale: "any dynamic op taints the method".** `eligible.rs:118-126` admits
    `LoadDynamic`, `StoreDynamic`, `LoadFunction` and `CallIndirect`, and any
    `CallBuiltin` the generic builtin bridge can carry. A dynamic op requires
    the JIT-to-interp *bridge*, it does not taint the method. (The module doc at
    `eligible.rs:1-11` said the same two stale things and also claimed "a JIT
    frame never calls back into the interpreter", which the bridge contradicts;
    fixed in the same change.)
  - **Still true:** eligibility is all-or-nothing per method, and whole-method
    eligibility of `<main>` is still refused, so a top-level loop reaches
    Tier 1 only through OSR.
  - **The open residue is the realm-store mirror**, and it is worth far more
    than the 2.4x above. `collect_identifier_words`
    (`crates/zun_sema/src/check/mod.rs:325-352`) scans the **source text** of
    every function span, the prelude's included, so any top-level name that
    appears as an identifier word anywhere gets a mirror on every write
    (`check/expr/assign.rs:32-38`): a `const.str` + `box.any` + `globalSet`
    builtin call beside the plain store. Measured on a 2M-iteration top-level
    loop, release, A/B/A: `let sum` 2046 ms, `let zzq7` 3 ms, `let sum`
    2130 ms. **680x from the variable's name alone.** Re-measured 2026-12-10
    end to end: 1687 / 66 / 1652 ms.
    **The mirror is the whole factor, and it is not an OSR problem.** The new
    `[jit] osr-enter` line shows both loops entering native code via OSR
    (`<main>@0x0045`, `<main>@0x0035`), so the cost is the `box.any` plus a
    `globalSet` host call running *inside* the compiled loop, once per
    iteration. Blaming it on silent OSR declines (as this session first did)
    was a guess the instrument contradicts.
    The reverted
    "drop the mirror for unread bindings" attempt is at `bench/README.md:68-72`;
    the analysis is whole-program, so this is its own stage.
    `ZUN_MIRROR_TRACE=1` now names each mirrored binding at compile time, so
    the next measurement does not need a disassembly to find it.
  - **MOSTLY FIXED 2026-12-12 for numeric bindings: the mirror is kept and made
    cheap, instead of being dropped.** The reverted attempt tried to *remove*
    the mirror, which is the whole-program question. Keeping it and changing
    its storage is not: a top-level `let` initialised from a number literal,
    every assignment to which is syntactically a number
    (`capture_analysis::numeric_source`'s markers, collected by
    `all_assignment_markers`), gets an `f64` static of the synthetic
    `<Module>` type, so the mirror is one `stsfld` instead of `box.any` + a
    `globalSet` host call, and a read inside a function is `ldsfld` instead of
    `globalGet`. The annotated form already did this; only the annotation
    requirement is gone. A binding nothing assigns to folds to its literal
    instead.
    **The "every expression site in the program" claim was false when first
    written, and the measurement beside it is dead.** Three positions the walk
    recognised but did not enter -- a template interpolation (`` `${K = 2}` ``),
    the parameter default of a nested function or arrow expression, and the
    defaults and computed keys of a binding pattern -- plus a top-level
    destructuring rebinding (`var K = 1; var [K] = xs;`), which left no
    `REDECLARED` marker. Each made a read answer the stale literal where node
    answers the written value. All four are closed (the first three by walking,
    the fourth by refusing a name more than one top-level statement declares),
    and the `eval(`/`Function(` gate now refuses both unannotated mechanisms.
    The old before/after (`let sum` 1997 ms -> 470 ms) measured a cost that
    `68d757ee` has since removed: a name merely *appearing* in the prelude no
    longer gets a mirror, so `sum` is not slow on this base to begin with.
    **Re-measured 2026-12-12 against `c1a2899c`, release, three runs each, end
    to end:**
    - `let zzq8 = 0; function show(){return zzq8}` with
      `zzq8 = zzq8 + (i * 3 - 1)` over 2M iterations: **1342 / 1325 / 1323 ms
      before, 155 / 143 / 148 ms after** (~9x). This is the mirror becoming a
      `stsfld`.
    - a fold (`const LIMIT = 1000` read by a hot nested loop, 2M iterations):
      **1583 / 1096 / 1107 ms before, 126 / 124 / 125 ms after** (~9x).
    - `zzq7 = zzq7 + i` (a bare identifier operand) does **not** move:
      1381 / 1356 / 1367 before, 1430 / 1353 / 1341 after, and neither does
      `acc = acc + k` inside a function. `numeric_source` requires *both*
      operands of `+` to be numeric sources, since a string operand would
      concatenate, and a loop counter or parameter is neither a literal, the
      variable itself, nor `array[...]`. **So the reach of this mechanism is
      narrower than "every numeric accumulator": widening it needs the operand's
      type, which is a different proof.**
    - `../rts/bench/analytic.ts`: `machine Math.floor captured`
      1831.05 -> 1220.70 ns, `machine Math.sqrt captured` 1800.54 -> 1174.93,
      `machine mask by captured` 144.96 -> 139.24 (noise), `floor empty loop`
      1.22 -> 1.19, and the `[jit] loop` refused count is 170 before and after.
    Conformance on this base: 215 fixtures, 180 pass / 212 reachable (84.9%),
    17 Zun-divergent, 15 Zun errors, identical fixture by fixture before and
    after.
    **FIXED on the way: a compile-time panic the `<Module>` static could
    already reach.** `check_once` built the `<Module>` class by *moving*
    `module_field_layout` out of the checker, and `emit_specializations`
    (Phase 3b) runs after that and re-checks a candidate's body, where
    `Checker::module_field` indexes that layout -- so the first specialized
    function that touched a field-backed binding panicked with "the len is 0
    but the index is 0". Reachable on `c1a2899c` through the annotated
    spelling (`let count: number = 0;` with `function request(i: any) {
    count++ }`, verified on a built baseline binary), and reached by
    `tests/syntax/bindings-named-like-runtime-functions` once the unannotated
    form admitted `let count = 0`. The layout is cloned now, not taken;
    `a_specialized_function_reaches_a_module_static_field` pins both
    spellings.
  - **STILL OPEN, and it is not the mirror: a module binding read through a
    closure capture.** `../rts/bench/analytic.ts`'s `machine Math.floor
    captured` row only fell 1678 -> 1068 ns (and `Math.sqrt captured`
    1648 -> 1114); re-measured against `c1a2899c` on 2026-12-12 the same rows
    are 1831 -> 1221 and 1801 -> 1175, against `machine Math.floor proven` at
    1.40 ns and `Math.sqrt proven` at 2.12 -- so the gap is still nearly three
    orders of magnitude and the diagnosis below is unchanged. It stays because
    a closure *at module scope* does not read the
    binding through `globalGet` at all -- it captures the entry's local, and a
    captured-and-assigned local is cell-boxed, so each read is
    `ldloc env; lddyn "cell"; unbox.any; lddyn "value"; unbox.any` on a
    `DynamicObject` environment. What the static field removed from that row is
    the *write* mirror, nothing else. `machine mask by captured` (a read-only
    capture) did not move at all: 122 -> 130 ns, against `mask by literal` at
    4.6. The fold cannot reach it either, for the same reason.
    So the next stage for these rows is the capture, not the mirror: a
    module binding that lives in a `<Module>` static needs no cell and no
    capture, since the field *is* the shared storage -- route a closure's reads
    and writes to the field and the chain above becomes `ldsfld` / `stsfld`.
    That is a change to capture analysis, and it is its own stage.
    The `alloc ... escaping` rows do not move either (1281.74 ns before and
    after, to the hundredth): their `KEEP` is `let KEEP: any = null`, and both
    mechanisms admit only `f64` (and `boolean` for the fold). An `Any`-typed
    `<Module>` static would take it and needs no type proof at all; it is
    untried.
  - **The comment that said an unwritten `<Module>` static "reads as
    `undefined` exactly as an unset realm entry did" was wrong, and the two
    tiers disagree about it.** Tier 0 finds nothing in the heap's static table
    and pushes `Value::Void`; Tier 1 reads the slot as the `f64` 0.0. For
    `function probe(): int { return (SEED + 1) as int; }` with `SEED`
    unwritten, Tier 0 answers 0 and Tier 1 answers 1
    (`crates/zun_codegen/tests/equivalence_module_bindings.rs` pins both).
    **Not new and not about module bindings:** a plain
    `class Holder { static seed: number = 2.0 }` read before its initializer
    runs diverges identically, verified 2026-12-12. Node throws a
    ReferenceError and answers neither -- there is no TDZ for a module binding
    read from inside a function, in any of its three storage shapes
    (`crates/zun_vm/tests/module_binding_storage.rs` pins all three).
  - **A closure capture of a module binding does not see a function's write.**
    `let N = 5; function bump(){ N = N+1 } bump();` then reading `N` inside a
    function *expression* at module scope answers 5 where node answers 6,
    because the closure holds the entry's cell while `bump` wrote the shared
    store. Verified 2026-12-12 to behave identically with the realm store and
    with a `<Module>` static, so it predates both; it is the same capture
    problem as the `captured` rows above.
  - **The `globalThis` leak is closed for field-backed bindings.** A binding
    that lives in a `<Module>` static writes no realm entry, so
    `globalThis.K` answers `undefined` as node does, and `delete globalThis.K`
    followed by a read answers the value as node does (a folded binding gets
    the second of those too). The leak remains for every other module binding
    -- see the `module bindings still leak onto globalThis` entry.
- **OPEN - Type erasure.** Generics, unions, interfaces and structural types erase
  to `Any`. The typed fixed-layout world covers simple classes and numeric kinds.
- **NOT DRIFT (recorded so audits stop reporting it) - "Tier 0 does metadata
  lookups per access".** Checked 2026-12-10 by reading the three functions the
  entry named, and the claim does not survive it. `get_field` is
  `self.fields.get(rid).copied().flatten()` over a `Vec<Option<FieldLayout>>`
  built at load (`crates/zun_types/src/lib.rs:251-253`); `resolve_virtual` is
  two `Vec` indexes and a null filter (`:278-289`); and a method's instructions
  are pre-decoded once per body into `(Instruction, size)` pairs plus a dense
  offset→index map (`crates/zun_interp/src/decoded.rs`). That **is** a
  pre-resolved table, which is what the entry asked for. Quickening the token
  into the decoded instruction would remove one array index per access; it is an
  optimisation, not an invariant, and **nobody has profiled it**, so there is no
  evidence it is worth anything. Do not reopen this without a profile.

## Invariant-level

- **PARTLY FIXED - Verifier checks stack height only.** Token *existence* landed
  2026-12-10. `ErrorKind::BadToken { table, rid }` is reported when a token
  operand does not name a live row of a table its opcode allows;
  `Opcode::token_tables()` and `Opcode::allows_null_token()`
  (`crates/zun_il/src/opcode.rs`, beside the master table, pinned against the
  operand kind by `token_tables_agree_with_operand_kind`) say which tables, and
  the module side passes a bounds closure the way `catch_type_exists` is passed
  (`crates/zun_vm/src/verify_module.rs`). Fixtures: `_Valid` / `_Invalid_BadToken`
  per family in `crates/zun_verify/src/tests.rs`, a meta-test that every
  token-bearing opcode rejects a dangling token, and `crates/zun_vm/tests/
  verify_tokens.rs` for the real `verify_module` path.
  **Sanctioned sentinel, allowed by design:** RID 0 on `call.indirect` and
  `call.indirect.rest` is the erased dynamic callee (`zun_ilgen` emits
  `Token::null(MethodDef)` for `DYNAMIC_FUNCTION`/`DYNAMIC_PREDICATE` and
  `Token::null(MemberRef)` for `DYNAMIC_REDUCER`; `resolve_call_effect` gives the
  null form its own arity). It is the only one; every other opcode rejects RID 0.
  **Still open: types.** `StackValueKind` tracking is not implemented, so a
  wrongly *typed* `ldfld` still verifies and the JIT still trusts the compiler
  for that. A typed stack is its own project.
- **OPEN - No redirectable JIT entry.** No atomic entry cell exists in
  `zun_codegen` or `zun_vm/src/jit_hook.rs`; tiering uses `RefCell<HashMap>`
  counters, and compiled-to-compiled calls bind `func_ids` directly, so recompiling
  a callee does not redirect existing callers.
- **OPEN - No codegen boundary trait.** `zun_codegen` uses `zun_gc::Heap`,
  `HeapScope`, `RootArray`, `StackMapRegistry`, `RelocationMap` concretely.
  `CallHook` (`zun_interp/src/hooks.rs`) is the only real boundary trait.
- **OPEN - Second body of opcode knowledge.** The interpreter dispatch and
  `zun_codegen/src/translate/mod.rs` hand-match opcodes (expected: each tier
  implements the op), but `eligible.rs` additionally keeps hand-copied allowlists
  (`opcode_supported`, `try_region_op_allowed`, nine `scalar_*_array_*` /
  `object_array_*` matchers, hard-coded string method names). GOAL.md says
  eligibility is centralized, not an allowlist.
  Re-checked 2026-12-08: still open, and now measured. Updated 2026-12-10:
  **three of the five name lists are gone.** `string_builtin`,
  `collection_builtin` and `date_builtin` were deleted when the generic builtin
  bridge landed (`cf070391`), which is the stage this entry predicted would close
  it. Two survive, both still keyed on the native name string rather than on its
  signature or purity: `allocation_builtin` (`mapNew`/`setNew`, used by the
  region-allocation check) and `math_builtin` (a list of maths names, used as a
  "cannot raise" test). Closing those two is not another deletion: `NativeFn`
  (`zun_natives/src/lib.rs:317-326`) records name, params, ret and imp and has
  **no purity or raises flag**, so the invariant-correct fix is a declared
  property on the table, classified across every native -- where a wrong
  classification costs either lost compilation (safe) or an unsignalled raise
  (not safe). Scope it deliberately; it is not a mechanical sweep. It is
  the single largest reason compiled code falls back: `opcode not lowered:
  CallBuiltin <name>` blocks about 95 loops of `../rts/bench/analytic.ts`,
  across 62 distinct natives with 54 of them at exactly one loop each. The
  generic builtin bridge planned in `ZUN_PLAN.MD` replaces the allowlist with
  one opaque host call, so **that stage closes this entry** - it is an
  invariant fix, not only a performance one. Note the bridge's own
  prerequisite: the result has to be narrowed from `NativeFn.ret`, and
  `NativeTy::Opaque` (384 uses across 16 files) does not say whether the value
  is a boxed dynamic or a raw managed reference.

  **Updated 2026-12-11 (batch 2, case 7a): the last two *builtin-name* lists are
  gone.** `NativeFn` now has an `effects: Effects` field (`can_raise`,
  `allocates`), set on all **660** table rows (the earlier count of 661 counted
  `impl Debug for NativeFn` as a literal), and `allocation_builtin` /
  `math_builtin` were replaced by `allocation_builtin` reading
  `f.effects.allocates` and `builtin_cannot_raise` reading `!f.effects.can_raise`.
  The declared judgement now lives with the native, which is what the entry
  asked for. The two flags are conservative in opposite directions and
  `Effects`' own documentation says which way each default errs: `can_raise`
  defaults to `true` (claiming "cannot raise" wrongly is an unsignalled throw
  inside a `try`), `allocates` defaults to `false` (a wrong mark only loses
  compilation).
  **Nothing was reclassified.** The gate is a machine check, not care: two tests
  in `eligible.rs::invariant_tests` hard-code the old lists as
  `LEGACY_MATH_BUILTINS` (38 names) and `LEGACY_ALLOCATION_BUILTINS`
  (`mapNew`, `setNew`) and assert set equality with what the table declares, in
  both directions, plus that every legacy name still names a live native.
  Reclassifying a native means editing those frozen lists in a commit that
  argues for it.

  **Still open under this entry: seven name-keyed sites in `eligible.rs` and
  the builtin translator, none of which are builtin *effects*.** Recorded here
  so the follow-up is written down rather than rediscovered:

  1. `callvirt_is_non_overridden` (`eligible.rs`, ~`:487-515`) — 24 hard-coded
     String method names.
  2. `pushes_any` (~`:1213`) — `"mapGet" | "arrayIteratorNext"`.
  3. `array_iterator` write check (~`:1173`) — `"arrayIteratorNew"`.
  4. `unbox_any_use_rejection`'s `CallBuiltin` arm (~`:1605`) —
     `"arrayIteratorDone" | "arrayIteratorNext"`.
  5. `translate/builtins.rs:27-70` — `mapClear`/`setClear`, the three
     `arrayIterator*` names, `mapGet`, and the `TYPED_ARRAY_GET_ANY` /
     `NUMBER_TO_INDEX` name sets.
  6. `translate/builtins_table.rs` — `has_specialised_lowering(name)` and
     `HAND_LOWERED_BUILTINS` / `is_hand_lowered(name)`, the name-keyed index of
     which natives have a specialised lowering.
  7. `builtins_table::builtin_desc(name)` itself, which is the name-keyed
     descriptor lookup the above sit on top of.

  (1)-(4) are "which lowering shape does this builtin have", not "what can it
  do", so they want a *lowering* descriptor keyed on the dispatch id, not
  another `Effects` flag. They were explicitly out of scope for case 7a.
- **OPEN - `call.builtin` carries a raw table index.** `CallBuiltin` takes an
  `Imm32` that indexes `zun_natives::MODULES` by position, so a `.zm` depends on
  the order of a Rust table. Mitigation in force: the table is append-only.

## Cranelift rules (CLAUDE.md "Cranelift standards")

- **FIXED - `CallConv::Tail`.** Done 2026-12-10. Managed bodies,
  managed-to-managed calls, the vtable `call_indirect`, OSR bodies and the AOT
  define path all use `crate::MANAGED_CALL_CONV` (`Tail`). The host C convention
  is kept exactly where `CLAUDE.md` says it belongs: entry shims
  (`shim.rs`), a new C-export wrapper for the AOT entry, and every `zun_jit_*`
  thunk import. The old deferral comment said entry points must be callable
  through `extern "C"` pointers, which is true and is why the shims exist -- the
  separation was already in the code, so the reason had stopped blocking.
  **The landmine this uncovered, recorded because it would bite silently:** about
  45 thunk imports derived their signature from
  `self.builder.func.signature.call_conv`, i.e. the *body* being compiled. Those
  would all have become Tail while the Rust functions stayed `extern "C"`. They
  now use `self.module.isa().default_call_conv()`, and a grep for the old pattern
  under `crates/zun_codegen/src` returns **zero**.
  Measured: census 175 loops / 25 methods with identical loop identifier lists,
  conformance 182/150/20/12 identical fixture by fixture, `--lib jit_` 73/0, and
  three new GC tests over register- and stack-passed arguments pass under
  `ZUN_GC_STRESS=1`. Call benchmarks are inside run-to-run spread except
  argument-heavy cases (10 numbers, 10 objects), which improved about 10-13% with
  partly overlapping ranges -- probable, not certain. x64 Tail clobbers all
  registers across a call, so a large win was never expected.
- **NOT DRIFT (was: `use_egraphs` and `enable_alias_analysis` are not set).**
  Re-checked 2026-12-08: neither flag can or should be set. `CLAUDE.md`'s
  Cranelift section states that Cranelift 0.131 has **no** `use_egraphs` flag
  (the e-graph mid-end is unconditional) and that `enable_alias_analysis`
  already defaults to true. `opt_level=speed` is the setting that actually
  matters, and it is set. This entry contradicted the project's own Cranelift
  reference; it is kept only so an audit does not re-report it.
- **FIXED - No cold blocks.** Re-checked 2026-12-08 at `78abd232`:
  `set_cold_block` is called in five files under `crates/zun_codegen/src`, for
  instance `translate/any.rs:418`, `:447` and `:501`. Slow paths are marked.
- **FIXED - `FuncRef` *and* `SigRef` cache.** The `SigRef` half landed
  2026-12-11 (batch 2, case 9). Every one of the 50 `*_fref` helpers is now a
  single `Translator::import(...)` call, so `declare_function` and the
  `Signature` build happen once per (symbol, signature) per function instead of
  once per call site; `declare_function` appears **0 times** under
  `crates/zun_codegen/src/translate/`. Five string helpers that all had
  `(string, string) -> i32` were folded into `string_predicate_fref`, and trim /
  case / reverse into a `string_unary_fref`. `objects.rs`'s hand-rolled
  `null_deref_ref: Option<FuncRef>` field is gone, the cache subsumes it.
  The vtable `SigRef` (`translate/calls.rs`) is now cached per callee method rid
  in `Translator::vtable_sigs`: `FunctionBuilder::import_signature` does **not**
  deduplicate (it is `dfg.signatures.push` with no lookup), so a loop with
  several `callvirt`s to one method previously grew one signature entry per
  site.
  **The trap, addressed rather than avoided:** `import` used to key on the
  symbol **name alone**, so two helpers declaring one symbol with different
  signatures would silently have shared the first one's — a miscompile with no
  diagnostic, and the hazard grows with every helper routed through the cache.
  The key is now the symbol **together with its signature** (`ImportKey` in
  `translate/any.rs`). That restores detection rather than merely hoping: a
  second shape still reaches `Module::declare_function`, which returns
  `ModuleError::IncompatibleSignature` for a re-declaration with a different
  signature (`cranelift-module-0.131/src/module.rs`, `FunctionDeclaration::merge`).
  The cache can now only skip work that would have succeeded. Censused at the
  time: **67** distinct symbols reach `import` (52 as literals at a call site,
  15 more through the three helpers that pick a symbol from a method name).
  Exactly one symbol is asked for from more than one site —
  `zun_jit_string_length`, from three, all with the identical
  `(i64) -> i64` — so **no real collision exists today**.
  Measured invisible, as intended: census 175 loops / 25 methods / 118
  osr-enter / 20 osr-skip with identical sorted identifier lists, conformance
  182/150/20/12 identical fixture by fixture plain and under `ZUN_GC_STRESS=1`,
  `--lib jit_` 73/0, all eight equivalence binaries at their expected counts.
  **Still name-keyed, deliberately left:** `translate/builtins.rs` caches
  builtin helper `FuncId`s in `builtin_ids`, keyed on name alone. It already
  declared once per name before this change, so it is not part of the `SigRef`
  finding, but it carries the same undetectable-mismatch hazard and should get
  the same composite key.
- **(superseded, kept for the record) MOSTLY FIXED - `FuncRef` cache.** Corrected 2026-12-10: the previous two
  counts of this entry were wrong. The cache **exists**: `Translator::func_ref`
  (`translate/any.rs:80-87`) keys on `FuncId` in `self.func_refs` and is what
  every one of the `*_fref` helpers calls on its last line. `declare_func_in_func`
  appears **4 times** in all of `crates/zun_codegen/src`, not once per use. The
  earlier audits counted the `*_fref` *helpers* and concluded there was no cache,
  when the cache is one level below them.
  What is genuinely still open is the **`SigRef` half** that `CLAUDE.md` asks for
  in the same sentence: each helper rebuilds its `Signature` and calls
  `module.declare_function` on every use (idempotent, but a string-keyed module
  lookup plus a signature build per call site). That is a much smaller finding
  than "no cache" and should be stated as itself.
- HOLDS - saturating `fcvt_to_sint_sat`, `declare_value_needs_stack_map` for GC
  references.

## Correctness bugs found by the audit

- **FIXED - JIT `replace` skipped `$`-substitution.** The semantic now lives once
  in `zun_core::string_ops::replace_first`, called by both the thunk and the
  native. Tests in `zun_codegen/tests/equivalence_string_methods.rs` were checked
  against the old code and fail on it.
- **FIXED - JIT `padStart`/`padEnd` with an empty fill** returned a null handle;
  the thunk now goes through `zun_core::string_ops::pad_units` and returns the
  receiver, as Tier 0 does.
- **FIXED (by exclusion) - JIT `repeat` had no `REPEAT_MAX` check / RangeError.**
  A thunk cannot raise one (the exceptional-return channel only exists after
  method calls) and the limit depends on runtime values, so `repeat` was removed
  from JIT eligibility and its dead lowering deleted. It now runs in Tier 0.
  Re-admitting it needs a pending-exception path for string thunks.
- **FIXED - Array arguments were under-rooted.** Four of the five packed-call
  entry points rooted `JitKind::Object` only. There is now one predicate
  (`zun_codegen::any_abi::is_gc_reference`, exhaustive match) and one collector
  (`collect_native_roots`) used by all five. Ground truth: `Object`/`Array` are
  managed addresses; `String` is an index into the append-only `Heap::strings`;
  `Function` is a one-word rid and eligibility refuses function-typed params.
- **FIXED - Regex flag order differed.** `zun_core::ordered_flags` is the only
  place the `dgimsuvy` order is written; `zun_interp::collections::regex_to_string`
  assembles the string form, and all four sites use them.
- **FIXED - Three ToNumber variants disagreed.** `Interp::dyn_to_number` is the
  single ToNumber (now `pub(crate)`, with the array shortcut); `to_number_value`
  forwards to it; the lossy free `collections::to_number` is deleted. Four call
  sites were diverging from JS and are fixed: the `sort` and `toSorted` comparator
  results, `Array.prototype.at`'s index, and `Array.prototype.flat`'s depth.
- **FIXED (incidental) - rid 0 could panic** in the exception-catch base-chain
  walk (`current as usize - 1` on a debug build); the shared function uses
  `checked_sub(1)`.

## New findings from the fix pass

- **FIXED - The interpreter only collected after a typed `newobj`.**
  `self.allocs` was incremented in exactly one opcode arm, so a program that
  allocated only dynamic objects, arrays, strings, maps or promises never
  reached the GC budget and **never collected at all**. The budget now comes
  from `Heap::allocations_since_collection`, counted at the single allocation
  point, so no allocation site can forget to report itself. Measured on a loop
  allocating 900k short-lived dynamic objects: peak RSS 872 MB -> 15.9 MB, and
  it also got faster (2.0s -> 1.7s).
- **FIXED - An evacuating minor collection abandoned the nursery.** It bumped
  `nursery_cursor` to `CHUNK_SLOTS` so the next allocation pushed a fresh
  512 KiB chunk, and nothing ever released or reused the old ones; a
  compaction did not reclaim the nursery either. The nursery is now released
  after each evacuation. The hazard that forced the old behaviour - a
  non-moving full collection promotes survivors *in place*, leaving old
  objects in nursery storage - is handled by evacuating any object whose
  storage is in the nursery, old or young (`address_in` in
  `zun_gc/src/collection.rs`). Behaviour change: a minor collection can now
  move an old object, so a caller must use the rewritten root, not a stale
  `Obj` copy.
- **FIXED - The record table grew with every object ever allocated.** Dead
  young records were dropped from the address-preserving free list and never
  came back. They now go to `free_records`, which hands the index out again
  with a freshly allocated address (`Heap::release_record_storage`).
- **FIXED - Latent rooting and relocation bugs the live GC exposed.** None of
  these could fire while collections never happened; all nine are the same
  mistake, a managed value the collector cannot see:
  1. `DynamicObject::rewrite_object_references` rewrote properties and the
     prototype but not the `FunctionHandle`s in `string_functions`,
     `accessor_get/set`, `symbol_functions` and `symbol_getters`. Their closure
     environments were *traced* and so survived, at an address the handle no
     longer pointed at - which is every closure stored in a container
     (`arr.push(() => i)`, `o.f = () => i`). The trace and the rewrite now go
     through one `function_handles()` / `function_handles_mut()` pair so a new
     function-valued map cannot update only one of them.
  2. `function_expando_bag` keyed its bag on the environment's raw address, so
     a recycled address aliased a dead closure's properties onto a new one and
     a moved environment lost its bag. It keys on the identity hash now.
  3. The mark phase never traced a typed array's or DataView's ArrayBuffer
     (the edge is a raw header address, like an iterator's source), so a
     buffer referenced only by its view was swept while the view was alive.
  4. `class_symbol_methods` and `class_field_defaults` were neither rooted nor
     rewritten; they now go through the decorator side-table pair.
  5. A frame in transit (`suspended`, `resume_frame`) and a `yielded` value
     were not rooted - nothing else references them between a generator's
     yield and the boundary that takes it.
  6. (`dfb7a142`, issue #67) The **calling** frame was dropped from the root
     chain whenever a native re-entered a managed callee: a native has no
     `RootLink` to thread and passed `parent: None`. The interpreter publishes
     the activation in `Interp::native_link` for the duration of the call and
     `Interp::call` / `Interp::dispatch` resolve `None` against it, so the fix
     is two points rather than the dozen native call sites. The same commit
     publishes the native's argument vector as the innermost activation -
     `pop_n` takes the arguments off the interpreter stack, so until then
     nothing rooted a callback's captured environment while the native ran.
  7. (`020e678b`, **lifted again**) A **native frame pinned the heap**, because
     native code keeps managed references in ordinary Rust locals - the
     callback a builtin pulled out of its arguments before looping, the
     receiver it resolved once - and nothing could find or rewrite those. The
     policy and `roots::collect_young_non_moving` are gone now that natives
     have a handle API (`zun_gc::Rooted` + `root!`); see the new entry below
     for what that cost and what is left.
  8. (`020e678b`) `generator_states` and `generator_frames` were the only
     address-keyed side tables the relocation pass did not **re-key**, so a
     moved generator stopped being a generator: `generator_state` answered
     `None` and the iterator protocol could not find `next`.
  9. (`020e678b`) `TypeSystem::reference_slots` filtered on `JitKind::Object`
     alone, so an **array-typed field** was never traced from its owner and
     never write-barriered. `JitKind::Array` holds a managed address in the
     slot exactly as `Object` does.

  Also: the finalizer and registry callbacks were rewritten with
  `FunctionHandle::new`, which drops the bound discriminant; they use
  `relocate_environment` now.
- **CLOSED - the GC regression is gone.** Thirteen fixtures regressed at
  `e77901ec` when the collector started running; `dfb7a142` and `020e678b`
  brought all thirteen back, to the same pass set as before. Kept here because
  the hunt is the reusable part: every cause was a managed value the mark phase
  or the relocation pass did not know about - an interpreter-owned table, a
  side table's *key*, a frame in transit, a native call's argument vector, the
  calling frame itself, a field kind missing from the reference-slot list, or a
  reference held in a native's Rust local that nothing can rewrite (hence the
  pinning policy, below).

  Two things make these bugs hard to see, and both are worth knowing before
  chasing the next one:

  - **A reproducer has to reach a safepoint.** The interpreter polls the GC
    budget at `newobj` and at loop backedges only, so a callee that builds
    dynamic objects never triggers a collection and the bug stays hidden. The
    callee has to allocate a *typed* instance. This is why the reproducers in
    issues #55 and #67 stopped failing on their own.
  - **A reproducer has to put the only reference where the collector cannot
    see it.** A module-level `const` is rooted by the realm store
    independently, so it never shows a frame-rooting bug; the value has to live
    in a *function's* locals.

  ```ts
  class Rec { a: number = 1; }
  function work(): string {
    const src: any[] = [1, 2, 3, 4, 5, 6, 7, 8];
    let hits = 0;
    for (let r = 0; r < 400; r++) {
      src.forEach((v: any) => { const o = new Rec(); hits += o.a; });
    }
    return "hits=" + String(hits);
  }
  console.log(work());
  ```

  The recipe that located most of them in a few minutes each: run the fixture,
  note the last line it printed, find that line in the fixture, wrap the
  *following* statement in `try { ... } catch (e: any) { console.log(e.name +
  ": " + e.message) }` (the thrown message names the broken operation), then
  cut the fixture down around it.
- **FIXED - `NativeRootScope` is deleted.** It registered `roots.as_ptr()` from
  a non-`mut` local and the collector wrote through `ptr as *mut Obj`:
  undefined behaviour the compiler acted on, so a re-read of `roots[i]` could
  answer the pre-collection address out of a register (`generator_return` did;
  `decorators.rs` and `json.rs` carried `read_volatile` workarounds). Replaced
  by two shapes, neither needing `unsafe`: `zun_gc::Rooted<T>` + `root!` for a
  single reference (carriers `Obj`, `FunctionHandle`, `Option<T>`), and
  `zun_gc::RootArray` for a run of them, owned by the registry and addressed by
  index, which is what `JSON.stringify` (two slots per nesting level, read back
  after every `toJSON`) and the JIT entry points (packed arguments, kept alive
  only) need. **Ground truth for the next author: allocation never collects in
  this engine** - the budget is polled only in the dispatch loop, at `newobj`
  and loop backedges (`Interp::poll_gc`), and from `zun_rt_alloc` on the JIT's
  allocation slow path. A native that only allocates cannot move anything; one
  that re-enters managed code can.
- **FIXED (`551837f2`) - the interpreter caller is now rewritten across a JIT
  bridge call.** `runner.rs` registered the caller's frame roots as a
  `RootArray`, which kept them alive, but what is registered is a *copy* of the
  addresses, so nothing wrote the relocated addresses back into the caller's
  `args` or its parent chain. `Interp::dispatch` now restores the frame from the
  registry after the call returns, through `RootLink::restore_roots` (the
  counterpart of `append_roots`), with `roots::managed_address` as the single
  definition of what counts as a frame root.
  Found from a four-line program that lost a *caught* exception under
  `ZUN_GC_STRESS=1`: `console.log` is JIT-compiled and reaches `emit` through
  `jit_bridge::bridge_call`, which builds a nested `Interp` with no caller link;
  the collection taken there left `main`'s `for...of` iterator stale, so the
  iterator-done check at the loop head - which sits *outside* the `try` - raised
  a TypeError nothing could catch. The thrown error was never the problem.
  Still open, one level down: a collection from `zun_rt_alloc` directly in JIT
  code evacuates without rewriting the interpreter caller chain (a different
  path, untested), a nested bridge `Interp` that evacuates leaves the outer
  `Interp`'s address-keyed side tables stale, and a JIT frame's own references
  depend on `declare_value_needs_stack_map` coverage.
- **FIXED (`551837f2`) - a full compacting collection reported no guards at
  all.** `collect_and_compact_current` (`zun_interp/src/roots.rs`) never called
  `zun_gc::append_native_roots`, unlike every sibling collector. An object held
  only by a `Rooted` or `RootArray` guard was therefore swept in that path, and
  the compaction then rewrote registry slots that no longer named a live object
  - so every guard added by the preceding rooting series was silently ignored
  there. A nested bridge interpreter reaches this path on every eighth
  collection, which is what made the first regression test flaky rather than
  failing outright. Worth remembering as a shape: a root registry is only as
  good as the collectors that remember to ask it.
- **OPEN - the collector's root-slice API has the same unsound cast.**
  `Heap::collect` and friends take `&[Obj]` and rewrite it through
  `roots.as_ptr() as *mut Obj` (`zun_gc/src/collection.rs`). Less dangerous in
  practice than the native scopes were, because callers pass a `Vec`'s heap
  buffer rather than a stack local, but it is the same shape: it should take
  `&mut [Obj]`.
- **OPEN - a `Value`/`Any` local held across a safepoint is still unprotected.**
  `Rooted` holds one managed address word, so it covers `Obj` and
  `FunctionHandle` but not an `Any` that happens to box an object (a bigint, a
  boxed instance). Known instances: `generator_return` passes `value` to
  `make_iter_result` after `resume_suspended`; `typed_dyn.rs` holds `kept:
  Vec<Value>` and `acc` across callbacks; `generatorIteratorNext` leaves
  `state.pending_return` in a state that is out of the table, and therefore
  untraced, while the body runs; `iter_step` returns a `Value` read after calls
  that can collect. Where a fixture forced the issue the workaround is a rooted
  one-slot array as a holder (`arrayFilter`, `arrayFind`, `arrayGroup`,
  `objectGroupBy`) - correct, but a side table standing in for a type that
  should carry itself. The real fix is the `Trace` trait sketched in
  `docs/design/gc-native-roots.md`, with one impl for `Value`.
  Note: the four-line lost-exception reproducer that led to `551837f2` was
  *not* an instance of this, despite looking like one. Don't assume a
  stress-only failure is the `Value`/`Any` gap until the collecting frame is
  identified.
- **FIXED (`3ebbf3fb`) - a natively thrown error read uninitialised heap.**
  `make_error_value` (`zun_interp/src/native_error.rs`) allocated an Error with
  its full field count but wrote only three of the five slots, leaving
  `nameOverride` and the trailing flag as whatever the allocator left behind.
  So `.name` answered garbage - a JSON TypeError reported itself as
  `"Iterator"` - on **every** error raised through `throw_native!`. All five
  slots are initialised now, matching `new_error_object`. Worth a look for the
  same shape elsewhere: `heap.alloc(rid, field_count)` followed by a shorter
  value list is silent and compiles.
- **OPEN - opcode arms that reach user code without publishing the frame.** The
  four dynamic ops now publish the activation before running a getter, setter
  or `valueOf`, and `async_start` reached from `Call` publishes the caller. The
  other arms that can reach user code the same way (`ToPrimitive` from
  arithmetic, for one) have not been audited.
- **OPEN (guarded, not repaired) - the core runtime type ids alias the `TypeDef`
  rid space.** `CoreTypeId::Promise` is 6, `BigInt` is 7, and so on, and those
  are also valid `TypeDef` rids, so an object allocated with a core id answers
  `type_rid()` with a number that names an unrelated class. A promise is
  allocated with **no fields at all**, so every name-based lookup keyed on the
  object's own rid resolved the fields, accessors and methods of whatever class
  is `TypeDef` 6 - in the prelude, an Error-family class - and then read or
  wrote a field slot the promise does not own. `String(promise)` answered
  `name + ": " + message` out of a neighbouring object's bytes; under
  `ZUN_GC_STRESS`, where released memory is poisoned, the bytes were
  `0xDEADBEEF` and the string table panicked (this was the last stress-only
  fixture failure, `classes-errors/runtime-error-sites`).
  `Interp::type_rid_describes_object` now gates those lookups: a real instance
  is allocated with exactly its type's declared field count, so a core id whose
  count disagrees is an alias rather than an instance, and the field read and
  write are additionally bounded by `Heap::field_count`. That is a guard, not a
  repair - `promise instanceof Error` still answers `true`, and any new lookup
  keyed on `object.type_rid()` is wrong again by default. The repair is to stop
  overloading the rid space: a tag bit, or a runtime-kind field in the object
  header beside the type rid.
- **OPEN - a `JSON.stringify` replacer can fail to resolve its own call.** Found
  while probing the rooting work; **not** a rooting bug, because it fails
  identically with and without `ZUN_GC_STRESS`. This exact program dies with
  `runtime error: call did not resolve to a method at <main>`, pointing at the
  `JSON.stringify` call:

  ```ts
  class Rec { a: number = 1; }
  function churn(): number { let n = 0; for (let i = 0; i < 40; i++) { const o = new Rec(); n += o.a; } return n; }
  const deep: any = { l1: { l2: { l3: { l4: { l5: [1, 2, { l6: "x" }] } } } }, tail: [3, 4] };
  console.log("A=" + JSON.stringify(deep, function (k: any, v: any) { churn(); return v; }));
  ```

  It needs the whole combination: every smaller variant passes - four levels of
  nesting without an array, an array without the nesting, the allocating callee
  without either, and each pair of the three. A `toJSON` hook doing the same
  allocation at four nesting depths works fine. Likely the same family as the
  closure-conversion and top-level-dispatch entries above, since the failing
  thing is resolving a call from inside a top-level function expression.
- **OPEN - The interned-string table is never reclaimed.** `Heap::intern_string`
  pushes onto a `Vec<ZStr>` and `zun_gc/src/collection.rs` never touches
  `strings`. Measured: ~108 bytes per interned string, linear and unbounded
  (900k strings boxed into `any` = 111 MB peak, flat in everything else after
  the fixes above). This is also why `JitKind::String` needs no rooting.
  Reclaiming it is a design decision, not a patch, because a stale handle
  silently reads a *different* string rather than crashing. Every handle
  source would have to be traced: `Any::string` payloads in the ten heap side
  tables, `FIELD_STRING` slots of frozen layouts (which needs a
  `string_slots(type_rid)` query beside `reference_slots`), string-tagged
  `Any`s in interpreter frames, and handles held in JIT registers and native
  locals - which stack maps do not describe, since they track addresses. The
  two candidate designs are (a) a mark/free-list pass over the table, gated on
  a safepoint with no active native frame, plus the metadata above, or (b)
  strings become ordinary GC objects, which `zun_core/src/zstr.rs` already
  anticipates ("a GC-handle string") and which gets all the existing tracing
  and rooting for free.
- **OPEN - `compare` orders by UTF-8 bytes, not UTF-16 code units**, in BOTH
  tiers (`zun_codegen/src/thunks/string.rs`, `zun_natives/src/string.rs`). Not a
  tier divergence; a probable conformance bug. Unchecked against Node.
- **OPEN - `substring` and the pad thunks return handle 0 for a negative
  argument** where the Tier 0 native returns an error. The typed surface uses
  `u64`, so negatives should not reach either path; latent.
- **OPEN - `toInt`/`toFloat` thunks return 0/NaN on a parse error** where the
  native returns an error.
- **OPEN - `toLowerCase`/`toUpperCase`/`contains`/`startsWith`/`endsWith`**
  duplicate rather than share between tiers. They agree today.
- **OPEN - `flat(undefined)` uses depth 0**, Node uses 1. Sema defaults a missing
  argument to `1.0`, so only the dynamic path is affected.
- **OPEN - `re.toString()` on an `any`-typed regex throws** in the
  `zun_interp` unit-test harness. Unknown whether this is a harness limit or a
  real gap.
- **OPEN - `int_recursion` in `zun_codegen/tests/equivalence_string_methods.rs`
  overflows its stack**, aborting the whole test binary. Verified pre-existing by
  stashing every change and re-running. The test pins `.stack_size(8 MiB)`
  explicitly, overriding the project's 32 MiB `RUST_MIN_STACK`, and `sumTo(100)`
  no longer fits. Raise the pinned size or shrink the debug-build frame.
- **OPEN - `JitKind::Function`'s doc comment in `zun_il/src/num.rs` says "two
  words"**; the implementation uses one (a rid). Stale comment.
- **OPEN - `call_entry`'s return match in `zun_codegen/src/lib.rs` has no `Array`
  arm** and returns `Ineligible` for it.

## Behaviour changes to be aware of

- `Jit::call_packed_with_any_args` used to skip an invalid `Any` tag silently and
  run the native code with the malformed carrier; it now returns
  `JitError::InvalidAnyTag`, matching `call_packed_any`.
- `string.repeat` is no longer JIT-compiled (see above).
- The interpreter now actually collects in programs that allocate only
  dynamic objects, so code paths whose rooting was never exercised are
  exercised for the first time. A missing root shows up as a use-after-free,
  not as a leak.
- An evacuating minor collection can move an *old* object (one a full
  collection promoted in place). Read the rewritten root after
  `collect_young_evacuating`; a stale `Obj` copy taken before the call points
  at released storage.

## Dead code

- **KEEP - `zun_codegen/src/fn_abi.rs`** is unreferenced but deliberately staged;
  `docs/design/jit-closure-carrier.md` is the plan and the closure-carrier change
  must consume it. Its header already says so. Do not delete it.
- **FIXED - `eligible.rs::methods_that_may_throw`** is deleted; it was superseded
  when the bridge's uniform exceptional-return channel landed and eligibility
  stopped gating on `!may_throw`.

## Duplication closed in the fix pass

These now have exactly one implementation; reuse them rather than re-deriving:

- Exception-catch base-chain walk: `zun_module::type_is_caught` (new
  `crates/zun_module/src/catch.rs`), used by both `zun_vm/src/jit_bridge.rs` and
  `zun_codegen/src/eligible.rs`. It has the cyclic-hierarchy test neither copy
  had.
- String search / pad / substring / count / replace: `zun_core::string_ops` and
  `zun_core::replace_first`.
- Regex flag ordering: `zun_core::ordered_flags`.
- ToNumber: `Interp::dyn_to_number`.
- `Value` to `zun_gc::Obj`: `zun_interp::collections::object` (`pub(crate)`). Six
  copies deleted, each removing an `unsafe` cast. About 27 call sites still
  open-code `.map(|address| unsafe { Obj::from_addr(..) })` on an `Any` rather
  than a `Value`, so they need a different helper; converting them is open work.
- The "requires an interpreter heap" native stubs: the `unavailable_stub!` macro
  in `zun_natives/src/lib.rs` (a macro because `Imp` is a bare `fn` pointer, so a
  capturing closure cannot coerce to it).

## Organization

- **OPEN - No lint/test CI.** `.github/workflows/` runs only the conformance
  comparison; nothing runs `cargo fmt --check`, `cargo clippy` or `cargo test`.
- **OPEN - External dependency versions are partly per-crate** (oxc, `zstd`,
  `libloading`, `icu`, `jiff`, `getrandom`, `memchr`).
- **OPEN - Crate roots carry logic.** `zun_codegen/src/lib.rs` (one ~1500-line
  `impl Jit`), `zun_interp/src/lib.rs` (dispatch loop), `zun_compiler/src/lib.rs`,
  `zun_natives/src/lib.rs`, `zun_gc/src/lib.rs`, plus
  `zun_interp/src/property_ops.rs` (~2400 lines).

## New findings from the conformance push (2026-11-13, `56ee7980`..`551837f2`)

Six subsystems landed; conformance moved 120 -> 121. The gap between those two
numbers is the lesson: see "Measure proximity, not error counts" in the header.

### Engine panics from ordinary user code (both FIXED)
A user program must never be able to panic the Rust process. Two paths could:

- **FIXED (`7003b4d4`) - a nullish dynamic store.** `function g(x: any) { x.v = 1 }`
  called with `undefined` panicked in `Value::as_object` (`value.rs`) instead of
  throwing. It now raises `TypeError: Cannot set properties of undefined`,
  matching the read side. The guard lives in an `#[inline(never)]` helper
  because `op_store_dynamic` is `#[inline(always)]` into the dispatch loop -
  keep it that way, or the hot frame grows and `zun_codegen`'s recursion
  equivalence tests overflow their 8 MB stack.
- **FIXED (`56ee7980`, `7003b4d4`) - `new` on a declared `function F(this: any)`.**
  The receiver was dropped, `this` lowered to `undefined`, and constructing it
  panicked. See the declared-receiver entry below.

### Silent wrong answers (all FIXED) - the failure mode to fear here
Three paths produced plausible but wrong output rather than an error, and the
168-fixture suite stayed green over all of them, because no fixture covers
them. They were caught only by probing the "known limits" an implementer
reported, against `node`, by hand.

- **FIXED (`7003b4d4`) - `f(...xs)` dropped an argument.** With a hidden
  receiver in the signature, `function f(this: any, ...r)` let the receiver eat
  `xs[0]`: `n=2 sum=5` for a three-element spread. `call_sugar.rs`.
- **FIXED (`7003b4d4`) - `g(...ys)` onto fixed parameters** answered
  `5,undefined` instead of `4,5`. `spread_optional.rs`.
- **FIXED (`3ebbf3fb`) - a natively thrown error's `.name`** - see the
  uninitialised-heap entry above.

**Process note.** When a subagent reports a "known limit", test it against
`node` before accepting it: two of the three above were reported as
pre-existing limits and were in fact regressions introduced by the same change.
A green suite is not evidence here.

### Still open, with reproducers
- **OPEN - a namespace object assigned to a dynamic local loses its members.**
  ```ts
  const M: any = Math;
  Math.max(1, 2)   // 2
  M.max(1, 2)      // throws "max is not a function"
  M.PI             // undefined (node: 3.14159...)
  ```
  `JSON` in the same position works, so it is not all namespaces. This is what
  parks `misc-platform/globalthis-namespaces-and-tags` at 8% - it opens with
  `const g: any = globalThis`. Note for whoever picks this up: it was first
  reported to this session as a *GC* bug ("an object held in a module-level
  `const` dies after heavy allocation"), and it is not - it fails on the first
  iteration with no collection at all.
- **OPEN - `===` between two BigInts reached through `any` compares addresses.**
  `const c: any = 255n, d: any = 255n; c === d` is `false`, and so are
  `Object.is` and `[c].includes(d)`. `same_value` in
  `zun_interp/src/collections/mod.rs` compares `(Object, Object)` by `addr()`
  and needs a bigint value comparison.
- **OPEN - a computed-key *static* method is never installed on the class.**
  `Object.getOwnPropertyNames(C)` lists only `length,name,prototype`. The
  instance case is fixed (`00406f3d`); the static `defineProperty` target is the
  bare class identifier and apparently does not reach the class object.
- **OPEN - primitive wrappers have no prototype-chain linkage.** A BigInt
  instance's dynamic prototype does not reach `BigInt.prototype`, so a hook
  installed there is invisible to a chain walk. `3ebbf3fb` worked around this
  for `toJSON` by naming `BigInt` in the serializer's prototype-name lookup
  (beside `Map` and `Set`) and by resolving dynamic member calls through
  `builtin_prototype_by_name`. The general fix is real linkage.
- **OPEN - `Object.*` statics are not readable as values.** `typeof
  Object.defineProperties` is `undefined`, which parks
  `object-meta/object-statics-tostring-hasown` at 1% right after it starts
  compiling.
- **OPEN - accessor properties on built-in prototypes.** `6f201f27` installs
  method *values* but no getters: `RegExp.prototype.flags`/`source` and
  `Symbol.prototype.description` are still missing, as are the
  `toLocaleString` family, the String HTML methods and FinalizationRegistry
  `register`/`unregister`.
- **OPEN - `WeakMap` and `WeakSet` share one store**, so
  `WeakMap.prototype.get.call(aWeakSet, k)` is not rejected as a brand error.
- **OPEN - strict arity on declared functions.** `e(1, 2, 3, 4)` and `e(1)` on
  a two-parameter declaration are compile errors where `node` pads with
  `undefined`; a spread through `.call` reports "spread arguments are not
  lowered yet". Both pre-date the receiver work and apply equally to functions
  with no `this`.

## The 120 -> 135 conformance run (2026-11-13..15)

Eighteen subsystems, `56ee7980`..`2d417873`. Full per-commit detail is in the
git log; what belongs here is what the run *taught*, and what it left open.

### Verification that actually catches damage
Pass/fail hides silent output changes, and a dozen changes in this run passed
all 168 fixtures while producing plausible-but-wrong output. Three checks per
commit became the standard, and every one of them caught something:
1. a fixture **pass-set diff**, never just the count;
2. stdout of all 168 fixtures diffed against a binary built from the parent
   commit in a temporary worktree, with mismatches against node counted
   **symmetrically** (`diff | grep -c '^[<>]'`);
3. the suite under `ZUN_GC_STRESS=1`.

Two traps in that process, both hit for real:
- A one-directional mismatch count makes an **empty** output score best, so a
  fixture that prints nothing looks perfect. It produced a report of "43
  fixtures regressing" when four had improved.
- Removing the comparison worktree before the comparison finishes makes every
  baseline run read empty, with the same effect. Keep it until the last
  measurement.

### The shape to fear: lists but does not behave
Not a crash — a plausible wrong answer no fixture covers. Instances found:
`new Error(0 as any).message` answered `"Math"` (a misread slot);
`new Object(5)` answered the `Object` constructor itself; `fn.prototype`
returned a *fresh empty object on every read*, so `F.prototype.x = …` was
silently lost; `f(...xs)` dropped an argument when a hidden receiver was
added; a natively thrown error read uninitialised heap for its `name`;
installing names on `Object.prototype` made them list while calling them
threw. **Prove both directions — reflection and behaviour — against node, and
treat a subagent's "pre-existing limit" as a claim to test, not a fact.**

### Engine panics closed (user code must never panic the process)
- a nullish dynamic store (`x.v = 1` with `x` undefined);
- `new` on a declared `function F(this: any)`;
- a typed class instance used as an iterator in native `for...of`/spread;
- `Object.setPrototypeOf(7, Number.prototype)`.

### Still open, with reproducers
- **CLOSED in `6b08da32` - output that varies with the GC budget**, and with
  it the `async function*` that silently stopped under stress. Two separate
  bugs, both worth remembering as shapes. (a) The `method_contains_yield`
  branch of the CallIndirect arm built no `RootLink` and published no native
  link, so the caller's frame was neither rooted nor rewritten across
  `create_generator` -> the prelude's `__zunMakeAsyncGen`, which can collect.
  A caller local went stale and the next `arraypush` raised `BadToken`, which
  surfaced as *missing output* rather than as an error. (b) `pid_by_obj`, the
  promise-to-scheduler bridge, is keyed by heap address with nothing rooting
  its keys: a dead entry let a later promise at the reused address inherit an
  already-settled scheduler id, and the moving-collection rewrite re-inserted
  in hash order, so a dead unmoved key could overwrite a live promise that had
  just moved onto that address. The value now carries an identity hash that
  every lookup validates. **The collector was discarding correct output, not
  producing wrong answers:** the three affected fixtures went from 28, 9 and 2
  symmetric mismatches against node to **zero**. 167 of 168 fixtures are now
  byte-identical at budgets 0, 1, 4 and 16. Caveat recorded: the two fixes
  were not attributed individually to the `rt_ag*` reproducers.
- **OPEN - `WeakMap` entries keyed by unregistered Symbols are lost while the
  keys are still live.** The one fixture still varying with the collection
  budget: `collections/weak-collections-and-brand-metadata` line 34 reads
  `dup_symbols=first:second` normally, `undefined:undefined` at
  `ZUN_GC_STRESS=1` and `undefined:second` at `=16`, from
  `new WeakMap([[dupA,"first"],[dupB,"second"]])`. `crates/zun_gc/src/weak.rs`
  keys weak tables by object address, which a Symbol key does not fit. Exits 0
  and still passes, so only the budget sweep catches it. Highest-value GC lead
  remaining.
- **OPEN - `.call`/`.apply` had shifted a free function's arguments since
  `5b75749a` (2026-11-11), fixed in `4ae8a539`.** Worth remembering as a
  method lesson rather than a live bug: it was reported as a regression from
  this run's prototype-method work, and a `git bisect run` with a real build
  per step proved it four days older. The culprit clause tested
  `types.virtual_slot(method_rid).is_some()`, which is true for free
  functions too; the right question is "owned by a class and non-static",
  which `method_rid_is_instance_method` now answers. No fixture covered it —
  a regression test was added with the fix.
- **OPEN - not globals at all:** `Blob`, `Request`, `File`, `MessageChannel`,
  `MessagePort` (block `platform-classes` at 59/151), and
  `queueMicrotask`/`setTimeout`/`Intl`, which live in `zun-node` and need an
  event loop (block `globalthis` at 24/160).
- **OPEN - `Function` is a global but not callable through it**, and lacks
  `name`/`length`/`prototype` identity.
- **OPEN - a static class symbol method** (`class D { static
  [Symbol.hasInstance]() {} }`) is not an own property of the class value;
  they live in `class_symbol_methods` and need a class-constructor
  own-property model.
- **OPEN - an arrow function is still constructible via `new`**: the runtime
  function metadata carries no constructibility flag.
- **OPEN - `structuredClone` keeps a class instance typed** where node gives a
  plain object (`serialize`/`deserialize` keep types deliberately, so this
  needs a flatten mode), and array expandos are not cloned.
- **OPEN - an own method installed on a dynamic object or array is ignored,
  and `delete` does not remove it.** The widest-reaching gap found in the
  135 -> 138 step, and a textbook "lists but does not behave": for
  `const b: any = [1,2]; b.join = () => "OWNJOIN"`, `hasOwnProperty("join")`
  answers `true` while `b.join()` still runs the built-in and answers
  `"1,2"`; after `delete b.join`, `hasOwnProperty` *stays* `true`. The same
  holds for `toString` on an array and, more surprisingly, for a plain
  object over a prototype: `p = Object.create(o); p.m = () => "own"` calls
  `o.m` instead. Only members whose dispatch explicitly consults
  `dynamic_get_function` first (today `toLocaleString`) honour the override,
  which is why `toLocaleString` behaves and then resists `delete`. The three
  lines above are the whole reproducer. Identical on `2e976e59`, so it is not a regression
  from that step; it blocks own-override lines in `array-join-tostring-and-
  generic` and most of `obfuscated/*`.
- **OPEN - an uncaught thrown object prints a heap address, not its message.**
  `throw new TypeError("boom")` reports
  `runtime error: unhandled exception: Object(Obj(0x28be372fcf0))`; only a
  thrown *string* renders. This blinds every diagnosis of a fixture that dies
  at run time, which is most of the remaining thirty, so it is worth fixing
  before more conformance work. `errors::thrown_text` already tries and its
  comment blames the heap scope being gone at print time, but a time-boxed
  attempt (reverted, not committed) ruled that out and narrowed it:
  - Hooking `ExecutionOutcome::Thrown` in `runner.rs` does **not** help: the
    CLI escapes through `interp.call(...)` -> `interp.annotate_error(error)`
    in `run_method_with`, not through `resume`.
  - Hooking `annotate_error` in `state.rs` and rendering there -- including
    walking the `SourceFrame` chain for a wrapped `Thrown`, and reading
    `name`/`message` as **typed fields** via `instance_field_map` +
    `load_field` rather than through the GC error table or a dynamic property
    -- still printed the address. So either `annotate_error` is not on the
    escaping path either, or the field read fails for a prelude `Error`
    subclass. The next attempt should instrument first and find the real
    escape boundary before writing any rendering code.
  - Rendering must not call a `get_name` accessor: it runs while an exception
    is already unwinding and managed code could throw again.

### After the 138-mark cluster work (`c07a0cea`)
- **OPEN - an unbound class method used as a callback shifts its arguments.**
  `class R { describe(x) { return "d:" + x } }` then
  `["-3"].map(inst.describe)` answers `d:0` where node answers `d:-3`: the
  element is consumed as the receiver and the *index* arrives as `x`. This is
  the receiver-insertion shape of `4ae8a539` and `c07a0cea` a third time, now
  on the array-callback path rather than `call`/`apply`/`bind`. A subagent
  reported this as a panic at `value.rs:226`; the panic did not reproduce, the
  wrong answer did, which is the worse of the two. **Whenever a receiver gate
  is touched, probe the callback paths too** -- `map`, `filter`, `forEach`,
  `sort` -- not only the explicit `call`/`apply` forms.
- **OPEN - own function properties are dropped by the object statics.**
  `Object.values`, `entries`, `assign` and object spread lose a function-valued
  own property on a plain object; on an array, `assign` and spread also lose
  the indices. `c07a0cea` fixed the *dispatch* side of own methods
  (`arr.join = f` is now called, listed by `Object.keys`/`for...in`/`in`, and
  deletable), so this is the remaining half of that family.
- **OPEN - a few own-method sites still bypass the override:** `hasOwnProperty`
  assigned on an object (sema lowers the call to an intrinsic), and a `Map` or
  `Set` with an own method override.
- **OPEN - descriptor and integrity-level gaps:**
  `Object.defineProperty(arr, "x", { enumerable: false })` throws "Cannot
  redefine property", and a frozen or sealed array or object still accepts new
  own properties.
- **OPEN - `.name` of an object-literal method and of a function expression**
  answers `""` where node derives it from the binding (`cA.bump.name` should be
  `bump`). `fn-name-length-metadata` is at 86 symmetric mismatches, down from
  136, and most of what is left is this.
- **OPEN - `Array.prototype.slice.call(5)`** on a primitive throws; it is the
  next death point of `array-join-tostring-and-generic` at 43 of 53 lines.
  Also there: `class L extends Array { join() {...} }` with `sub.toString()`
  answers the element count, and `Symbol.toPrimitive` on an array is ignored by
  `Number()`.

### Found while making native subclassing work (`efbce851`)
- **OPEN, memory safety - `Reflect.construct(<native>, args, K)` where `K` has
  typed fields does raw field access on the native's slots.** Not a wrong
  answer but an out-of-contract memory access:
  ```ts
  class K { tag: string = "k"; n: number = 1; describe() { return this.tag + ":" + this.n } }
  const a: any = Reflect.construct(Array, [1, 2, 3], K as any);
  a.describe();        // zun: "Math:9.4e-323"   node: "undefined:undefined"
  a.tag = "z";         // writes through a slot the native array does not have
  ```
  `LoadField`/`StoreField` run against the native array's words, so the read
  surfaces a leaked interned string (`"Math"` -- the same signature as the old
  `new Error(0 as any).message` bug) and a denormal float. Native-backed
  classes (`efbce851`) escape this because their `this` is `any`; the
  `Reflect.construct` path does not. **A typed field access must be refused
  when the receiver is a native value rather than an instance of the TypeDef.**
- **OPEN, engine panic - a static field initializer never runs in the project's
  own canonical program shape.** A `function main()` entry point with **no
  top-level statements** -- the form every `zun_vm` test uses -- leaves a
  `static` field as `Void`, and the engine panics instead of reporting
  anything:
  ```ts
  class T { static seen: string[] = []; static add(s: string) { T.seen.push(s) } }
  function main() { T.add("a"); console.log(T.seen.join(",")); }
  // panics: value.rs:228 "expected object, found Void"
  ```
  Adding a single top-level statement (`main();`) makes it work, which is why
  the fixtures never caught it: they all have top-level code.
- **OPEN - a declared field on a typed-array subclass lists but is skipped by
  the enumerating operations.** `class U extends Uint8Array { tag = "u" }`:
  the field reads, deletes, and answers `hasOwnProperty`,
  `getOwnPropertyNames` and its descriptor, but `Object.keys`, `for...in`,
  `JSON.stringify` and `in` omit it. Same bug as an expando on a plain typed
  array. Array and `ArrayBuffer` subclasses are correct, so this is specific
  to the typed-array carriers.
- **OPEN - smaller gaps in the new carrier:** a RegExp subclass ignores
  `Symbol.species` in `split`; typed-array `map` with a BigInt species throws
  `slice`'s message instead of node's "Cannot convert 1 to a BigInt";
  typed-array subclasses have no `from`/`of` statics; `new this(...parts)`
  (spread into a dynamic `new`) is still unlowered; and a field declared
  without an initializer is adopted as `0` rather than `undefined`.
- **OPEN - `SharedArrayBuffer` is indistinguishable from `ArrayBuffer` in the
  heap**, so `Object.prototype.toString.call` answers `[object ArrayBuffer]`
  where node answers `[object SharedArrayBuffer]`. It answered
  `[object Object]` before `efbce851`; both are wrong, and telling them apart
  needs a heap-level distinction.

### At the 140 mark (`3fa7a60b`)
- **OPEN, the root cause behind several symptoms - a property store of an
  unknown key on a typed class instance is silently dropped, and on a built-in
  class value it panics.** `Reflect.set(boxInstance, "length", 2)` reports
  success and changes nothing, which is why `Array.of.call(Box, "x", "y")`
  constructs the right `Box` but leaves `length` unset (node answers 2). On a
  *built-in* class value reached through `any` the same store is worse:
  `const O: any = Map; O.zzz = 5` **panics the engine** at `value.rs:226`.
  This is the remaining half of the own-property family whose dispatch side was
  fixed in `c07a0cea`, and it is the widest open item: it also explains
  `Object.values`/`entries`/`assign`/spread dropping function-valued own
  properties, an assigned `hasOwnProperty` being ignored, and a frozen or
  sealed object still accepting new properties.
- **OPEN - `Array.of.length` reads 1 where node says 0.** The arity in
  `STATIC_METHODS` is already 0, so the wrong number comes from the function
  *value's* own length, not the table.
- **OPEN - an array callback's third argument is the temporary, not the
  receiver**, so `r === u` is false inside
  `Array.prototype.forEach.call(u8, (x, i, r) => ...)`. A plain array-like
  behaved this way before `3fa7a60b` too, so the generic path inherited it
  rather than introduced it.
- **OPEN - `typedarray-methods-views-and-iteration` passes while 28 of its 100
  lines still differ from node.** Exit 0 is the suite's bar, not correctness:
  this fixture is a reminder that the pass set and node-agreement are different
  measurements. Remaining there: a number written into a `BigInt64Array` is
  accepted where node throws, and `toSpliced` through a dynamic call is "not a
  function" even on a plain array.

### After the property-store repair (`6e38aec3`)
- **CLOSED - the store half of the own-property family.** Both store opcodes
  called `as_object()` on whatever the receiver was, so a store on a class
  value, a function or a primitive through `any` **aborted the engine** at
  `value.rs:226`. `store_receiver` replaces it. `Reflect.set` now reaches
  typed instances, `Map`/`Set`, class values and functions; function-valued own
  properties survive `Object.values`/`entries`/`assign`/spread; an assigned
  `hasOwnProperty`/`propertyIsEnumerable`/`isPrototypeOf` is honoured; and
  `isFrozen`/`isSealed`/`isExtensible` answer node's false/false/true for an
  object that was never frozen instead of true/true/false.
- **Deliberate divergence from node, kept:** a store on a frozen object throws
  `TypeError` where *sloppy* node is silent. The interpreter was already strict
  for data stores, so this extends one rule instead of mixing two modes, and it
  fails loudly rather than losing a write. A store on a *primitive* is silent,
  where strict node throws.
- **OPEN - a typed-code `StoreField` to a frozen instance is not refused.**
  `box.tag = "z"` compiled as a direct field store bypasses the integrity
  check; only `any` stores, `Reflect.set` and `Object.assign` are guarded.
  Closing it needs an integrity bit that `StoreField` consults in **both** the
  interpreter and the JIT, which does not exist -- the interp/JIT equivalence
  invariant makes this a two-sided change, not a one-line check.
- **OPEN - a function or class value cannot be frozen or sealed**
  (`Object.freeze(fn)` is the identity), and `Reflect.set` with a function or an
  array as the borrowed receiver returns false.
- **OPEN - `F.m()` in typed code still calls the declared static** after
  `(F as any).m = fn`, because the call is bound at compile time. The dynamic
  read and call do see the override. Inherited statics are missing from
  `for...in` on a subclass.
- **OPEN - eight built-in static descriptors carry no `.value`**
  (`Map.groupBy` and the seven `Promise` statics), kept folded in sema through
  `FOLDED_STATIC_DESCRIPTORS` because the runtime has no function value for
  them. The same shape `6f201f27`, `4141e09e` and `3fa7a60b` each fixed for a
  different family.
- **OPEN - `Date` instances leak their internal `t` field** into `Object.keys`
  and `JSON.stringify`; `Error.stackTraceLimit` and an error's own
  `stack`/`message` names are missing; `Reflect.ownKeys(fn)` throws; and a
  store on the `JSON` namespace through `any` is dropped (no longer a panic).
- **OPEN - `array-construction-and-species` did not move** (59 of 92 lines, 45
  mismatches): its death point is `s.toSpliced(...)` through a dynamic call,
  **not** the `Box.length` store that was assumed. Worth recording as a method
  note: the blocker named in a report was one fixture earlier than the real one,
  and only running it proved which.

### At the 141 mark (`529da44a`)
- **CLOSED - the `value.rs:228` abort on a typed field access.** Both typed
  field opcodes called `as_object()` on the receiver, so `this.field` with no
  receiver aborted the process where node throws
  `TypeError: Cannot read properties of undefined (reading 'n')`. Also closes
  the static-initializer abort recorded earlier. **Note the sequence as a
  lesson:** `0f47da98` fixed a wrong answer (the element was being eaten as the
  receiver) and by doing so turned it into an abort. A correct fix upstream can
  surface a latent abort downstream, so after fixing a receiver bug, run the
  probe that previously produced the wrong answer and check it does not now
  crash.
- **Borrowed receivers**: a typed field access on a plain dynamic object falls
  back to the named property **only when the object carries it**. Being public
  is not enough -- a built-in's internal slot is an ordinary field too, and a
  public-name-only fallback made `Date.prototype.getTime.call({})` answer
  `undefined` where node throws. **The pass count stayed at 141 through both
  versions; only the 168-fixture stdout comparison caught it.** That is the
  whole argument for measuring stdout and not just the counter.
- **OPEN - a *direct* call of a detached instance method shifts its
  arguments.** `const d: any = C.prototype.m; d(5)` puts `5` in the receiver
  slot, leaving the real parameter `Void`, which now panics in
  `value.rs:157` (`as_number`) instead of answering wrongly. This is the fifth
  distinct site of the receiver-insertion family (after `5b75749a`/`4ae8a539`,
  `c07a0cea`, the array-callback path in `0f47da98`, and this commit's load
  side). `.call`, `.apply`, `.bind` and the array callbacks are all correct;
  only the bare call is not.
- **OPEN - `as_number` aborts on a non-number**, the same shape as the
  `as_object` abort just closed. Worth sweeping the remaining `as_*` accessors
  in `value.rs` for callers that can be reached with a user-controlled value.
- **OPEN - `f.apply(null, Object("abc"))` cannot match node today.**
  `Object(primitive)` does not build a wrapper object in Zun -- `typeof`
  answers `"string"` where node says `"object"` -- and node accepts a wrapper
  but *rejects* a bare primitive as an argument list, so accepting
  `Value::Str` there would make `f.apply(null, "abc")` wrongly succeed. Needs
  real primitive wrapper objects. It is the last mismatching line of
  `call-apply-bind-semantics`.
- **OPEN, test-harness divergence - a bare module compiled in a unit test
  takes a different array-callback path than the CLI.** The same program
  (`[5].map(detachedMethod)`) throws node's TypeError through
  `target/release/zun.exe` but panics in `as_number` under
  `zun_compiler::compile` + `run` in `zun_interp`'s own tests, so a regression
  test for the fix above could not be written there. Worth understanding: the
  project's invariant is that the interpreter is the always-correct fallback,
  and two different answers for one program in two harnesses undercuts every
  unit test written that way.

### At the 143 mark (`8f5c54c8`)
- **Known-red, NOT ours and NOT new:** `zun_compiler --lib`'s
  `dynamic_fallback_report_covers_reflective_property_access` and
  `reachability_excludes_unused_methods` both fail identically on `205c1b3d`,
  verified in a worktree. The monomorphization report now sees a dynamic site
  outside `main` and sets `dynamic_fallback` where the tests expect neither, so
  the `prove` analysis has drifted from its own tests. Add these to the
  known-red list beside `zun_codegen`'s stack-size pair and `wintercg`'s
  `headers_set_append_delete`.
  **Two more for that list, found 2026-12-12 and proven not to be the change
  that found them:** `zun_interp --lib`'s
  `string_sweep_tests::a_loop_of_short_lived_strings_keeps_the_table_bounded`
  ("the string table grew to 89970 slots for 200000 strings", against a
  threshold of `count / 4` = 50000) and `zun_vm --test
  end_to_end_classes_and_tiering`'s `adaptive_tiering_compiles_hot_methods`
  (`hook.jit_is_defined(sq_rid)` is false after 5 calls at threshold 2). Both
  programs are a single `function` with no top-level statements, and the ZIL
  for each is byte-identical before and after that change -- so whatever broke
  them is elsewhere. The tiering one is worth attention on its own: it asserts
  that a hot method reaches Tier 1 at all.
- **`zun_cli --test aot` fails with a *stale artifact*, not a bug.** Five tests
  assert the AOT staticlib is newer than the runtime sources; after any change
  under `zun_vm`/`zun_interp` they fail until `cargo build -p zun_vm` is run.
  The assertion message says exactly that. Run that build before trusting
  `cargo test -p zun_cli`. (A good example of a test that explains itself --
  worth imitating.)
- **`cargo test -p zun_compiler` cannot link on this machine**: `link.exe`
  exits 1285 on the `prove_baseline` and `prove_prelude_scale` test binaries,
  with or without anything else running. Use `--lib` there.
- **FRAGILE - the checker decides whether to keep module-binding mirrors by
  scanning the source *text* for `eval(` or `Function(`.** It matched the
  prelude's own source and silently changed the output of every program; the
  prelude now writes `function eval (x: any)` with a space to dodge its own
  scan, pinned by a `zun_prelude` test. A textual trigger for a semantic
  decision is a trap: it fires on a comment or a string literal, and it is the
  reason a one-line prelude edit could move an unrelated fixture. Worth
  replacing with a real binding-use check.
  **What that gate guards, revised 2026-12-12:** it forces
  `globals_read_in_functions` to hold every module binding (keeping the
  *mirror*), and it now also refuses both **unannotated** mechanisms -- the
  constant fold and the `<Module>` static. An earlier note here said it did not
  need to, on the ground that a direct `eval("N")` is compiled by the checker
  with the module's bindings in scope and lowers to the same `ldsfld`. That is
  true only of the shape the adapter inlines: one expression statement, in a
  string literal, with no escape (`oxc/expr/call.rs::try_convert_direct_eval`).
  Everything else -- a non-literal argument, several statements, an escape --
  goes to the runtime, where the written value is a string at compile time and
  no walk can enumerate it. Those mechanisms *prove* a property of every write,
  so an unenumerable write has to refuse them; the mirror is only a cost.
  (Indirect `eval` and `new Function` cannot see a module binding in node
  either, and both throw a ReferenceError in Zun, before and after. An explicit
  annotation still reaches the static under the gate: that is the program's own
  statement about the type, not an inference from the writes.)
- **`EvalHost` gained a required method, `compile_eval`.** `CompilerEvalHost`
  is the only implementor in this workspace; an out-of-tree host (the drift
  notes mention `zun-node`) will not compile until it adds one.
- **OPEN - module bindings still leak onto `globalThis`.**
  `const secret = "x"` at module level makes `globalThis.secret` readable,
  where node (CommonJS module scope) answers `undefined`. Verified on
  `205c1b3d`, so it predates the eval work; `8f5c54c8` only hid these names
  from *generated code's* identifier lookups, so `(0, eval)("this.secret")`
  still sees one.
  **Narrowed 2026-12-12:** a binding that lives in a `<Module>` static writes
  no realm entry at all, so it does not leak. That is every top-level
  `let`/`const` with a numeric value type that the program assigns to -- the
  rest (strings, objects, `any`, and anything folded to a literal) still leak.
- **OPEN - typed `.length` folds trailing `any` parameters to 0**, so
  `function one(x: any) {}; one.length` answers 0 where node says 1, and
  `eval.length` differs between the typed and dynamic paths.
- **OPEN - `Function("a", "return this.x + a")` and
  `Function("return this")(1)`** are refused or answer the argument instead of
  `globalThis`, both for the same open receiver bug; `Function.bind` is still
  missing; and a generator function used as an array callback or through
  `.bind` aborts with "malformed bytecode: parked a frame that is not awaiting
  a promise".

### At the 144 mark (`49dfa830`)
- **CLOSED - `new base.Member(args)` with `base` a local typed `any`.** Sema
  lowered it to `dynamicConstruct`, which only handled an `import()` namespace.
  Recorded as a **reduction lesson**: the symptom read as "fails at module top
  level", and that framing was wrong in both directions -- a top-level binding
  is a *local of the module initializer* (so it broke) while the same name read
  inside a function is a module binding (so it worked), and a function with its
  own `any` local broke too. When a defect looks positional, check what the
  binding *is*, not where it sits.
- **CLOSED - `new Response()` aborted the engine** at `value.rs:157`
  (`as_number` on `Void`), the same accessor-panic family as the `as_object`
  pair closed in `6e38aec3` and `529da44a`. The remaining `as_*` accessors in
  `value.rs` are still worth a sweep.
- **The prelude must not use typed array methods.** `request.zun` used
  `string[].indexOf` and broke 48 `zun_interp` tests at once, because those
  compile programs that supply their own `Array` methods. Use an index loop.
- **OPEN - dynamic construction does not apply parameter defaults** and pads
  omitted parameters with `null`: for
  `class K { constructor(a: any = undefined, b: any = "dflt") {} }`, a
  `new (K as any-local)()` or `Reflect.construct(K, [])` gives `null|null`
  where node gives `undefined|dflt`, and non-literal field initializers do not
  run on that path. This is why the new platform classes all take a rest
  parameter -- a workaround, not a fix.
- **OPEN - `Reflect.construct(URL, [...], Tagged)` throws `Invalid URL: null`**,
  and `Reflect.construct(Headers, [{a:"1"}])` throws "Cannot read properties of
  undefined (reading 'push')"; the plain two-argument forms and
  `const U: any = URL; new U(...)` fail identically. Verified on `acb561ce`.
  It is the next park of `platform-classes-and-helpers` (line 201) and sits in
  `construct_class_from_descriptor`, next to the receiver gate.
- **OPEN - a `static` method cannot read a `#private` field** ("only accessible
  inside its declaring class"), though a static calling a private *instance
  method* works.
- **OPEN - prelude class prototype members are non-enumerable** where node has
  them enumerable, `String(<platform class value>)` prints `[any]`, and
  `X instanceof Function` is false for a class value (also for `Headers` and
  `Map`), so the platform classes still differ from node in reflection even
  where behaviour matches.

### At `71d61617` (still 144) — a measurement correction and six blockers
- **MEASUREMENT: a symmetric mismatch count is not monotonic with progress.**
  `buffer-compare-rw-and-views` went from printing **nothing** to printing 52
  lines, 9 of which match node, and its symmetric count *rose* 143 -> 177.
  Empty output scores exactly one mismatch per node line and nothing worse, so
  partial-but-wrong output can score worse than silence. Symmetric counting
  remains the right guard against the one-directional trap (where empty output
  scores *perfect*), but **rank by matching lines**:
  `(zun_lines + node_lines - symmetric) / 2`. Report both.
- **Known-red, verified at the parent in a worktree:**
  `zun_vm --test function_apply_args` (both tests). Joins `zun_codegen`'s
  `equivalence_string_methods`/`int_recursion`, `wintercg`'s
  `headers_set_append_delete`, and `zun_compiler --lib`'s two report tests.
- **OPEN, engine panic:** `5n - (x as any)` -- a typed BigInt against an `any`
  operand, for `-`, `*`, `/`, `%`, `**` and the bitwise/shift operators --
  aborts at `value.rs:157` (`as_number`). The same accessor family as the three
  aborts already closed; needs a dynamic BigInt arithmetic native.
- **OPEN - BigInt identity through `any` compares by heap address**, so `===`,
  `switch`, `Map`/`Set` keys, `includes`/`indexOf` and `Object.is` all answer
  wrongly for equal BigInts. This is most of what
  `bigint-conversion-and-equality` still mismatches (36 of 204 lines).
- **OPEN - BigInt arithmetic through `any`:** `a - b` with two BigInts throws
  where node computes; a mixed `a - 1` throws with "Cannot convert a BigInt
  value to a number" instead of node's "Cannot mix..." (only `+` has the right
  message); and unary `-a` silently answers a *number*.
- **OPEN - more intrinsics missing as function values**, the same shape fixed
  for prototype methods in `6f201f27`, `Number` statics in `4141e09e`, `Array`
  statics in `3fa7a60b` and `eval`/`Function` in `8f5c54c8`: `Buffer` read as a
  value has no statics (`B.concat` is `undefined`),
  `ArrayBuffer.prototype.slice` is not a value, and `Symbol.for`,
  `Symbol.keyFor` and `Symbol.iterator` are missing through the `Symbol` value
  even though calling `Symbol` itself now works. `typeof Symbol.call` reads
  `undefined` while the call succeeds -- lists-vs-behaves, inverted.
- **OPEN - `new String("w")` has no string methods at all** (`.trim()` throws),
  and a method assigned on `String.prototype` is not honoured.
- **OPEN - `Reflect.set(255n as any, ...)` answers true where node throws**,
  because a BigInt primitive and `Object(255n)` are indistinguishable at run
  time -- the same missing primitive-wrapper subsystem that blocks
  `f.apply(null, Object("abc"))`.
- **Noted trade-off:** when `.call` takes the dynamic path for a primitive
  receiver, the `this` argument is evaluated before the callee expression.
  Observable only if both have side effects.

### At `e6183f7b` (145 of 168)
- **CLOSED - the fifth and last known site of the receiver-insertion family.**
  A class instance method *stored on* a plain object (`o.show =
  C.prototype.show; o.show()`) was called with **no receiver**, because the
  own-function dispatch decided "takes a receiver" from the `@this` closure
  suffix alone -- the marker an object-literal method carries. It now also asks
  `method_rid_is_instance_method`. The whole family, for the record:
  `5b75749a` -> `4ae8a539` (`.call`/`.apply` shifted a free function's
  arguments), `c07a0cea` (a rest function with >= 2 parameters), `0f47da98`
  (the array-callback `thisArg`), `529da44a` (the typed field receiver), and
  this one. Four inserted the receiver wrongly; this one omitted it. **The
  question is always "owned by a class and non-static, or explicit `@this`",
  and five different sites each asked it differently.** A sixth site is
  recorded below.
- **OPEN - the sixth site, and the only one still known: a *bare* call of a
  detached instance method.** `const d: any = C.prototype.m; d(5)` puts `5` in
  the receiver slot. The fix belongs in `invoke_function_value`
  (`collections/runtime_iter.rs`), but that has twelve callers, several of
  which legitimately supply a receiver as the first argument (the `kind >= 16`
  built-in branch does exactly that), so a change there risks the four fixes
  above. No fixture needs it and it fails loudly, so it is deliberately left.
- **OPEN - `Function.prototype`'s methods do not read off a function value.**
  `typeof m.call`, `m.apply`, `m.bind` and `m.toString` are all `undefined`
  for a function value `m`, while `m.call(...)` works (the call syntax is
  special-cased) and `Function.prototype.call.bind(m)` works. So the
  uncurried-this idiom `m.call.bind(m)` throws. It is the park of
  `fn-meta/this-binding-and-arrows` at 73 of 99 lines. **A time-boxed attempt
  failed and was reverted:** adding the four names to the `Value::Function`
  arm of the member read in `dyn_member.rs` (around the `function_meta` call)
  changed nothing, so that arm is not the path a `m.call` read takes. The next
  attempt should instrument to find the real read site first -- the same
  mistake, and the same remedy, as the uncaught-throw rendering recorded
  earlier.

### Target reached: 152 of 169 (`23ffa5e3`)
- **SECURITY, closed - `crypto` had a predictable fallback.**
  `crypto_random_u64` degraded to `nanos.wrapping_mul(0x9E37_79B9_7F4A_7C15)`
  when the OS source failed, handing out a guessable value under the `crypto`
  name, with a comment calling it "essentially unreachable". It now returns an
  error. **The rule this run settled on: a `crypto` primitive either has the
  OS CSPRNG or it fails loudly.** Never substitute time or a PRNG behind that
  name, and never under a fixture's "values are never printed" excuse -- the
  probe would pass and the defect would ship.
- **Node's `getRandomValues` rejections are `DOMException`s, not TypeErrors:**
  `TypeMismatchError` (code 17) for a float array, plain array, string,
  object, `null`, number, `ArrayBuffer` or `DataView`, and
  `QuotaExceededError` (code 22) over 65536 **bytes** (so `Uint16Array(32769)`
  throws). A **detached** buffer does not throw -- it answers length 0. Only
  the no-argument call is a TypeError.
- **`crypto` is modelled as a namespace class of statics** (like `JSON` and
  `Atomics`) where node has an instance of `Crypto`. Deliberate, and the cost
  is reflection: members are own and non-enumerable, `getOwnPropertyNames`
  is not empty, `getRandomValues.length` is 0 where node says 1, and
  `Crypto`/`SubtleCrypto`/`CryptoKey` are not globals. `subtle` is a branded
  object whose algorithms fail loudly rather than returning plausible bytes.
- **OPEN, engine panic:** typed
  `Array.from(new Int8Array([1, 2]), (v: number) => v * 3)` aborts at
  `value.rs:157` ("expected float, found Int"). The fourth site of the `as_*`
  accessor-panic family; three others were closed in this run.
- **OPEN - `Array.from(<BigInt64Array>, mapper)` hands the mapper numbers**
  (the unmapped form was fixed), `Int8Array.from([300])` saturates to 127
  where node wraps to 44, and each typed-array constructor owns its own
  `from`/`of` so `Int8Array.from === Uint8Array.from` is false where node says
  true.
- **OPEN - a dynamic call pads an omitted argument with `null`, not
  `undefined`**, and `arguments.length` reads 1 for a call with none. This is
  what forced `getRandomValues` to be declared with a rest parameter, and it
  is the same gap recorded at the 140 mark for parameter defaults.

### Run-time classes (after `02ffaaaa`, still 153 of 169)
Design and rationale: `docs/design/runtime-classes.md`. What belongs here is
what the work taught and what it left open.

- **CLOSED - a class evaluated more than once had one identity.** A class is
  one static TypeDef, so `make("a") !== make("b")` answered false for
  `function make(tag) { return class { label = tag } }`, the two shared one
  prototype, and members could not see `tag`. A class that is a run-time value
  -- a class expression used as a value inside a function, or any class whose
  base is only known at run time -- is no longer hoisted: `zun_syntax`
  (`oxc/runtime_class.rs`) lowers it in place to a constructor function, a
  prototype object and member closures, with the class rules in the prelude's
  `builtin/runtime_class.zun`. No format change, no opcode, no type invented at
  run time. **The descriptor model could not carry this**: it could have held
  identity (an instance may already carry a prototype other than its
  TypeDef's), but a typed method has no environment slot, so captures and the
  per-application home object of `super` had nowhere to live.
- **CLOSED - the `super` placeholder of `efbce851`.** "`super` is not
  supported in a class whose base class is a run-time value" is now reached
  only by a class the closure form cannot express (`#private` members,
  decorators, parameter properties); every other such class has a real
  `super(...)` (`Reflect.construct(base, args, newTarget)`) and `super.m()`.
- **Five gaps in the dynamic object model were closed on the way**, none of
  them specific to classes -- an ordinary constructor function needed each:
  `F.prototype.constructor` was never defined (a function does not box into
  `Any`, so the definition silently did nothing); `instance.constructor`
  ignored the prototype chain; a store through an inherited setter created an
  own property; statics were not inherited through
  `Object.setPrototypeOf(F, Base)`; and ToPrimitive ignored an inherited
  `toString` / `valueOf` / `Symbol.toPrimitive`. Also: `new list[i]()` on a
  function read out of an array, and `new C()` inside a closure where `C` is
  an enclosing local (it threw `C is not defined` -- the capture collector did
  not look at the callee of `new`).
- **BEHAVIOUR CHANGE - a function-valued property of a function is called with
  the function as `this`**, not its property bag (`fn.m = function () { return
  this === fn }; fn.m()` now answers true, as node does). Only the receiver
  *value* changed; whether a receiver is passed is decided where it was.
- **FRAGILE, the same shape three times - sema decides from the closure's
  source text.** Whether a closure takes `this` (`mentions_this_word`),
  whether a self-referencing initializer binds its own name
  (`body.contains(name)`), and whether a captured local is boxed up front (the
  identifier tokens of the closure's text) are all textual. A compiler-made
  reference has no text, so each one silently misfired for the lowered class:
  a constructor received no `this`, `__zcC is not defined`, and an arrow in a
  derived constructor read a stale `this`. The lowering works around the last
  two (assign-after-declare; a one-element cell that is never reassigned) and
  sema gained an AST fallback for the first (`closure_reads_this`). **Any
  future AST-level desugaring will hit these again**; the real fix is to make
  the three decisions on the AST.
- **OPEN - a class declared, or bound by a declarator, inside a function
  captures nothing.** `function f(p) { class K { m() { return p } } return new
  K().m() }` throws `p is not defined`, exactly as before; only class
  *expressions used as values* are lowered. Widening the rule moves typed local
  classes onto the dynamic path, so it needs a capture test first (lower only
  the classes that actually capture).
- **OPEN - a `Proxy` over a class value is opaque**: `new Proxy(C, {}).prototype`
  (and every other member) reads `undefined`, and `Reflect.construct(proxy,
  args)` answers "value is not a constructor". So `class X extends proxy`
  throws at the class definition. Verified on `02ffaaaa`. It is the next park
  of `class-mixins` after the item below, and the theme of
  `proxy-constructor-callable-and-brand`.
- **OPEN, engine panic - a wrongly typed argument reaching a typed field
  store.** `class User { age: number; constructor(n: string, age: number) {
  this.age = age } }` then `new User("Bob", null as any)` aborts at
  `value.rs:157` ("expected float, found Null") -- in fully static code, with
  no run-time class involved, and identically on `02ffaaaa`. It is the fifth
  site of the `as_*` accessor family and the park of `class-mixins` (line 2 of
  59; 20 more lines print correctly behind it).
- **Where the three fixtures park now.** `class-expressions` 25 of 57 matching
  lines (was 6): `Dog.bind(null)` on a static class value. `class-mixins` 1 of
  59 (was 0, it did not compile): the panic above. `proxy-constructor-
  callable-and-brand` 0 of 285: four compile errors unrelated to classes
  (`new Proxy(..)()` called directly, `this.#shared` in a static method), and
  with those patched out it stops on line 3 inside the Proxy surface.

## An abort on the second call is a tiering symptom

A typed field that cannot hold `null` threw a clean TypeError the first time and
**aborted the process the second**. Three sites were repaired for it
(`c0659585`, `06b2b159`): `NewObj` field init and `StoreField` in
`zun_interp/src/lib.rs`, the dynamic store in `metadata.rs`, and the predicate
`value::unboxed_field_rejects`.

What matters is not the fix but how the site was found. Two hypotheses were
wrong, each with a rebuild: that a bare `return Err` skipped `route_exception`,
then that throwing after `pop_n` left the operand stack short. Both looked at
the interpreter. One temporary backtrace behind an env var named the real
caller in a single run: `zun_vm::jit_hook::JitHook::try_call`. The method had
warmed up, so the second call went to Tier 1, and the JIT's argument packing
reaches `as_number`/`as_int` directly -- the interpreter-side guard was never
consulted because the call never entered the interpreter.

**Rule: when a wrong answer or abort appears only on the second or later call of
the same code, suspect tiering before anything else, and check whether the Tier
1 path bypasses the check you just added.** A JIT path that aborts where Tier 0
throws violates the invariant that the interpreter is the always-correct
fallback; `try_call` now declines an argument it cannot represent so the call
stays on Tier 0. Any guard added to an interpreter arm needs the same question
asked of `jit_hook.rs`.

Two further notes from the same run. A string field's `_ => 0` fallback meant
intern id 0, so `class S { s: string }` with `new S(null as any)` answered the
unrelated live string `"Math"` -- a silent wrong answer that leaked another
value's bytes, and it was live inside a **passing** fixture
(`classes-errors/error-types-and-subclassing`, 97 of 102 matching lines, now
98). Only a *reference* field has a null encoding. And coercion was rejected on
purpose: ToNumber would turn `null` into 0, which flips
`Object.values(this).every(v => v !== null)` to the opposite of node's answer
with nothing to show for it. Matching node needs the slot widened to hold
`null`, which is a layout decision and still open.

## A brand is the type chain; `instanceof` is the prototype chain

Confusing the two was a memory-safety hole (`803ce8f3`). A private field access
checked neither, so:

    class Money { #amount: number = 1234.5; read() { return this.#amount } }
    class Label { #text: string = "hi";     read() { return this.#text } }
    const m: any = new Money();
    Object.setPrototypeOf(m, Label.prototype);
    m.read();   // node: TypeError.  zun: the string "Math".

Dispatch correctly followed the swapped prototype into `Label.read`, whose
`LoadField` read slot 0 of a *Money* object **as a string**, interpreting the
bits of the float `1234.5` as an intern id. A larger float indexes out of
range. `setPrototypeOf` is enough to reach it -- no `any` beyond the cast.
`private_field_brand_ok` now walks the receiver's base chain for the type that
declares the field, and `LoadField`/`StoreField` consult it. The pre-existing
dynamic-object guard at those sites does not cover this, because a typed
instance of the *wrong* class is not a dynamic object.

**The two predicates, and which is which.** `instanceof` must follow the
**prototype** chain, and `instanceofClass`
(`collections/object_descriptor.rs`) is right to do so for a typed instance. A
**brand** -- `#x in o`, and any private member access -- must follow the
**type** chain (`types.is_assignable`, or the base walk above), because the
brand is installed on the instance by the declaring constructor and a prototype
swap cannot move it. Anything that answers a brand question with a prototype
walk is wrong in both directions at once: it says false after
`Object.setPrototypeOf` where node says true, and true for
`Object.create(C.prototype)` where node says false.

**Method note.** The fixture that led here could not have found it: its two
classes both declare `#balance: number`, so reading the wrong object's slot
answers plausibly and the only symptom was `10` instead of `TypeError`. It took
a probe whose two classes differ in *type* to turn a wrong answer into a
visible leak. When a wrong answer involves a slot, write the probe so the two
layouts disagree -- otherwise type confusion looks like arithmetic. This was
the third `"Math"` of the 153 run, after the string field slot and
`newtarget-arrow`; that string is what intern id 0 resolves to, so **`"Math"`
appearing anywhere unexpected means raw bits were read as a string handle.**

## Two `instanceof` bugs, and one is a fold the run time can contradict

Both surfaced while probing the brand work (`3b09567f`) and both were confirmed
pre-existing by running a parent binary, not by reading the code. Neither is
fixed.

    class Base { x: number = 1 }
    const a: any = new Base();
    Object.setPrototypeOf(a, null);
    a instanceof Base          // zun: true.  node: false.

    const b: Base = new Base();
    Object.setPrototypeOf(b as any, Decoy.prototype);
    b instanceof Base          // zun: true.  node: false.
    (b as any) instanceof Base // zun: false -- correct.

The first looks like `instance_class_prototype` falling back to the class
prototype when the relink is `null`.

**The second is the serious one.** Sema folds `instanceof` to a constant when
the operand's static type is `Ty::Instance`, and `Object.setPrototypeOf` can
then make the run time disagree with the fold -- the same object reached
through `any` answers correctly, which is the signature. A fold is only sound
when nothing observable can change the answer, and a relinkable prototype can.
Any other `Ty::Instance`-based fold deserves the same question. It is also a
reminder that the typed and `any` paths must agree: two answers for one object
is the shape to look for.

## Rank fixtures by first diverging line, not by matching lines

The matching-line metric says how close a fixture's *output* is. It does not
say which blocker runs first, and that is what decides what to fix.

Acting on total matches, five `tests/classes/` fixtures looked like one shared
site: 308 of node's lines, matching 57, all dense with class expressions, all
plausibly blocked by a method of a class-in-a-function not seeing enclosing
locals. That subsystem was built (`cc7f0aab`) -- correct, by reference, with
six new tests -- and it **moved zero fixtures**, with stdout byte-identical on
all 169. Each of the five stops earlier on something else: `super` in a
closure, constructor arity, `Dog.bind`, a typed `number` field refusing `null`,
and private names in a lowered class.

Use `diff <zun> <node> | grep -m1 '^[0-9]'` per failing fixture -- the first
diverging line over node's total. That ranking put
`class-private-brands-and-statics` at line 32 of 34, the nearest flip in the
suite, which no matching-line ordering surfaced. Both metrics have a use:
first-divergence picks the target, matching lines measure whether the fix
helped.

## The eight opaque fixtures, and what they actually throw

Until `6ee17919` eight fixtures died printing `unhandled exception:
Object(Obj(0x...))`, so none of them could be diagnosed. The cause was that a
thrown `Error` **subclass** is a typed class instance -- fixed slots, so its
`name` and `message` are typed fields -- while `errors::thrown_text` is handed
only a `&Heap` and cannot reach the metadata that says which slot holds
`name`. `Interp::thrown_object_text` reads them through `instance_field_map`;
the text is rendered at the interpreter's terminal boundary, where the heap is
still registered, and remembered by object address for `Display`.

Their real first blockers, which is where work on them should start:

| fixture | throws |
|---|---|
| `class-expressions` | `TypeError: bind is not a function` |
| `class-mixins` | `TypeError: Cannot store null in the typed field` |
| `fn-kinds-prototype` | `TypeError: reportOwn is not a function` |
| `globalthis` | `ReferenceError: queueMicrotask is not defined` |
| `timers-microtasks` | `ReferenceError: setTimeout is not defined` |
| `proxy-trap-surface` | `TypeError: invalid argument to built-in function` |
| `unicode-sets-v` | `SyntaxError: Invalid regular expression: invalid escape` |
| `symbol-wellknown` | `TypeError: Cannot read properties of undefined` |

`class-expressions` is narrower than it looks: `bind`, `call` and `apply` are
**undefined on a class value** while they work on a plain function, and
`Dog.name`, `Dog.length` and `Dog.prototype.speak.bind(..)` all work. The gate
in `dynamic_call.rs` tests for `Value::Function`, which a class value is not.
Making it work needs bound-constructor semantics -- `new` on the bound result
must construct -- so it is not a one-liner, and the fixture needs roughly seven
further fixes past it.

**Two process lessons from this one bug, which took three attempts.**
Instrument, one env-gated trace per round: the first two attempts were reverted
for guessing, and each trace produced exactly one fact -- the failure is *when*
the value is formatted, not *where* the error travels; then that the boundary
hook is reached with the heap alive and still fails; then that the value is
typed, not dynamic. And **do not collapse an error variant to carry
information**: two versions turned `Thrown` into `Native` once the text was
known, and four tests match on `Thrown(..)`. "Nothing catches past this
boundary" was true and beside the point, because the variant itself is
observable. A side channel keyed by the object's address carries the text and
leaves the value alone.


## `new.target`: fixed for arrows, and one case left that exposes the lowering

`40136d9b` made an arrow inside a constructor inherit `new.target`, which the
language requires and which needed three separate gaps closed: `closures.rs`
zeroing `is_constructor` for every closure (only an arrow inherits it -- a
`function` expression has its own), the capture walk never recording a use of
`this` because `new.target`'s text does not spell it, and `check_new_target`
resolving `this` with `cx.lookup`, which answers for **locals only** while in
an arrow `this` is a capture.

**Method note, because the first three attempts were wasted.** Two of those
three pieces had been written and thrown away: one was verified by trace to
fire and reverted anyway when the whole did not work, and the other was
inserted at a line that earlier reverts had moved out of `add_name`, so it
never ran -- and that silence was written into this file as "the arrow never
reaches the capture walk", which was false. A trace printing the source text of
every closure the walk analyses disproved it in one run. In a codebase this
size a one-line placement slip can invalidate an otherwise correct diagnosis;
confirm the instrumented line is reached before drawing a conclusion from its
silence, and do not discard a piece that was verified to work just because the
composite still fails.

### The remaining case, and what it reveals

`Reflect.construct(P, [], S)` then calling such an arrow answers `undefined`
where node answers `S`; `new S()` is correct. The mechanism is an inconsistency
inside the engine rather than a `Reflect` semantics gap:

    const a: any = new S();
    const b: any = Reflect.construct(P, [], S);
    a.constructor === b.constructor        // true
    typeof a.constructor.__classDesc       // "function"
    typeof b.constructor.__classDesc       // "undefined"

The same value answers a property read two different ways depending on the
receiver expression it came through, so `this.constructor.__classDesc` is not
really two property reads: the class is being resolved from the **instance**
(its `type_rid`), not from the constructor value. An object built with an
explicit newTarget is allocated from `P`'s layout with `S.prototype`, so that
resolution has nothing to answer with.

`new.target` is a property of the *construction*, not of the instance, so the
real fix is to thread the newTarget through construction rather than recover it
from the receiver. Note also that node has no `__classDesc` at all, so zun
answering a function for `a.constructor.__classDesc` is itself a small
divergence on an internal name.


## `fn.length` subtracted an `any` parameter, and two wrong theories on the way

Fixed in `82dfb2ac`. `Signature::optional_count` treats a trailing parameter as
omittable when it has a default **or when its type is `Ty::Any`**, which is
right for arity and wrong for `Function.prototype.length`, which was computed
by subtracting it. `queueMicrotask(callback: any)` therefore answered `0`
against node's `1`. A new `default_count` counts only real defaults and the
length computation uses that.

**Two notes I wrote in this file while chasing it were wrong, and the way they
were wrong is the useful part.** The symptom looked impossible: `fn.length`
seemed to depend on surrounding source text --
`"structuredClone=" + structuredClone.length` answered 2 while
`"x=" + structuredClone.length` answered 0, a literal with a mismatched name
did nothing, and the same literal *broke* `fn.name` in the opposite direction.
From that I theorised first a source-text scan (there is precedent:
`closure_takes_this` really does scan text) and then an interned id used as an
index (there is precedent too: the `"Math"` leak was intern id 0 read as a
handle). Both theories were coherent, had precedent, and were false.

What ended it was one instrumented build printing the signature the fold
actually used: `func=9 name="structuredClone" params=2 opt=2` -- two parameters,
one default, two subtracted. The context-dependence was a red herring
throughout and disappeared with the fix.

So: when a symptom looks impossible, the cost of instrumenting the computation
is one build, and it beats any number of probes that only vary the input. Probes
narrow *what* changes the answer; they cannot show *which* code produced it, and
a plausible mechanism with precedent elsewhere in the codebase is exactly the
kind of theory that survives probing while being wrong.

The prelude's `structuredClone` lost its `= undefined` default in the same
change: a default lowers `length` by JS rules, and node's native declares two
parameters.


## `function_apply_args` was a stale test, not an engine gap

Both tests in `crates/zun_vm/tests/function_apply_args.rs` asserted a call
shape **node rejects**, and are fixed in place. They read

    g.apply(1.0, [cb, 2.0])      // expecting a=1.0, f=cb, x=2.0

which only works if `apply`'s `thisArg` fills the first ordinary parameter.
That is the convention the receiver gate deliberately removed: a free function
takes `this` only when it declares one. node answers
`TypeError: f is not a function` for that source, so zun throwing was correct
all along -- the expectation was wrong. One test now declares
`function g(this: any, f: Function, x: number)`, the other passes all three
arguments in the array; both forms were checked against node, and both pass.

**I wrote a note here claiming it was a real prelude-less gap and named two
`typed_dyn.rs` sites to look at.** That was wrong on both counts. The
prelude-less observation was true but irrelevant -- the test compiles without
the prelude, which is why no `.ts` probe reproduced it, and I took "cannot
reproduce through the CLI" as evidence of a configuration-specific gap instead
of asking whether the assertion itself was right. I then changed those two
sites to `box_any_cell` on the strength of that note; the tests stayed red, the
169-fixture stdout was byte-identical, and the probes already matched node, so
the edits were reverted rather than carried on faith.

The lesson is narrow and worth keeping: **before hunting for the code that
makes a test fail, check what node says about the test's own source.** A red
test is a claim about behaviour, and the claim can be the broken part --
especially one written before an intentional semantic change.

## Prelude top-level statements run AFTER the user's synchronous code

`zun_prelude::with_prelude` concatenates the prelude **after** the user source
("the user's text comes first so its byte offsets are unchanged"), and a
top-level statement in a prelude file therefore executes after the user's
top-level code. Measured:

    console.log("sync=" + DOMException.ABORT_ERR);                       // undefined
    queueMicrotask(() => console.log("micro=" + DOMException.ABORT_ERR)); // 20
    setTimeout(() => console.log("timer=" + DOMException.ABORT_ERR), 0);  // 20

with an installer at the end of `builtin/error.zun` calling
`Object.defineProperty` for each constant. `realm.zun:20`'s `global.set(..)`
does not notice because a global is consulted lazily, long after init.

**So the prelude cannot install anything the user's synchronous code reads.**
Declarations are fine -- they are collected at compile time -- but any
side-effecting setup is too late. A built-in that needs data properties
present from the first statement needs them as class members or engine-side,
not as a prelude `defineProperty` call.

That is why `DOMException`'s legacy numeric constants
(`INDEX_SIZE_ERR` = 1 ... `DATA_CLONE_ERR` = 25, own properties of both the
constructor and the prototype, `w:false e:true c:false`) are still missing:
the installer was written, verified to work from user code, found to run too
late, and removed rather than carried. Class `static` fields would be visible
in time but are non-enumerable and would not land on the prototype, so they do
not satisfy the shape either.

`get [Symbol.toStringTag]()` on the class *does* work and landed:
`Object.prototype.toString.call(new DOMException())` now answers
`[object DOMException]`.

## The typed-value family: one premise, six sites, found by chasing `"Math"`

A `string`/`number`/`boolean`-typed binding can hold anything once an `as any`
reaches it, and every site that trusted the static type failed differently.
Each was fixed where it stood; the premise is untouched and is a soundness
decision, not a defect at any one site.

| site | symptom | commit |
|---|---|---|
| `String(x)` elided for a `Ty::String` operand | a number travelled on wearing a `string` type | `83a99227` |
| `Number(x)`/`Boolean(x)` elided likewise | engine abort | `bf7fc33e` |
| JIT argument packing (`jit_hook::try_call`) | abort, but only after the method warmed up | `bf7fc33e` |
| `encode_field`'s string slot | handed back an unrelated interned string | `222d1d67` |
| string concatenation (`as_str`) | engine abort | `f2671ce6` |
| typed arithmetic (`bin_float`) | engine abort | `5985c2db` |

**Not one of these changed a single fixture's output.** The conformance suite
never exercises a value that violates its static type, which is why the family
survived, and why it only surfaced when an unexplained `"Math"` in a *passing*
fixture was chased rather than written off.

Three method notes worth keeping:

- **Fix the premise's sites by representation, not by a list of values.** The
  first JIT guard named `null` and `undefined`; a `Str` in a numeric parameter
  still aborted. Asking "does this value fit this kind" is one predicate, and
  writing it turned up that `try_loop_osr` already had the same question as a
  local closure -- so it became one shared `packs_into` rather than a third copy.
- **Coercion is not always the answer.** `+` with a string operand concatenates
  even in a slot the compiler typed `number` (`(ops as any)("7", 2)` is
  `"72,5"`, not `8`), while `-`, `*`, `/`, `%`, `min` and `max` do run ToNumber.
  Reaching for ToNumber everywhere would have been plausible and wrong, and no
  fixture would have caught it.
- **A symptom can be a leak, an abort, or a quiet wrong answer depending only
  on which site reads the value next.** When one is fixed, look for the others
  before concluding the class is closed -- `222d1d67` and `f2671ce6` were both
  believed to be the whole bug at the time.

## Pick targets by distinct compile diagnostics, not by line count

Counting *distinct* `[SEM` messages per non-compiling fixture found three
fixtures each held back by a single blocker, worth hundreds of node lines:

| fixture | distinct | total | blocker |
|---|---|---|---|
| `abortsignal-abort-ordering` | 2 | 10 | `onabort` missing; `addEventListener` not forwarding `options` |
| `regexp-object-protocols` | 1 | 1 | `+` rejecting a `RegExp` operand |
| `proxy-constructor-callable-and-brand` | 1 | 3 | a `Ty::Proxy` callee not lowering to an indirect call |

The first went **0 to 53 of 53, a true pass**. No line-count ordering
surfaced any of them: a fixture stuck at zero looks equally expensive whether
it has one blocker or six.

Filter with `grep "\[SEM"`. A plain `grep error:` also matches
`zun: runtime error:`, which inflated several fixtures and briefly made
compiling ones look like they had compile errors.

**Two of the three then needed a second fix, because clearing the diagnostic
exposed a wrong answer.** Routing `RegExp` to `addAny` made `"x" + /a/g`
compile and answer `"x[object Object]"` -- worse than the compile error -- until
`addAny` was pointed at `regex_to_string`, which the file already documents as
"the one assembly every stringification path goes through". Allowing a `Proxy`
callee exposed a non-callable target answering `BadToken`, which is not a JS
error and could not be caught; `RunError::Native` was not enough either, since
the message reached the driver instead of the enclosing `try` -- it has to go
through `throw_native!` at the arm. **Expect to clear a diagnostic and find a
divergence behind it, and treat "it compiles now" as the halfway point.**

## A built-in instance's method is not a first-class value

    const wm: any = new WeakMap();
    wm.get            // undefined -- node: a function
    wm.get.length     // TypeError: Cannot read properties of undefined

The same for `Map`, `WeakMap` and `FinalizationRegistry`, and it is a
**two-layer** gap, which is what makes it a subsystem rather than a patch:

- sema rejects `fr.register` outright with
  `type FinalizationRegistry has no fields` -- the dynamic-read escape in
  `check/expr/field.rs` (~line 668) that covers these built-in types is gated on
  `fname == "constructor"` and nothing else.
- the runtime does not produce the value either: casting through `any` gets
  past sema and still answers `undefined`, so routing sema alone would only
  move the failure. `classMethodBox` boxes a *user* class's method; the
  built-in prelude classes have no equivalent reachable from a member read.

This is what blocks `finalization-registry-surface` (81 node lines) at its
line 22, together with `Reflect.ownKeys(fr)` being refused at compile time with
`` `Reflect` target must be an object ``. Calling the methods works -- only
reading one as a value does not.

Worth knowing before starting: the fix has to land in both layers at once, and
a probe through `any` is the cheap way to tell which layers a gap spans. Here
it turned a one-line sema change into a correctly scoped "no".

## A static and an instance method cannot share a name

    class Response {
      json(): any { ... }           // instance
      static json(value: any) { ... } // `duplicate method 'json'`
    }

In JS these share nothing but spelling. In sema they collide because
`methods_by_class: Vec<HashMap<String, u32>>` is keyed by the plain name and
**one** `insert` (`check/signatures.rs:219`) registers both kinds, so the
second declaration reports a duplicate.

This is the single remaining blocker of `blob-file-response-body` (109 node
lines): `Response.json(value)` is a static the spec requires and the instance
`json()` already owns the name. The body mixin that fixture also needed --
`bodyUsed`, `body`, `arrayBuffer()`, `blob()` -- landed in `5a5a577d`, taking
it from 14 diagnostics to these 3.

**Scope before starting:** the collision comes from one `insert`, but
`methods_by_class` is read at **11 sites**, and `class_layout.rs::method_of` is
the central lookup used throughout the checker. Keying by name *and* staticness
means auditing all of them; a prefix on the static key is the smaller shape but
still touches every reader that expects a plain name. It is a refactor, not a
patch, and it should not be started at the tail of a long run.

The reason is sharper than the site count: the lookup contract is "find the
func by name, *then* ask `signatures[func].is_static`" -- that check appears at
`field.rs:29`, `:209`, `:268`, `:530` and in several call paths, all *after*
the name resolution. One name therefore admits exactly one method by
construction, and making both kinds coexist changes what a lookup returns, not
just how a key is spelled.

## `arguments.length` in a constructor reports the padded count

    class D { n: number; constructor(a: any, b: any) { this.n = arguments.length } }
    new D("x").n      // node 1, zun 2

A free function is correct: `call_dispatch.rs` threads the real pre-padding
count through the last argument with the `setCallArgc` intrinsic, gated on
`arguments_functions` -- a set filled only from `program.functions`, by
spotting the injected `let arguments` prologue.

**Mirroring that for constructors was attempted and reverted**, because the
real count is not available where the padding happens. A trace at all three
`pad_default_args` sites in `construct.rs` showed `new D("x")` and
`new D("x", "y")` both arriving at the same site with `call_args.len() == 2`:
the arguments are already normalised to the parameter count before that point,
so there is nothing left to record. Registering class methods in
`arguments_functions` is necessary but not sufficient, and both edits were
dropped rather than carried.

The fix has to capture the count earlier, where the call's own argument list is
still intact. Worth knowing before trying: the three padding sites are not the
place, and a trace there is what proves it.

This became reachable with `907a5624`, which stopped rejecting
`new L1("only")` on an inherited `constructor(first: any, second: any, ...rest)`
-- legal JS that had been a compile error. The padded count is the cost of that
change and is why `class-constructors-and-new-target`'s `count=` lines still
diverge.

## Measure conformance with `scripts/tests_check.sh`, not an exit-code loop

The project's script is the criterion: a fixture **passes** only when
`zun_out == bun_out` and bun and node agree. It runs all 169 in ~32s with 8
parallel jobs -- *faster* than a sequential loop -- and separates `pass`,
`zun_diverge` and `zun runtime error`.

**A loop that checks only the exit code measures "did not crash".** One was
used for a whole run here and reported 155/169 while the real figure was
**88/169**: 39 of those "passes" exited 0 with stdout that differs from node.
Every `1xx/169` number recorded before 2026-11-18 is that weaker metric,
including the 135 and 152 marks, so they are not comparable to a
`tests_check.sh` figure and the conformance history has to be re-read with that
in mind.

Two habits worth keeping:

- **No-regression check:** copy an older binary over
  `target/release/zun.exe` and re-run the script. `117aca8e` gives 87 pass / 15
  runtime errors against `bd237a2e`'s 88 / 14, which is how a session's own
  work was separated from inherited state.
- **Per-fixture matching lines are still useful**, but only as a *within-fixture*
  progress signal against a fresh node capture -- never as a pass count.

The lesson underneath: the instrument was never validated against the project's
own script, and a plausible number went unquestioned for an entire run because
it moved in the right direction. Check what a metric actually asserts before
optimising it.

## A typed primitive slot has no null, and coercing is the wrong way out

`class-mixins-builtins-and-heritage` stops at

    const bob = new RichUser("Bob", null as any);   // age: number
    console.log("validate-null=" + bob.validate());

with `TypeError: Cannot store null in the typed field 'age'` -- 1 line against
node's 59. A float slot has no null bit pattern, while JS stores the null
happily, and the `any` cast sits at the *call* site where the layout decision
cannot see it.

**Do not reach for a coercion at the typed boundary.** It looks free and it is
not: the mixin's validator is

    validate(): boolean {
      return Object.values(this as any).every((v) => v !== null && v !== undefined);
    }

so it **observes the null directly**. Turning null into `0` makes
`validate-null` print `true` where node prints `false` -- the fixture would pass
while answering wrongly, which is the "more wrong" failure mode. Checking what
the fixture observes before choosing the fix is what caught this.

A faithful fix needs a null representation for typed primitive fields -- most
plausibly laying a field out as `FIELD_ANY` when any write to it can come from
an `any`-typed path, which the call-site cast makes a non-local decision. That
is a layout/subsystem choice: read the `.docs-dotnet/` area on boxing and
nullable value types before inventing one.

## `fn-kinds`: the line that gates 60 others is `new` on a bound function

`fn-kinds-prototype-and-construction` prints 56 of node's 121 lines and then
**aborts** at line 181:

    const partial = new ((Pair as any).bind(bad, 10))(20);

`TypeError: undefined is not a function`. Everything after that line is
unreachable, so the ~60 remaining differences are not 60 separate bugs -- they
are behind this one. Sizing before building is what showed it: intrinsic
per-kind function prototypes, the obvious next piece, would fix about six lines
and leave the abort in place.

Two distinct gaps, both measured against node:

* **`new` on a bound function.** `(C).bind(null, 5)` calls fine
  (`typeof` is `function`), but `new b()` dies with `Cannot set properties
  of ...` where node builds the instance. A bound function's `[[Construct]]`
  must allocate with the *target's* prototype and run the target with the bound
  arguments prepended.
* **`.bind` on a class value.** `typeof (K as any).bind` is `undefined` where
  node says `function`, so a class cannot be bound at all.

The infrastructure is already there and should be reused rather than rebuilt:
`FunctionHandle::is_bound()`, a record carrying `__target` and `__args`, and
`unwrap_bound_chain` in `runtime_class_proxy.rs`, which the *call* path already
uses. What is missing is the construct path honouring the same chain.

Careful: `construct_class_from_descriptor` is one of the six protected
receiver-gate sites. It takes a class descriptor *token*, not a function handle,
so a bound function reaches construction somewhere else; find that dispatcher by
instrumenting rather than by reading, and do not alter the gate's receiver
decision while adding the bound unwrap.

### Where `new` on a bound function actually lands (instrumented, not read)

Tracing the thrown store (`Cannot set properties of null (setting 'a')`) from
`dyn_member.rs:627` -- not the similar message at `:1667`, which never fires
here -- gives the path:

    run_method_with -> call_inner -> builtins::call_builtin
      -> call_managed_collection (x2) -> construct_class_from_descriptor
      -> class_expando_bag -> view_read -> call_inner -> call

So the construct of a bound function is dispatched by a **builtin**, and it does
reach `construct_class_from_descriptor` -- one of the six protected
receiver-gate sites. The failure is a member store with `this` bound to the
`thisArg` that `bind` captured (`null`), instead of a fresh instance:
ECMAScript's `[[Construct]]` for a bound function **discards** the bound `this`
and constructs the target.

So the repair is in the builtin that dispatches it, giving the target a fresh
instance and prepending `__args`, and **not** in the gate's receiver decision.
Identify that builtin the same way -- by instrumenting -- before editing; a
plain read of the construct helpers is what sent two earlier attempts in this
session down invented mechanisms.

#### Two construct paths that are NOT the one `new b()` takes

Tried and reverted, so the next attempt does not repeat it: unwrapping the bound
chain at the `construct_ordinary_function(handle, handle, values)` call in
`reflect.rs` (~line 564) changes nothing. `new b()` does not go through it --
the instrumented path above runs through `call_managed_collection` into
`construct_class_from_descriptor` instead. `Reflect.construct(b, [])` is also
still wrong after that edit (it answers an instance whose field is `null`
instead of `5`), so that call site is not the lever for either form.

So the dispatcher to repair is the **builtin** between `call_builtin` and
`construct_class_from_descriptor`, and the useful next step is to instrument
*which* managed collection entry that is -- `call_managed_collection` is called
twice in the trace, so print the name it is given. `function_is_constructor`
already answers `true` for a bound handle, so the gate is not what rejects it.

### `.bind` on a class: the design, and the obstacle it runs into

With `new` on a bound function fixed (`fe3c8605`), the one remaining blocker
between `fn-kinds-prototype-and-construction` and ~60 lines is that a class
cannot be bound: `typeof (K as any).bind` is `undefined`, and so are `call` and
`apply`, while `K.name` and `K.length` answer correctly. The fixture binds
`Pair`, a class.

Why the obvious shape does not just work, worked out but not attempted:

* `bind` is handled in `dynamic_call.rs` only when the receiver is
  `Value::Function(handle)`. A class value is `Value::Any(descriptor)`, so it
  never reaches that arm; the class-descriptor member read in
  `dyn_member.rs` (~line 407) answers `name`/`length` and, as its own comment
  says, yields `undefined` for everything else.
* A bound record stores `__target`, and `unwrap_bound_chain`
  (`runtime_class_proxy.rs:370`) **requires** it to be a function:
  `dynamic_get_function(record, "__target").ok_or(RunError::BadToken)`. A class
  is a token, not a handle, so binding one means either carrying a token in that
  record (and teaching the shared unwrap to tolerate a record without
  `__target`, which the *call* path also walks) or storing the class's
  constructor handle from `class_constructor(rid)`.
* The constructor-handle route then trips `function_is_constructor`, which
  answers **false** for any method owned by a class (`owned_by_class`), so
  `proxyConstruct` would reject it; and constructing it with
  `construct_ordinary_function` would allocate a plain dynamic object instead of
  the class's typed layout, so the bound branch would have to route to
  `construct_class_from_descriptor(token, values)` instead -- next to a
  protected receiver-gate site.

So this is a change to the bound-record representation touching a helper the
call path shares, not a local fix. Ground it before coding, and instrument the
call path's use of the record first: every attempt in this session that read the
code and deduced the path was wrong, and the one that printed a name was right.

### `fn-kinds`' real blocker: `.bind` **inline** in a `new` callee is never lowered

Isolated after the class-bind work, which turned out to be the wrong target --
the fixture's `Pair` is a `function`, not a class.

    const viaVar: any = (Pair as any).bind(bad, 10);
    new viaVar(20).sum()                       // works, matches node
    new ((Pair as any).bind(bad, 10))(20)      // TypeError: undefined is not a function

It is specific to `.bind` in that position, not to `new` over a call:
`new (getCtor())(7)` and `new (arr[0])(8)` both work. Tracing the name each
`call_managed_collection` receives shows **`functionBind` never runs** for the
inline form, so the expression does not reach the interpreter's bind arm at all.

That makes it a **sema/lowering** gap, a different layer from everything else in
this family: when the callee of `new` is directly a member call, the inner
`.bind(...)` is not lowered as a dynamic member call. Instrument the sema
lowering of a `new` whose callee is a call expression; do not look for it in
`zun_interp`.

This is the one line standing between `fn-kinds-prototype-and-construction`'s 56
printed lines and node's 121 -- everything after it in the fixture is
unreachable.

Corrected while doing this: the earlier note claiming `function_is_constructor`
rejects a bound class member was **wrong**. `if handle.is_bound() { return
true; }` returns early, before the `owned_by_class` check.

#### The IL proves it: the inline `new` callee is lowered to `const.undef`

`zun disasm` on the two forms is the instrument for this (not a native tracer:
the working `bind` goes through the interpreter's own member-call arm via
`col_function`, so it never appears in a `call_builtin` trace, and comparing
those traces is inconclusive).

Inline (`new ((C as any).bind(null, 9))()`):

    0015: const.f64 0
    001E: pop
    001F: const.undef
    0020: call.indirect.n 0

Through a variable (`const v = (C as any).bind(null, 9); new v()`):

    0015: ldftn MethodDef[1]
    001A: const.i32 2
    001F: newarray          ; the bound-argument array
    ...

So sema evaluates the inline callee **for effect only** -- a `const.f64 0` that
is immediately popped -- and then emits `const.undef` as the thing to construct,
which is why the runtime says `undefined is not a function` and why no bind
native ever runs. The repair is in the lowering of a `new` whose callee is a
member call on an `any`-typed receiver; `check_new_dynamic` is the entry, and
the `const.f64 0` suggests the member read is going through the function-property
fold path (`check/expr/field.rs`, the `name`/`length` folds) rather than being
checked as a call.

### What `fn-kinds`' dominant cluster actually needs: the function *kind* at run time

After `d82234b4` and `c8b4ea86` the fixture prints 69 of node's 121 lines, and
most of the 24 divergences inside those 69 are one cluster: every function kind
reports no own `prototype`.

    node:  plain:true  arrow:false  gen:true  async:false  method:false
    zun:   plain:false arrow:false  gen:false async:false  method:false

so `getOwnPropertyNames(f)` omits `prototype` for a plain function and a
generator, and `has_prototype` / `plain_prototype` / `generator_prototype` /
the per-kind `*_intrinsic` and `*_tag` lines all follow from the same missing
information.

The runtime predicates available are `is_arrow_closure`, `is_method_closure`
(both read `@arrow` / `@method` markers out of the closure's name),
`function_is_constructor`, and `method_yields` (added in `d82234b4`).

**They cannot express node's shape, and here is the exact reason:** a generator
needs `prototype` and an async function must not have one, but zun compiles an
async function *as* a generator (`closures.rs`: `is_generator: function.is_async
|| function.is_generator`), so `method_yields` answers true for both. And the
body scan misses an **empty** generator or async function entirely -- which is
also why `new` on either still constructs where node throws, on the parent
binary as much as now.

So the cluster needs the function kind to survive to run time. Two routes:

* an `@async` marker beside `@arrow`/`@method` in `closures.rs` (additive, and
  the runtime already reads that encoding) -- but check whether a *top-level*
  `async function` declaration goes through `closures.rs` at all, since those
  markers are built for closures;
* or the constructibility/kind flag in `MethodDef`, which is a change to the
  **format crates** -- the contract -- and so needs grounding in
  `.docs-dotnet/` and round-trip tests per `CLAUDE.md`.

Do not reach for `function_is_constructor(h) || method_yields(h)` as a
shortcut: it gets plain, arrow, generator and method right and then gives an
async function a `prototype`, trading a currently-correct answer for a line
that stays wrong anyway.

#### The `@async` route is viable, and these are its four sites

Answering the open question above rather than leaving it: the marker route does
**not** need the format crates.

* **Where to emit it:** `check/signatures.rs:103`, where a top-level function's
  name already becomes `format!("{name}@this")` when it takes an explicit
  `this`. `f.is_async` is in scope in that same loop. (The `@arrow`/`@method`
  markers are built in `closures.rs::check_closure_expr`, which handles closure
  *expressions* only, so a top-level `async function` never passes through
  there -- that was the thing to check.)
* **What it would break if missed:** marker stripping is written per-marker, not
  generically, so `af@async` would leak into `fn.name`. The sites that strip or
  test it are:
  * `zun_sema/src/check/expr/field.rs` -- two `trim_end_matches("@this")`,
  * `zun_interp/src/collections/runtime_iter.rs:1152` -- `split("@this")`,
  * `zun_interp/src/collections/runtime_class_proxy.rs:324` --
    `name.contains("@this")`.

Four sites, all surveyable. Generalize them to strip any `@`-suffixed marker
before adding one, then a predicate reading `@async` gives both missing
behaviours: `new` on an async function throwing (it constructs today, on the
parent binary too), and an async function owning no `prototype` while a
generator does.

## `===` is intransitive around `String`/`Number`/`Boolean`, and the two-step fix is not enough

Measured, with the IL as the witness:

    Boolean.prototype.constructor === globalThis.Boolean   // true
    Boolean === Boolean                                    // true
    Boolean.prototype.constructor === Boolean              // FALSE

The disassembly of the failing form shows why -- the right-hand `Boolean`
lowers to `ldftn MethodDef[n]`, a reference to the `__coerceBoolean` helper,
while the left side reads the realm's native global:

    lddyn "Boolean" / lddyn "prototype" / lddyn "constructor"
    ldftn MethodDef[16]
    cmp.eq

It is deliberate: `check/expr/ident.rs` lowers `String`/`Number`/`Boolean` read
as values to `FunctionRef { __coerce* }`, *before* the realm-descriptor branch
that would give the global, so that `xs.map(String)` works.

**Tried and reverted, so it is not tried again:** deleting that branch does fix
identity (`Boolean === globalThis.Boolean` and the `.constructor` round-trip
both become true), and it breaks `xs.map(String)`. Extending
`callable_ctor_handle` in `eval.rs` -- which already maps a descriptor token to
a free-function rid, today only for `Symbol`/`__zunSymbolCall` -- to resolve the
three coerce descriptors is **not sufficient**: `Array.prototype.map` rejects
the descriptor argument before any callable resolution is reached, with
`TypeError: invalid argument to built-in function`.

So the real cost is descriptor-callability in the callback-argument validation
of every native that takes one, not two sites. Until that is done, the
`__coerce*` lowering is the right trade: `xs.map(String)` is far more common
than `Boolean === globalThis.Boolean`. One fixture line depends on it
(`boolean-coercion-and-equality`'s `prototype_constructor_identity`).

Note the shape, because it recurs: `as any` on the receiver, or binding the read
to a variable, routes around the fold and answers correctly -- so a probe
written with `as any` shows no bug at all.

### The old high numbers were never the project criterion -- measured, not assumed

Earlier notes record "conformance reached **135/168** (80.4%)" at `2d417873`
(2026-11-15). Building that commit in a worktree and running **its own**
`scripts/tests_check.sh`, with the fixtures and script of that era:

    Total: 168   Pass: 77 (45.8%)   zun_diverge: 58   zun runtime error: 33

So the recorded 135 was the exit-code metric too, not `pass`. There is **no
hidden regression**: on the project's criterion the suite has gone from
**77/168 (45.8%)** on 2026-11-15 to **88/169 (52.1%)** today, and runtime
errors from **33 to 14**.

Every `1xx/16x` figure in this skill's history and in the memory file is that
weaker metric and is not comparable to a `tests_check.sh` number. Compare only
like with like, and when an old number has to be checked, build that commit in
a worktree and run the script there rather than reasoning about it.

## Set/Map `values`/`keys`/`entries` read as `undefined` (and two dead hypotheses)

`set-core-and-operations` is one line from passing:
`Set.prototype[Symbol.iterator] === Set.prototype.values` is false. The cause is
not the comparison -- **`Set.prototype.values` is `undefined`**:

    Object.getOwnPropertyNames(Set.prototype)
    zun:  constructor,add,has,delete,clear,size          (6)
    node: constructor,has,add,delete,difference,clear,entries,forEach,...  (17)

Set declares 8 methods in `builtin/set.zun` and lists 5; Map declares 9 and
lists 6. The three missing in each are exactly `values`, `keys`, `entries`. So
the fixture's neighbouring `keys === values` is **true for the wrong reason** --
both sides are `undefined`.

Two hypotheses measured and killed, so they are not re-tried:

* **Not the name or the return type.** A user class with `values(): Array`
  lists it and reads it as a function.
* **Not trimming.** `zun disasm` shows `keys`, `values` and `entries` compiled
  into the module.

What is known: sema intercepts *all* of `add`/`has`/`delete`/`clear`/`values`/
`keys`/`entries`/`forEach` on a `Ty::Set` receiver
(`check/expr/mcall_managed.rs`, the `Ty::Set` arm) and routes them to natives,
so interception alone does not explain it either -- the listed ones are
intercepted too. And `s.values()` does not reach the prelude body at all: the
returned value has no `length`.

The two read paths differ in the IL, which is the lead to follow: the symbol
form compiles to `lddyn.value` (computed key) and finds an iterator function
whose `name` is `"values"`, while the string form compiles to `lddyn "values"`
and finds nothing. Instrument `op_load_dynamic_value`'s computed-key path to see
what it resolves for a Set prototype, then route the three string names to the
same answer -- per spec `Set.prototype.values`, `.keys` and `@@iterator` are
*the same function*, so making them identical is the correct fix and not a
workaround.

## `Array.prototype.slice.call(arrayLike, …)` reads elements before coercing

`array-copy-and-slice-methods` is one line from passing:
`elementsRead` is 3 where node says 0. A Proxy counts element reads, then
`slice` is called with a `start` whose `valueOf` throws -- per spec the
coercion happens before any element is read, so nothing should have been read.

Traced (`eprintln` of each native's name in `call_builtin`): the generic path
runs `proxyNew`, then **`arrayFromArrayLike`**, then `arraySliceRange`. The
lowering in `check/expr/mcall_statics.rs` builds

    Sequence { effect: tmp = arrayFromArrayLike(x), value: tmp.slice(args…) }

so the whole array-like is materialized before the arguments are touched. The
same cause makes the non-throwing case over-read: `slice.call(proxy3, 1)` reads
3 elements where node reads 2.

**Hoisting the arguments is not enough**, which is why this is not a quick fix:
the `valueOf` only runs when the argument is *coerced*, so the throw stays late
unless the hoist coerces too -- and that lowering is shared by every borrowed
array method, including `filter`/`map`, whose arguments are callbacks and must
not be coerced to numbers. A correct fix needs per-method argument-coercion
knowledge, or a generic `slice` that reads only the selected range instead of
materializing through `arrayFromArrayLike`.

## `buffer-compare-rw`: sorting byte views needs a runtime Buffer brand

Two of the fixture's remaining lines, and both run into the same modelling
choice.

**`sort_buffers`.** `[Buffer…].sort()` leaves the array untouched
(`b,ab,a` against node's `a,ab,b`). The default comparator in
`array_iterate.rs` compares `stringify_any(..).unwrap_or_default()`, and
`stringify_any`'s object arm does `heap.array_len(obj)?` -- which is `None` for
a typed-array view -- so **both sides become `""`**, `a <= b` always holds and
no element is ever swapped.

Two hypotheses killed on the way: `Buffer.compare` itself is correct on all
four orderings, and `sort(undefined)` is correct for strings and numbers
(identical to node), so neither the comparator nor the default-sort path is
broken.

**The fix is not just teaching `stringify_any` about views**, because node
stringifies the two kinds differently:

    String(Buffer.from("ab"))        // "ab"       -- UTF-8 decode
    String(new Uint8Array([97,98]))  // "97,98"    -- comma-joined numbers

zun answers `"ab"` for both (pre-existing: same on the parent binary), because
**Buffer is a nominal alias for the U8 view** -- `realm.rs` says so outright
("Node's Buffer IS a Uint8Array"), so the distinction exists only in the static
type and a runtime value cannot tell which it is. Decoding in `stringify_any`
would fix the Buffer sort and make the `Uint8Array` case wrong.

So this needs a Buffer brand that survives to run time, like the `@async`
marker route did for function kinds. Until then both lines stay, and
`write_lone_surrogate` (0 bytes where node writes `efbfbd`, the replacement
character) is the fixture's other open line and is independent of this.

## `structured-clone-semantics`: two fixes, both tried and both reverted

The fixture is two lines out, and each line hides a constraint worth recording
so neither attempt is repeated blind.

**1. A user class should clone to a plain object.** Node answers
`constructor.name === "Object"`, no methods, `instanceof` false; zun rebuilds
the class. The deserializer's `Tag::Instance` arm calls
`heap.alloc(type_rid, …)`, and making it build a dynamic object from the
declared field names *does* fix the line -- verified byte-identical to node.

**It also broke `structuredClone(new Date(0))`**, which lost `getTime`:
`Date` is a *prelude class* and reaches the same `ObjKind::Instance` path, and
`error_clone_rid` -- the only "keep the class" predicate there -- names only
the eight `Error` types. The spec preserves the class for Date, RegExp, Blob,
File, DOMException, Map, Set, views and the primitive wrappers, so the
downgrade needs a way to tell a **user** class from a prelude platform class.
zun exposes none at run time; a name allowlist would have to enumerate every
platform class and would rot. (`with_prelude` appends the prelude after the
user source, so user TypeDef rids are the lower ones -- a boundary rid, if it
were recorded in the module, would be the clean discriminator.)

**2. An array's own non-index properties should clone.** `a.x = "extra"`
survives in node and is dropped here. Appending a count plus key/value pairs
after the elements in the `ObjKind::Array` arm **corrupts the stream**
(`deserialize: truncated or unknown tag`, and the fixture went from 2 to 103
divergent lines): the array walk defers child objects through the worklist
(`st.mark()` / `st.node()`), so bytes written inline after the element loop do
not land where the reader expects them. Any extras section has to be emitted
through the same stash/worklist discipline the `Map` arm uses, not inline.

### The computed borrowed-method form, and where its dispatch goes

`3a104fff` fixed the callback guard for the *static*
`Array.prototype.forEach.call(x, cb)` form in sema. The fixture
`array-search-and-predicates` writes the **computed** form instead,
`(Array.prototype as any)[m].call(probe, …)` with `m` from a loop, so sema
never sees the method name and the lowering is bypassed. Its six extra
`probeReadIndex0` lines are all one cause: one element read per method before
the TypeError.

The dispatch chain, traced rather than read:

    dynamicCall2
      -> dynamic_call.rs:640, the `.call`/`.apply` arm (inserts `this` as
         argument 0 for a builtin method of kind >= 16)
      -> invoke_function_value (runtime_iter.rs:1304)
      -> invoke_builtin_with_this (property_ops.rs:953), a large `match kind`

The natives themselves cannot host the guard: `arrayForEach` and friends
(`array_iterate.rs:17`) already receive a converted array in argument 0 and
answer a bare `RunError::BadToken` for a non-callable, so by then the read has
happened. `invoke_builtin_with_this` is the first place that holds both the
`kind` and the unconverted arguments, and its `this_obj` computation reads
nothing, so a guard at the top of it would be correctly ordered -- but the
`BUILTIN_*` constants there name accessor kinds (`BUILTIN_TA_BUFFER`,
`BUILTIN_FN_HAS_INSTANCE`, …), not the array methods, so the callback-taking
kinds have to be identified first.

## `String.prototype.valueOf.call({})` coerces where it must throw

`string-constructor-wrappers-and-statics` is one line out after `4be289e4`
fixed its iterator line. `String.prototype.valueOf.call({})` answers
`"[object Object]"`; node throws a TypeError, because `valueOf` and `toString`
use **thisStringValue** (a String primitive or String object, else TypeError)
while every other `String.prototype` method uses RequireObjectCoercible +
ToString.

Measured, and the shape is the one that recurs: the same call **through a
variable** throws correctly, so only the directly written form is wrong. The
`zun disasm` of the direct form shows `call MethodDef[20]`, which is the
prelude's `__thisString` -- so sema lowers
`String.prototype.<m>.call(recv, …)` to `<m>(__thisString(recv), …)`, and
`__thisString({})` is `"[object Object]"`, on which `.valueOf()` answers that
string.

The wiring is a **name rewrite**, which is why grepping for the lowering fails:
`diagnostics.rs`'s `text()` maps the source text `"String.prototype"` to
`"__thisString"` (alongside the `Intl.*` entries), and the borrowed-call
lowering is generic over "receiver text resolves to a function name". Nothing in
sema mentions `__thisString` directly.

So the per-method receiver rule has nowhere to live in that scheme. Two routes:
a strict `__thisStringValue` helper selected for `valueOf`/`toString` at
whatever site assembles that call (find it by instrumenting, not grepping -- the
rewrite hides it), or excluding those two names from the borrowed lowering so
they fall through to the dynamic member call, which already answers correctly.

Also measured on the way, so it is not re-tried: the over-read in
`array-copy-and-slice-methods` is **not** this static-vs-dynamic split --
`Array.prototype.slice.call(proxy, …)` reads 3 elements in both the direct and
the variable form.

## `symbol-wellknown` was at 0 lines because `Symbol[n]` needs a computed-key read

The fixture printed **nothing** (0 of node's 443 lines) and the cause was one
expression: its first loop does `const sym = (Symbol as any)[n]` over the
thirteen well-known names, and that answered `undefined`, so
`sym.description` threw.

The shape is the recurring one: `Symbol.iterator` and `Symbol["iterator"]`
*both* work, because sema folds a literal key (`check/expr/field.rs` holds the
name-to-index table); only a **variable** key fails, because it compiles to
`lddyn.value` and nothing answered there. Fixed by resolving the same table in
the computed-key arm (`op_load_dynamic_value`), with the index table extracted
into `well_known_symbol_index` so the two copies stay in step. The first
attempt went into the string-keyed arm (`op_load_dynamic`) and did nothing --
the IL diff is what showed which opcode the read uses.

**0 -> 12 lines.** The next blocker is that the well-known symbols are not
*real* own properties of `Symbol`: they are synthesized per read, so

    Object.defineProperty(Symbol, "iterator", { value: 1 })

**succeeds** (node throws, the property being non-configurable and
non-writable), writing an expando that then corrupts later reads -- which is
how the fixture reached an *unhandled* TypeError later. `{writable: true}` and
`{get(){}}` already throw, so only the value case is wrong.

Materializing the thirteen as real own properties with
`writable: false, enumerable: false, configurable: false` would fix the
redefine rules, `getOwnPropertyDescriptor`, `hasOwnProperty` and
`Reflect.ownKeys` together, and is probably most of the remaining 431 lines. It
needs an init-time site holding both the `Symbol` class value and the symbol
values: note the prelude is not one today -- no prelude file imports the
`collections` core module where `symbolWellKnown` lives.

## `typeof Iterator` is `object`: the one-word flag flip is not enough

`iterator-helpers-and-set-op-protocol` is one line out:
`iterator_global=object:true` against node's `function:true`.

The cause is a single table entry: `check/module_init.rs`'s `extra_globals`
lists `("Iterator", true)`, where `true` means "namespace object". With no
prelude class of that name the `is_object` branch builds an **empty dynamic
object**, which is why `typeof` answers `object` -- while `Map` (a real class)
and a user class both answer `function`.

**Tried and reverted.** Flipping the entry to `false` does give
`typeof Iterator === "function"` (and through `globalThis` too), and
`class X extends Iterator` keeps working -- but **`Iterator.from` becomes
`undefined`**, because the statics are installed by
`install_iterator_global(namespace: Obj)`, called from `object_core.rs` only
when the registered global's value `as_object()` is `Some`. Adding a
class-descriptor branch there that installs into `class_expando_bag(token)`
did not help either: an `eprintln` showed the `name == "Iterator"` block is
**not reached at all** once the flag is `false`, so the descriptor form takes a
different registration path.

So the fix needs that other path found first -- instrument the global
registration for the `is_object == false` case and install the statics there,
then re-check `Iterator.from`, `Iterator.prototype` and subclassing together.

### Where `String.prototype.valueOf.call(o)` is *not* handled

Narrowed by instrumenting `check_method_call` (printing the method name and
receiver discriminant, then a marker at the end of the `try_mcall_*` chain):
the `.call` reaches the **general** path -- none of the eight `try_mcall_*`
attempts claims it -- so the coercion is applied when
`String.prototype.valueOf` is checked as an expression, or by the general
`.call` handling, not by a borrowed-method special case.

`mcall_string.rs` does **not** mention `valueOf` or `toString` either, so the
String method table is not where the receiver rule would go. The next place to
instrument is `check/expr/field.rs`'s `X.prototype.<m>` resolution -- the same
file that folds `.name`/`.length` and holds the `refs[1] == "prototype"`
checks -- to see what value `String.prototype.valueOf` resolves to before the
general `.call` applies it.

## A named function expression loses its name

`function-identity-recursion-and-hof` is three lines out and two of them are
one cause: `const f = function fact(n) {...}; f.name` answers `""` (node:
`"fact"`), and so does `holder.method.name` for a named method shorthand.

The name is **discarded at closure creation**: `zun disasm` shows the
expression compiled as `<closure@10#2>`. The AST does carry it --
`ast::Function` has `pub name: Name` -- and `closures.rs` simply does not use
it when building `format!("<closure@{}{unique}{method}{rest_suffix}>", …)`.

The static fold cannot help: a closure's value type is the
`DYNAMIC_FUNCTION` sentinel, so `check/expr/field.rs` takes its
`String::new()` branch and never looks at a signature. Only the **runtime**
reader can answer, and it reads the method's recorded name -- which is why
carrying the given name in that string is the route.

Two format hazards to measure first, both load-bearing:

* the closure-copy dedup compares `c.name.starts_with("<closure@{span}")` and
  slices `c.name[("<closure@".len())..]`, so inserting a name right after the
  span may break the comparison;
* the kind markers are matched with `contains` (`@arrow`, `@method`, `@rest`,
  `@this`, and the `@async`/`@generator` added in `71d6ce0e`) and stripped as
  **ordered suffixes**, so a name appended at the end would have to join that
  strip order -- see the four stripping sites listed under the `@async` route.

The fixture's third line is separate: `function d(x = typeof d)` must see `d`
in the parameter scope (`"function"`, not `"undefined"`) -- the same
"own binding visible inside its own default" shape as `super`/`new.target` in
a closure.

## Session 2026-11-19: eight fixtures closed, 94 -> 102 of 169

Things measured here that contradict earlier notes in this file:

- **zun does have primitive wrapper objects.** `NumberObject`, `BooleanObject`
  and `StringObject` are prelude classes, and `new String("z")` builds one with
  `[object String]`, `length` and code-unit indices. The earlier note that zun
  "has no primitive wrappers" came from `typeof Object("abc")` answering
  `"string"`, which was a missing `Ty::String` arm in the `Object(x)` fold --
  the `StringObject` header already documented the intended lowering.
- A `String` wrapper's indices are **synthesized**, not data slots. Any
  array-like conversion that reads them with `dynamic_member_get` sees
  `undefined`; `arrayFromArrayLike` now special-cases it.
- `Array.prototype[Symbol.iterator]` already accepts an arbitrary receiver
  (`.call([7, 8])` worked), so an array instance does not need a
  receiver-bound handle for it.
- `function_meta` returns `None` for any name starting with `<`, which is why
  every closure's `.name` was `""`. A named function expression's name now
  rides the synthetic closure name as a `:<name>` segment **before** the
  markers -- a trailing segment would break the dozen `ends_with("@this>")` /
  `ends_with("@rest>")` tests.
- `convert_bare_block` kept a block as a scope only for a `let`/`const`
  *variable* declaration. A block-level function declaration is lexical too;
  without it nested same-named function declarations collapsed onto the
  innermost.
- `arrayFrom`'s array-like fallback asked whether `[Symbol.iterator]` is
  present with `dynamic_get_symbol` alone. An object literal's
  `[Symbol.iterator]() {}` lands in the symbol-**function** slot, so a
  throwing iterator looked like a missing one and the TypeError was swallowed.
- `typeof Iterator`: flipping `extra_globals` to the function-like form fixes
  `typeof` and subclassing but loses `Iterator.from` *and*
  `Iterator.prototype`, because the realm installs both onto the seeded
  **object** and the function-like form seeds an opaque token. The working
  shape is the object plus a `__classDesc` record, which `typeof` already
  consults.
- Still open on the same ground: NamedEvaluation (`const anon = function () {}`
  has `name` `""`, node says `"anon"`), and the temporal dead zone (`typeof x`
  before `let x` answers `"undefined"` instead of throwing ReferenceError).

**Tooling trap that cost two false "not found" patches:** a file restored with
`git checkout` comes back CRLF in this working copy, so an LF-anchored patch
silently fails to match. Normalize with `perl -0pi -e 's/\r\n/\n/g'` first, and
check that the edit actually landed rather than trusting the exit status of a
`&&` chain.

## Session 2026-11-20: 102 -> 107 of 169, and three measured dead ends

New facts, each measured rather than reasoned:

- **The `Error` class's field list is frozen.** Adding one field, *declared
  last*, took the suite from 107 to **94** and runtime errors from 13 to 42.
  The class comment already said "the native error allocators fill slots
  positionally"; it means the end of the list too, not just the middle. The
  constructor change that accompanied the first attempt was innocent -- the
  field alone reproduces it. So `new Error("")` still owns no `message` (node
  says it does), because the flag that would record "a message argument was
  passed" has nowhere to live; the carrier has to be the instance bag or the
  allocators have to learn the new arity.
- **A prelude file's top-level statements run *after* the user's code.** The
  prelude is concatenated after the user source, so a statement there cannot
  set anything up. `realm.zun` is not a counter-example: it is a separate
  const the checker consumes and emits into the module initializer. Anything
  that must run before user code belongs in the initializer, not in a prelude
  class file.
- **Adding a `[Symbol.toStringTag]` getter to a prelude class can break the
  module.** Symbol-keyed methods are exported as `[symbol]@N@this`, and adding
  one shifts `N` until two classes collide: "duplicate module export". Brands
  for such classes go in the class-chain table in `object_descriptor.rs`
  instead (where `Date`'s already is).
- **A declared method always wins over an assignment to the prototype**, in
  both directions: `C.prototype.entries = C.prototype[Symbol.iterator]` makes
  the identity hold while `c.entries()` still dispatches to the declaration.
  That is why the WebIDL `iterable<>` alias is registered by the module
  initializer with the named method's own function instead.
- **Statics that exist only as a call form have no value.** `setTimeout`,
  `Buffer.compare` and friends are lowered at the call site, so
  `typeof setTimeout` was `"undefined"` and `[].sort(Buffer.compare)` sorted
  nothing. Two tables now carry the value through a mangled prelude helper:
  `module_init::timer_value_helper` and `field::static_value_helper`. A static
  that needs a value joins one of them.
- **A callable carried through `any` is a function cell**, and a bare
  `Value::Function` match rejects one. Two more sites had that bug
  (`iterator_helpers::callable`, the member-call element read). `callback_handle`
  is the shared unwrapper; prefer it over matching `Value::Function`.
- **`WeakMap` and `WeakSet` share one ephemeron floor**, so the heap cannot
  tell them apart -- their `Object.prototype.toString` brands need a
  discriminator, not a table entry. `WeakRef` and `FinalizationRegistry` are
  native-backed realm base types, so the class-chain table does not reach
  them either.
- **A redeclared field used to get two slots.** Fixed; but zun fills every
  slot in one pass, so there is still no base-then-derived *phasing*: a base
  constructor reading a field the subclass redeclares sees the derived value.
- Still open and each costing a representation change: the temporal dead zone
  (`typeof x` before `let x` answers `"undefined"`), NamedEvaluation
  (`const f = function () {}` has an empty `name`), `Object(0n)` (no
  `BigIntObject` wrapper), an own property shadowing a prototype method, and
  `Boolean`/`Number`/`String` read as a value being the `__coerce*` helper
  rather than the class descriptor (so `Boolean.prototype.constructor ===
  Boolean` is false, while the same test through `globalThis` passes).
- A class cannot declare a static and an instance method of one name
  (`methods_by_class` is keyed by name alone), which is what blocks
  `Response.json`.

## `lddyn` / `stdyn` have a Tier 1 lowering (a call into the interpreter's own arms)

- **Done.** A named dynamic access compiles as one call, `zun_jit_dyn_access`, that
  runs `try_*_dynamic_fast` and `op_load_dynamic` / `op_store_dynamic` (the Tier 0 arms)
  through `zun_interp::dynamic_member_access`, on the interpreter that entered compiled
  code (`RunningInterpScope`). It has to be the running interpreter: the arms read
  `class_named_methods` (a class getter reached through `any`), which a fresh nested
  `Interp` does not have. While that interpreter is the one collecting, the parking
  scope's registration of its side tables stays silent (`CollectScope`), or they would
  be reported and rewritten twice.
- **OPEN - a value that is not an object, thrown by a getter, setter or Proxy trap,
  skips compiled handlers.** The pending-exception channel carries object addresses.
  A thrown object is routed like any bridged callee's throw (compiled `catch`/`finally`,
  nesting, OSR exit). `throw "x"` / `throw 1` travels as `RunError::Thrown` in the
  fault slot instead: every compiled frame unwinds and the interpreter that entered
  compiled code re-throws it, so interpreted handlers see it, but a compiled `catch`
  between the access and that interpreter does not.
- **FIXED (stage 14) - a bridged call swallowed a non-object throw.**
  `bridge_call` / `bridge_call_indirect` packed a thrown value as its address when it
  was an object and as `0` otherwise, and `0` is "nothing pending": a compiled caller
  of an interpreted function that does `throw "boom"` continued as if it returned,
  with the callee's dummy result. It cost correctness twice over: `try { return g(n) }
  catch { return -1 }` answered `0` from the second call on (`DEFAULT_THRESHOLD` is 2,
  so the first call is still interpreted and correct - the call *count* was the hidden
  variable), and `return g(n)` with no `try` at all swallowed an uncaught throw.
  `thrown_word()` now parks a non-object throw as a fault with `FAULT_SENTINEL`, so
  every compiled frame unwinds and the interpreter re-throws it.
- **OPEN - a compiled `catch` still cannot claim a non-object throw.** The root
  limitation above is unchanged: the pending-exception channel carries object
  addresses only, which is sound for CIL (everything thrown derives from `Exception`,
  a reference type) and insufficient for JS. Stage 14 blocks the hole rather than
  closing it: `eligible.rs` keeps a method on Tier 0 when a call inside one of its
  protected regions can reach a callee that may throw a non-object (`region_exposure`
  + `object_only_throwers`, folded into the call-graph fixpoint), and a `CallIndirect`
  in a region does the same since the target is unknown. Cost measured: 12 methods,
  3 of them loops, out of 15008. Closing it at the root means the handler's
  `[Object]` stack signature carrying an `Any`. The `lddyn` / `stdyn` path above has
  the same limitation and the region rule was *not* extended to those opcodes.
- Not lowered, so the method stays on Tier 0: `lddyn.value` / `stdyn.value`, a receiver
  that is not an `any` or a class reference, a stored value that is not an `any`, and
  every consumer without a lowering (`addAny` is the common one: `acc = acc + o.s` on
  an `any` accumulator). `o.p = null` is no longer in that list: `const.null` carries a
  `NullKind` operand, so a dynamic store of `null` is recognised as storing an `any`.

## FIXED: `const.null`'s representation is in the IL, not re-derived by the backend

`const.null` and `const.undef` carried no operand, and `eligible.rs` re-derived
what each `null` stood for with `const_null_modes`: a ~130-line forward abstract
walk from every constant, tracking stack copies across `dup` and unconditional
branches, which declined the whole method on any instruction it did not model or
after 256 steps. It was the single most common rejection reason in the
eligibility census.

`const.null` now takes an `Imm32` `NullKind` operand (`0` = the zero handle of a
nullable class reference, `1` = the `null` of an `any`), written by `zun_ilgen`
from the static type sema assigned, and the walk is deleted. `const.undef` stays
a separate opcode with no operand, because `undefined` is a distinct JS value and
is only ever an `any`. This bumped `FORMAT_MAJOR` to 2: `const.null` is five
bytes where it used to be one, so a major-1 `.zm` is rejected rather than
mis-decoded.

## OPEN: an OSR region's virtual-callee gate is name-based, so a common method name forfeits the loop

Introduced with the fix that lets an OSR loop contain a call (`17190c87`).
`prepare_region_callees` must guarantee every vtable entry a `CallVirt` in the
region could reach is non-null, and it identifies the candidate set **by method
name** -- the same over-approximation `eligible::analyze` already uses for whole
methods. If any same-named method anywhere in the module is ineligible, the
region is refused and the loop stays interpreted.

**Cost, measured:** a loop calling a method named `get` does not speed up at
all (stays ~8.9 s), because the builtin `decoratorAccessGet` shares the name.
`get`, `set`, `next`, `value` and `add` are exactly the names ordinary typed
code uses most, so the over-approximation lands on the common case.

**Corrected 2026-12-10: that cost claim is superseded by `98f4fd8e` ("a null
virtual slot bridges to the interpreter instead of vetoing the caller").** With
a bridge configured, an ineligible same-named implementation keeps a null vtable
slot and the call site dispatches it through the interpreter instead of
refusing the region, so a common method name no longer forfeits the loop on its
own. Re-measure before quoting the ~8.9 s figure.

**The residue is `crates/zun_codegen/src/lib.rs:1296-1303`:** the *static*
callee of a virtual call in the region must itself be eligible and compiled
("the static callee of a virtual call in the loop is not compiled"), even with
the bridge, because the receivers of its own class hold its slot. Only its
same-named siblings may keep a null slot. That one method is still a hard gate
on the whole region.

The precise rule is a class-hierarchy walk, and it is only sound if a
structurally-typed receiver cannot reach an implementation outside the walked
hierarchy. That is unsettled, and it is the same question the shape/slot work
has to answer ("which implementations can this receiver reach"), so the two
should be closed together rather than guessed at here.

**Do not narrow this gate without settling the structural-receiver question: a
null vtable entry is a call into address zero, not a wrong answer.**

## FIXED 2026-12-11 (batch 2, case 11): the heap layout keys are address-based, so they have an ABA hazard

`zun_types::TypeSystem` now carries an `id: u64` taken from a process-wide
`AtomicU64` in `TypeSystem::from_module`, and **both** key sites use it:

- `Jit::register_heap_layouts` (`crates/zun_codegen/src/lib.rs`) — both the
  reference key and the string key are now plain `self.types.id()`.
- `publish_string_layouts` (`crates/zun_interp/src/string_roots.rs`) — the
  second site, which the original entry below does not mention: it keyed on the
  **`Module`** address mixed with the type and field counts.

The two publishers no longer need to arrange distinct keys by hand (the old code
used different rotation constants, 11 and 7, for exactly that): the interpreter
and the JIT hold separate `TypeSystem` values for the same module, so their ids
differ and both still publish into the string-layout set. The reference-layout
key lives in its own single-slot namespace, so it reuses the same id safely.

Cost is one relaxed atomic increment per type-system build, and nothing else —
no per-call or per-entry work was added.

`TypeSystem`'s derived `PartialEq` was replaced by a hand-written one that skips
`id`, so the trait keeps meaning "reifies the same types"; a derive would have
made `from_module(m) == from_module(m)` false. `zun_types` has a test that two
type systems built from one module get different ids and still compare equal.

Why it was fixed without first building a reproduction: the original note calls
the hazard unreachable because there is one `Jit` per run. That is true of
`JitHook`, but `zun_vm::invoke_export` builds a fresh `Jit` per call on a
multi-module loader, and whether a heap outlives two such calls in production
could not be determined. Unproven is not refuted, and the fix is one atomic add.

The original entry, kept for the record:

## (superseded) OPEN (not reachable today): the heap layout keys are address-based, so they have an ABA hazard

`register_heap_layouts` (`crates/zun_codegen/src/lib.rs`) publishes both the
string layouts and, since `f7d71cf7`, the reference layouts under a key built
from the `TypeSystem`'s **address** mixed with `types.len()`. If a `Jit` were
dropped and another allocated at the same address with the same type count,
against a heap that outlived it, the heap would consider the stale layouts
current and skip republishing.

For string layouts that is a wrong string sweep. For **reference** layouts it
is wrong GC tracing: the collector would read reference slots at the previous
module's offsets, so heap corruption rather than a wrong answer.

**Not reachable in the current code:** there is one `Jit` per run, held in a
`RefCell<Jit>` inside `JitHook` (`crates/zun_vm/src/jit_hook.rs:51`), created
once and never replaced. The address scheme predates the reference-layout use;
it is recorded here rather than fixed because the fix is cheap and obvious (a
monotonic counter handed out per `Jit`) but untestable while the hazard is
unreachable, and a test that cannot fail is worse than this note.

**If multi-module loading or `Jit` replacement is ever added, this must be
changed first.**

## NOT DRIFT (recorded so audits stop reporting it): `zun_loader`'s registry, signing and fetch code is built ahead of its CLI surface

An audit on 2026-12-02 reported `crates/zun_loader`'s `fetch.rs`, `index.rs`,
`trust.rs`, `content.rs`, `zmlib.rs`, the `ModuleLock`/`SignedModuleLock` types
in `manifest.rs` and roughly 25 `loader.rs` methods (`load_fetched*`,
`load_lock*`, `load_signed_*`, `load_index*`, `load_zmlib*`) as deletable: about
1,500 production lines with no production callers. The absence of callers is
real. **The conclusion was wrong, and this must not be deleted.**

It is a specified phase with a security gate, not abandoned scaffolding:

- `GOAL.md:125-127` -- "**Phase 7 — distribution** (PLAN §4): the module
  registry/fetcher (index, lockfile, content-addressed cache, signatures,
  capabilities) + `.zmlib` with type declarations and debug info. **Hard gate —
  trust anchor:** `SignedModuleLock`...". Also listed at `GOAL.md:50` and `:145`.
- `PLAN.md:349` -- "**Trust anchor (closed gate, Phase 7).** `SignedModuleLock`
  and signed registry indexes...", elaborated through `:367-382` in
  already-hardened terms: the fetch path "now requires" the provisioned key set,
  `SignedModuleLock::verify` "now requires that external set", `load_zmlib`
  "rejects loaders without a provisioned key set", and signed indexes "now carry
  an authenticated version-2 rotation payload" whose canonical signing bytes are
  public "so registry publishers cannot" forge rotations.

That is a deliberately written trust boundary with a threat model (key rotation,
malicious publisher). Deleting it would remove a signature verifier -- lowering
the project's security, not simplifying it.

**What is actually missing is the front door.** `zun` has no registry
subcommand: the CLI is `upgrade`, `install`, `run`, `run --ext`, `build` (with
`--prelude-cache`/`--trim`/`--aot`/`--preserve-roots`), `disasm` and `prove`
(`zun_cli/src/main.rs:55-186`). `install` provisions the runtime itself, not a
package. The only dependency a manifest records today is the internal prelude:
`vec!["zun:std"]` at `main.rs:450-454`. So the machinery is parked awaiting its
surface.

**The dependency-weight argument for deleting it is also false**, which is worth
stating because it looked compelling: `ureq` is needed anyway by
`zun_natives/src/net/mod.rs` (the runtime's networking) and `sha2` by
`zun_cli/src/lib.rs`. Only `ed25519-dalek` is exclusive to `zun_loader` -- and
that is the signature primitive itself.

**Contrast, for calibration:** the scalar-FFI path (`zun_vm/src/native_hook.rs`,
`NativeCallHook`, and the `FfiSignature`/`call_i32_*`/`call_utf8_*` surface in
`zun_vm/src/ffi.rs`) appears nowhere in `GOAL.md`, `PLAN.md` or `docs/`, while
`zun_abi` is documented as the extension ABI in five places
(`GOAL.md:111`, `PLAN.md:323/328/402/489/495`) and is what `run --ext` uses.
That one looks genuinely superseded. **The test to apply before deleting any
caller-less subsystem is whether the plan names it, not whether grep finds
callers.**

## Session 2026-12-08: the numeric-typing series, and four new drift entries

Six commits, `a8f09fe2` `19175445` `401e399e` `443d0dcf` `bfe8dc44`
`78abd232`. They closed one defect **class**: sema's static type disagreeing
with the value's runtime representation. 22 silently wrong answers and 3
outright rejections of valid TypeScript. The rule is now `PLAN.md` section 2.1
(an expression whose TS type is `number` has static type f64; sized ints are
reachable only where the source asked for one; widening is at the producer,
narrowing is free at an int-typed slot).

What it removed, which is the architectural part: `expr/operators.rs` carried a
special case reading "only the `u64` of `.length` widens implicitly; other
fixed-width integers still require an explicit conversion" - a widening decided
at the *operator*, which therefore could never see `u8[0] + u8[1]` (both
operands the same int kind, so nothing is "mixed") nor `s.length / 2`. 43 lines
deleted in `443d0dcf`, and deleting them was measured to cost **zero**
additional compile errors once `.length` widened at the producer.

### NEW OPEN - a second body of *parsing* knowledge, next to the opcode one

`convert_type_annotation` (`crates/zun_syntax/src/oxc/types.rs:3-80`) does not
read OXC's typed AST. It takes the raw **source text** of the annotation span
and re-parses it with string operations: `strip_suffix("[]")` in a loop for
array depth, `find('<')` to strip generics, a bracket-depth scan for a
top-level union, and finally a character-class test

```rust
if type_text.is_empty()
    || !type_text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
{ return Ok(None); }   // -> Ty::Any
```

so **any annotation that is not a bare identifier erases to `any`**. Its own
comment says so: "a function type `(x) => y`, a union, a tuple, an object or
literal type - erases to an untyped (`any`) binding". Meanwhile OXC has already
produced the typed tree; `TSType::TSFunctionType` is variant 17 in the vendored
`oxc_ast` 0.155 (`src/ast/ts.rs:269`), with parameters and return type as
structured nodes.

This is the same anti-pattern as the opcode allowlists, one layer over: a
hand-rolled text re-parser sitting on top of a real TS parser. `ast::TypeAnnotation`
(`crates/zun_syntax/src/ast.rs:374-387`) is `{ name, is_array, array_depth,
nullable }` and has no representation for a function type at all.

Measured consequences, by disassembly rather than reading:

```
; function run    declared `run(f: (n: number) => number): number`
000C: call.indirect MethodDef[0]      <- rid 0, the dynamic form
0011: unbox.any
```

`function_value_call_ok` (`eligible.rs:1018-1031`) requires `rid != 0`, so every
such call is unJITtable and its result is typed `any`
(`check/expr/call_indirect.rs:161-165`), which then seeds `addAny` and
`numberCoerceStrict` in the surrounding loop. All 22 indirect-call loops in
`analytic.ts` are dynamic *despite statically typed sources*. And
`closure_param_hint` - the contextual-typing mechanism at `closures.rs:15`,
documented correctly - is parked in only three places, none of them a user
function with a function-typed parameter, because there is no parameter type to
read.

### NEW OPEN - `if jit.is_compiled(entry)` silently degrades two-tier tests

The idiom throughout `crates/zun_codegen/tests/` guards the Tier 1 half of an
equivalence test. When eligibility does not admit the program, the guard is
false and the test quietly becomes interpreter-only while keeping a name that
claims both tiers.

Measured, not suspected: in `78abd232` I replaced the guard with
`assert!(jit.is_compiled(entry))` in the new `??` test and **every row**
reported `JIT SIDE SKIPPED`. The cause is the shape, not the fixture - an `any`
sourced from a typed-array element instead of an object literal is refused too.
The test was renamed to drop the "in both tiers" claim, with the measurement in
its doc comment, and the guard left in place so it starts covering Tier 1 by
itself once the builtin bridge lands.

**Every test in those files using the guard is making an unverified claim about
its own coverage.** Worth an audit of its own: turn the guard into an assertion
across the suite once and record which tests actually reach Tier 1 today. That
is also the honest baseline for scoring the bridge, which should convert some
of those silent skips into real coverage.

### 2026-12-10: the other half of this — five tests asserted `!is_compiled`

The mirror-image failure, and it had gone red. Five tests asserted "this must
stay in Tier 0" after the engine passed them, and while red they hid any real
failure in the same two files.

Renamed and inverted:

- `equivalence_number_and_array_methods.rs`:
  `string_source_methods_use_interpreter_fallback` →
  `string_source_methods_are_jit_equivalent`, and
  `string_is_empty_uses_interpreter_fallback` →
  `string_is_empty_is_jit_equivalent`. Both now assert
  `jit.is_compiled(entry)` and tier agreement through
  `assert_tier0_or_jit_equivalent` (which also sweeps the string table after
  every interning). File 42/0.
- `equivalence_dynamic_fallback.rs`:
  `nullish_coalescing_uses_the_interpreter_fallback_boundary` →
  `nullish_coalescing_is_jit_equivalent`, asserting `is_compiled` plus
  `assert_equivalent`. File 45/0.

**And a distinction worth keeping, because two of the five were not what they
looked like.** `default_parameter_…` and `method_default_parameter_…` failed
their `!jit.is_compiled` assertion but are **not** compiled: `is_compiled` is
"eligible AND not cached-failed", so straight after `Jit::new` — which compiles
nothing — it answers `true` for anything eligibility admits. Eligibility had
widened; translation still refuses them with `call argument: an any value meets
a Num(F64) slot` (the omitted argument is materialized as a boxed `any` against
an `f64` parameter slot). Asserting `is_compiled` there would have been a test
that passes by being more wrong. They are now
`default_parameter_call_is_eligible_but_declines_translation` and its method
sibling: they call `ensure_compiled`, assert it errs, assert `!is_compiled`
*after* the attempt, and pin the decline reason. **A test that reads
`is_compiled` from a `Jit::new` is asking about eligibility, not about
compilation.**

The remaining stale siblings were counted rather than estimated: **125 tests**
across `crates/zun_codegen/tests/equivalence_*.rs` still assert
`!jit.is_compiled`, the largest groups being
`equivalence_number_and_array_methods` (40),
`equivalence_dynamic_fallback` (34) and `equivalence_array_set_ops` (21). Every
one will go stale the same way. That is the audit this section already asked
for, from the other direction.

### NEW OPEN - a runtime tag mismatch is reported as corrupt IL

`convert()` at `crates/zun_interp/src/stack.rs:525` turns any non-numeric
`Value` (`Str`, `Bool`, `Null`) into
`RunError::Malformed(format!("cannot convert {other:?}"))`, claiming the
bytecode is corrupt for what is an ordinary runtime type mismatch on a program
node answers normally. Mirrored in `crates/zun_codegen/src/translate/any.rs`
(~:324-380) and `crates/zun_vm/src/jit_bridge.rs:348`. Still reachable through
an annotated `number[]` fed an `any`. It should be a JS-level `NaN` or a
`TypeError`, never `Malformed`.

### NEW OPEN - a loop that allocates is refused outright

Surfaced by `bfe8dc44`. `ZUN_JIT_TRACE` reports `loop allocates
(NewObj/NewArray)`, so the commonest shape in the benchmark - a fresh literal
or object per iteration - cannot be compiled at all, however well typed it is.
This is also where the GC's per-object record costs live (`sweep_dead`
17-26% of three workloads, `alloc_with_payload` 7-19%, `collect_generation`
8-13%), so the two are one piece of work. Not yet sized.

### Cleanups the series made available

- `charCodeAtNum` (reached from `check/expr/mcall_string.rs:188-194`) exists
  only to carry an `F64` return type for `charCodeAt` with an f64 index. With
  `widen_js_number` available generally, the duplicate native is deletable.
- `check/expr/optional.rs:491` and `:496` type `mapSize`/`setSize` as `u64` for
  a `m?.size()` **method** form that cannot execute - Zun throws "size is not a
  function" there, as node does, because `size` is a getter. Dead typing.
- `check/stmt/declarations.rs`'s coercion arm looked redundant once `.length`
  widened at the producer, and disabling it kept every gate green - but
  `let c = s.length as u32; c = 1.5;` then stopped being rejected. Kept. **A
  green gate is not proof a thing is dead.**

### Ten pre-existing codegen integration failures, measured at HEAD

Not introduced by this session; each confirmed at the parent commit by saving
the diff and reverting, rather than assumed from the test names. Two families:

- boolean-array JIT eligibility: `proven_bool_array_{unbox,store,pop_and_push}_*`
  in `equivalence_typed_arrays_and_generators`, and
  `bool_array_allocation_and_pop_are_jit_equivalent`,
  `scalar_bool_array_allocation_and_access_are_jit_eligible` in
  `equivalence_array_set_ops`;
- Tier 0 fallback assertions: `generator_session_{yields_and_resumes_in_tier0,
  exposes_iterator_result_shape,implements_host_iterator_protocol}` in the
  former, `string_is_empty_uses_interpreter_fallback` and
  `string_source_methods_use_interpreter_fallback` in
  `equivalence_number_and_array_methods`.

Baselines to compare against: `equivalence_typed_arrays_and_generators` 33/6,
`equivalence_array_set_ops` 37/2, `equivalence_number_and_array_methods` 40/2,
`equivalence_string_predicates_and_math` 53/0.

### NEW - the conformance suite does not cover arithmetic

The finding that outranks the fixes. Conformance was **identical fixture by
fixture** across all six commits: none of the 22 wrong values was caught by any
of the 182 fixtures. Of the 150 that pass, 89 do arithmetic on a `.length`, 14
on an index-method result and 16 use a typed array, and not one hits a shape
where integer and float arithmetic must differ. That is a coverage result about
the suite, not about sema. Fixtures for arithmetic over `.length`, index
results, collection counts and typed-array elements are missing and are worth
their own stage.

**Method notes earned the hard way this session, all of them by a measurement
contradicting a reading:**

- A trace that prints one reason per item is not a census. `loop_region_rejection`
  (`eligible.rs:1046`) returns on the **first** rejection in a fixed order, so
  `ZUN_JIT_TRACE` counts are first-blocker counts: `addAny` showed as 26 loops
  and is in **88**.
- A count of candidate sites is not a count of unblocked loops. 22 unannotated
  numeric array literals in `analytic.ts` sized a stage that unblocked **zero**,
  because the benchmark writes `KEEP = xs` to defeat dead-code elimination and
  that is an escape.
- A numeric probe is only an instrument when integer and float arithmetic *must*
  differ. `charCodeAt(0) / 2` is 104/2 = 52 either way; `unshift(5) / 2` on a
  3-element array is 4/2 = 2 either way; a `findIndex(v => v > 99)` row whose
  fixture held 200 and 100 matched every element. A multi-row probe also
  inherits whatever earlier rows did to the data.
- Comparing against a number where the other engine deleted the work measures
  nothing. node reports **131 of 277** `analytic.ts` rows *below its own
  1.32 ns floor*; "call arrow" at 0.36 ns is not a call. Ratios off those rows
  (up to 7629x) are meaningless.
- A green sema suite says the checker agrees with itself, not that it agrees
  with JavaScript. An unsound `number[]` inference passed all 110 sema tests
  and crashed on `const a = [1,2,3]; a.push("8"); a[3] / 2`.
- `cargo test -p zun_compiler` compiles every `crates/zun_prelude/builtin/*.zun`
  via `standard_library_source_is_compilable_by_zun`, in seconds. It is the cheap
  prelude gate; use it instead of the ~5-minute `zun_cli` link.

## 2026-12-10: the OSR trace was silent on declines, so silence read as "compiled"

`JitHook::try_loop_osr` (`crates/zun_vm/src/jit_hook.rs`) had **eight** exits
returning `None`. `build_osr_loop` reported the ones it reached itself
(`[jit] loop … stays interpreted: …`), but every decline taken *after* a
successful build printed nothing. So a loop that was compiled and a loop that
was refused on every single back-edge produced identical output: none. The
inference "the trace reports declines, and there is no decline, therefore it is
compiled" was written into `bench/README.md:44-45` and acted on.

Every exit, and what it does now:

| exit | traces? |
|---|---|
| cached `OsrLoop::Rejected` | no, deliberately — the verdict was reported when reached, and this arm runs once per back-edge forever |
| below the hotness threshold | no — cold is not a decline |
| verdict is not `Ready` | `build_osr_loop` reports it, **except** `method_rid == 0`, which it suppressed; that one is now `osr-skip no-patchpoint` |
| `kinds.len() != locals.len()` | new: `osr-skip local-count` |
| a local does not `packs_into` its declared kind | new: `osr-skip local-kind`, naming the slot, the value's representation and the declared kind, **and saying that it is not cached** |
| no current heap | new: `osr-skip no-heap` |
| the compiled OSR entry call errored | new: `osr-skip entry-failed`, with the error |
| `should_demote` ping-pong | new: `osr-skip demoted`, with the transfer/deopt counts |

And the positive half, because silence had to stop needing interpretation at
all: a loop that **does** reach native code says so once, as
`[jit] osr-enter <name>@<pc>`.

**Measured over a patched `../rts/bench/analytic.ts`: 118 `osr-enter`, 20
`osr-skip`.** Those 20 loops were built, counted as compiled by anyone reading
the old silence, and then refused on *every* back-edge: 13 hold an `Any` in a
local whose compiled entry declares `Object`, 5 hold an uninitialized slot
against an `f64`, 2 hold a `Str` against `Other`. That is a worthwhile target
in itself and nothing had reported it.

**Output format is load-bearing.** The prefix is `[jit] osr-skip`, not
`[jit] loop`: the JIT census counts `[jit] loop` lines, and a shared prefix
would have moved its baseline. Lines are deduplicated per
`(method_rid, header_pc, tag)`, so a decline re-tested on every back-edge prints
once instead of two million times.

**The `packs_into` exit is the interesting one**: it is not cached, so the loop
re-runs the whole OSR entry check, fails it and falls back, on every single
iteration, forever. Nothing said so, and it is 20 of the benchmark's loops.

Not fixed here, and a separate cause: the realm-store mirror. See the
"Tiering reach" entry at the top of this file for the 680x measurement, and
`ZUN_MIRROR_TRACE=1` for the diagnostic that now names it. Note that the 680x
program's loop *is* `osr-enter`ed, so the mirror and these silent declines are
two different problems; conflating them was the first mistake this entry
corrects.

**Census unchanged**: 175 `[jit] loop` / 25 `[jit] method`, identifier lists
byte-identical before and after, because both new lines use their own prefix.

## Batch 3 (2026-12-11): Tier 1 eligibility and lowering

Three cases, measured one at a time against the previous case's census, because
case 13 can only lose loops and case 10r can only gain them: a single census at
the end would have let the two cancel.

### FIXED (batch 3, case 13): the Tier 1 typed-array miss sentinel was a valid index

`u8ArrayGet` / `u16ArrayGet` / `u32ArrayGet` answered a read outside the view
with `-1` reinterpreted as the element type — `255`, `65535`, `4294967295`. Those
are ordinary element values, and as indices perfectly valid ones, so
`t[a[i]]` over a table longer than 255 elements answered a miss with a **real
element from the wrong place**: `read(u, big, 9)` was `NaN` on Tier 0 and
`255000` (`== big[255]`) once compiled, with nothing in the value to say which.
Same family as the `a[-1]`-reads-element-0 bug fixed in `ae894090`, and worse,
because a wrong sentinel is at least visible.

The three thunks now return `f64` and answer a miss with `NaN`
(`thunks/buffers.rs`), and their `builtin_desc` rows declare
`JitKind::Num(NumKind::F64)` / `types::F64`. No fusion opcode was needed: the
checker already emits `conv f64` right after an integer element read
(`narrow_element_read` → `widen_js_number`), Tier 0 reads `undefined` there and
that same `conv` turns it into `NaN`, so with the result already an `f64` the
`conv` is an identity and **both tiers answer a miss with `NaN`**. The
alternative the analysis offered — appended `<kind>ArrayGetNum` natives — was not
taken: it changes sema, the native table and both tiers to reach the same IL
semantics that the existing `conv` already expresses.

What this costs, and the new gate: a read the checker does **not** widen has no
lowered form, because nothing in the element type can report a miss.
`eligible::typed_element_get_rejection` refuses an integer element read that is
not immediately followed by `conv f64`, or whose `conv` is also a branch target.
`translate::builtins_table::integer_element_read_as_number` decides which reads
those are, from the typed-element master table and the row's own result kind —
not from a name list.

**The producers, checked rather than assumed.** Three sites emit a typed
`<kind>ArrayGet`:

- `check/expr/element_reads.rs:125` (`narrow_element_read`) — always widened.
  This is the one the benchmark and ordinary `a[i]` code go through.
- `check/expr/member.rs:395` — a **bare** `Get`, but only for the kinds where
  `typed_element_any_read` declines: the 64-bit (`bigint`) kinds and any kind
  with no `getAny`. None of those has a `builtin_desc` row, so the rule never
  fires on them and nothing is lost.
- `numeric_literals.rs::narrow_js_number` — **this is the one that produces the
  refused shape**, and it was not in the task's list: it undoes the widening
  when the consumer wants the integer element type, leaving a bare `Get` or a
  `conv` to an integer kind. A direct `zun:core` `u8ArrayGet(view, i)` typed
  `: u8` is the same shape.

Two sites the task listed are not producers at all: `check/stmt/declarations.rs:38`
is a predicate about numeric views, and `check/builtins/typed_array.rs:30` reads
the element type only as `typedArrayFind`'s result type.

**Census cost: zero.** 175 loops / 25 methods / 118 osr-enter / 20 osr-skip, all
four identifier lists byte-identical to the baseline, because every typed-array
read in `analytic.ts` is in a numeric context and therefore widened. The cost
landed instead on three `equivalence_buffers_and_views` tests that read through
`zun:core` with the element type as the return type; their readers now return
`number`, which is the shape Tier 1 lowers, and
`equivalence_jit_eligibility::an_integer_element_read_without_its_conv_is_refused`
holds both halves of the rule.

**NEW OPEN, found while fixing this: `f64ArrayGet` answers `NaN` where Tier 0
answers `undefined`.** `Float64Array`'s element already is a `number`, so the
checker emits no `conv` and there is nothing to turn Tier 0's `undefined` into
`NaN`: `console.log(a[4])` prints `undefined` interpreted and `NaN` compiled.
Deliberately **not** closed here. Extending the rule to it would refuse *every*
`Float64Array` element read rather than narrowing one, and the honest fix is the
bounds guard with a deopt exit that the old `#[ignore]` on
`typed_view_out_of_range_reads_match_tier_0` already named. `Float64Array` is
therefore the one kind still on the weaker `check_conv_only` in
`equivalence_negative_index.rs`; the integer kinds moved to the full `check`.

### FIXED (batch 3, case 10r): an OSR region no longer needs its virtual call's static callee compiled

Closes the residue named in "an OSR region's virtual-callee gate is name-based"
above. `Jit::prepare_region_callees` (`crates/zun_codegen/src/lib.rs`) required
the **static** callee of a region's `CallVirt` to be eligible and compiled, even
with a bridge configured, on the reasoning that the receivers of its own class
hold its slot. Since `98f4fd8e` the call site tests the slot, so a null slot is a
cold path into the interpreter rather than a call into address zero — which is
exactly what the whole-method rule already relies on (`CalleeKind::VirtualStatic`
in `eligible::analyze`, relaxed in `66df8fca` while this OSR path was left
conservative). The gate is now the same one: with a bridge the static callee must
be **marshalable** by the packed-value ABI (`eligible::bridge_marshalable`, now
`pub(crate)`), not compiled. Without a bridge the refusal stands, and the loop
above it has already issued it — a null slot is only safe where there is a cold
path to take.

**Census: 175 → 170 `[jit] loop`, 118 → 123 `osr-enter`**; methods (25) and
osr-skip (20, same breakdown) unchanged, and every changed line accounted for.
The five lines that left `[jit] loop` all carried the exact message this change
deletes ("the static callee of a virtual call in the loop is not compiled") and
all five reappear as `osr-enter`: `<closure@20031@arrow>@0x002e`,
`<closure@41116@arrow>@0x0086`, `<closure@41815@arrow>@0x0086`,
`<closure@63750@arrow>@0x00c9`, `<closure@68019@arrow>@0x009e`. Each region was
disassembled and each contains a `callvirt` between its header and its back edge
(at `0x004D`, `0x0098`, `0x009C`+`0x00AC`, `0x00E5`, `0x00B0`) — checked, not
assumed.

`jit_bridge::tests::a_loop_calling_an_uncompiled_virtual_method_stays_interpreted`
asserted the old behaviour on its own stale premise; it is now
`..._runs_natively_through_the_bridge` and asserts the loop runs natively **and**
still answers as Tier 0 does.

### PARTLY FIXED (batch 3, case 7b): five of the seven name-keyed sites now read one declaration

The seven sites are listed under the `call.builtin` entry above. What was
verified first, per site, is whether an exact descriptor-keyed equivalent exists:

1. **`callvirt_is_non_overridden`'s 24 String method names — NOT converted, and
   it is not a descriptor question.** These are managed `String` **class**
   methods reached by `CallVirt`; there is no dispatch id and no `builtin_desc`
   row for them. The list that would make it one definition is
   `translate::strings::op_call_string`, whose own match has **21** names.
   **The two lists disagree:** eligibility admits `toInt`, `toFloat` and
   `toBoolean`, which `op_call_string` does not lower, so such a `CallVirt` falls
   through to the generic vtable path, `read_body` on a bodyless extern fails and
   the method is reported as "translation failed" — a lost method, not a wrong
   answer. Sharing one list would therefore **change behaviour** for three names
   and needs its own judgement. Left in place, recorded here.
2-5. **`pushes_any`, the array-iterator write check, `unbox_any_use_rejection`'s
   two `CallBuiltin` arms, and the translator's dispatch — converted.**
   `declare_hand_lowerings!` in `builtins_table.rs` declares each hand-lowered
   builtin once and generates the `HandLowering` shape, the name list the
   invariant test walks, and the `name -> shape` lookup. `op_call_builtin` and
   all four eligibility checks now match on shape variants, so
   `crates/zun_codegen/src/translate/builtins.rs` and the four checks in
   `eligible.rs` contain **no builtin name literals**. Every query asks for
   exactly the set it asked for before, variant for variant, so the conversion is
   behaviour-identical by inspection as well as by measurement.
6. **`is_hand_lowered` / `HAND_LOWERED_BUILTINS` — converted.**
   `is_hand_lowered(name)` is `hand_lowering(name).is_some()`, and the const is
   generated by the same macro, so it cannot fall out of step with the lookup.
   `has_specialised_lowering` is unchanged and remains the one definition
   eligibility and the translator share.
7. **`builtin_desc(name)` — NOT converted, and should not be.** The only other
   key available is the dispatch id, which is a **position in
   `zun_natives::MODULES`** — the drift entry two bullets above this one
   ("`call.builtin` carries a raw table index") is precisely about that position
   being load-bearing. Keying the lowering table on it would deepen that item,
   not close it. A single name-keyed lookup is not the drift; *several* name
   lists were, and five of them are now one.

**Census identical on all four counts** (170 / 25 / 123 / 20 with the same skip
breakdown and byte-identical identifier lists), as required: 7b changes nothing
observable.

**NEW OPEN, surfaced by the conversion: `pushes_any` under-reports two hand
lowerings.** Now that the shapes are named it is visible that `mapClear` /
`setClear` push `AnyConst::Undef` and `<kind>ArrayGetAny` pushes an `any`
(`emit_typed_array_get_any` ends in `push_any`), while `pushes_any` answers
`false` for all three — it names only `MapGet` and `ArrayIteratorNext`. The
predicate decides what a `null` is compared with, so the reachable consequence is
a mis-shaped `null` comparison against the result of `clear()` or of an
out-of-view `GetAny`. **Not changed here**, because fixing it is a new judgement
about those natives and this case had to be observably inert; it is written down
so the next pass does not rediscover it.

### FIXED (batch 4, cases 1-3): an OSR entry no longer refuses a loop over a representation the region cannot observe, and a refusal it keeps is paid once

Three commits against one theme: `JitHook::try_loop_osr`'s local-kind gate
(`crates/zun_vm/src/jit_hook.rs`) refused a loop because the interpreter's
representation of a local disagreed with the kind the compiled OSR entry
declares, and the refusal was **not cached**, so the whole OSR parking setup in
`Interp::loop_backedge` was paid on every back-edge before being turned away.
A refused loop was therefore measured at about **3x slower than plain
interpretation** — not merely uncompiled, actively worse than Tier 0.

The cost of the general case, A/B/A on a release build:

```
let zzq7 = 0;
for (let i = 0; i < 2_000_000; i++) { zzq7 = zzq7 + i; }     //  105 ms
const laterNumeric = 1.5;        // one line the loop never touches: 1603 ms
```

**673x from a declaration after the loop**, because the slot of `laterNumeric`
holds `Value::Void` while the loop runs and `packs_into(Void, Num(F64))` is
false. `<main>` essentially always has a later numeric local. After case 1 the
same probe is 119 ms, inside the spread of the version without the extra line.

**Case 1 — a `Void` slot the region never names.** Codegen now exports, per OSR
entry, which locals the compiled region reads and which it writes
(`eligible::region_local_use`, stored on `OsrEntry` and read through
`Jit::osr_region_locals`). It is a read over the already-decoded body across the
region's own byte range: `LoadLocal` and `StoreLocal` are the only opcodes that
carry an `Operand::Local`, so the set is exact. A `Void` slot of a numeric or
boolean kind that the region never *references* is packed as a zero word and
restored to `Void` on every exit path. **The rule must not be widened to a slot
the region reads**: a hoisted `var` read inside the loop would then see `0` where
Tier 0 shows `undefined`. That constraint is written at the decision
(`SlotRelax`, `slot_relaxation`) and pinned by
`jit_hook::slot_relaxation_tests::a_void_slot_the_region_reads_is_refused`.
Census: **170 / 25 / 123 -> 128 / 20 -> 15**, the five `Void`-against-`Num(F64)`
lines moving to `osr-enter` with identical identifiers and nothing else changed.

**Case 2 — an object-tagged `Any` where the entry declares `Object`.** Tier 0's
`mapNew`/`setNew` return `Value::Any(Any::object(..))` while the JIT's row for
the same native declares `JitKind::Object`. The two tiers disagree only about
the wrapper, never about the word, and this was settled by reading rather than
probed: `Any::object(address)`'s payload *is* the managed heap address
(`zun_core::any_value`), `pack_value` for `Object`/`Array` is
`v.as_object().addr()`, and `Value::as_object` unwraps an object-tagged `Any` to
`Obj::from_addr(payload)` — the same `u64`. Rooting is the same mechanism:
`any_abi::collect_native_roots` roots an `Object`-kinded word as
`Obj::from_addr(word)`, and for an `any` carrier `append_managed_root` roots the
payload of the one managed tag (`AnyTag::MANAGED_REFERENCE == AnyTag::Object`)
as the same `Obj`, into the same `RootArray`. Inside the region the slot is an
`Object` value and gets `declare_value_needs_stack_map` like any other.
The relaxation additionally requires the region **never to write** the slot, so
the out word is the same object (relocated or not) and re-wrapping it in
`Any::object` on exit reproduces Tier 0's value exactly instead of guessing
which wrapper a `stloc` would have left. Census: **170 / 25 / 128 -> 141 /
15 -> 2**, the thirteen `Any`-against-`Object` lines moving to `osr-enter` with
identical identifiers.

**Deliberate deviation from the brief:** the arm went into `slot_relaxation`,
not into `packs_into`. `packs_into` is shared with `try_call`, the whole-method
entry path, which has no region information and therefore no soundness argument
for the exit representation; an arm there would have relaxed that path silently.

**Case 3 — a repeated local-kind skip is cached.** `OsrLoopStats` gained
`local_kind_skips`, a **consecutive** run reset to 0 on every successful
transfer, and a *sibling* policy `should_reject_for_local_kinds` /
`LOCAL_KIND_SKIP_LIMIT = 8` beside `should_demote` / `DEOPT_DEMOTION_MIN_DEOPTS`.
A sibling rather than an extension of the existing predicate because the input
has a different shape: a deopt is a completed native run, so a ratio over
`transfers` is meaningful, while a local-kind refusal never completes anything
and never appears in `transfers`. **The figure 8 is chosen, not measured**, like
`DEOPT_DEMOTION_MIN_DEOPTS`; it must be above 1 because a representation can
legitimately settle after the first iterations, and after demotion the worst case
is Tier 0 plus 8 refusals. The two remaining `Str`-against-`Other` skips
(`packs_into`: "a string would be interned on every call") are a deliberate
refusal and are left in place; they now cost 8 back-edges instead of all of them.
Census: unchanged, by design — the `osr-skip` line is still reported once per
loop, on the first refusal, and now states the policy rather than the outcome so
that one deduplicated line stays true whether or not the limit is reached.

## A bridged result: the method gate is looser than the region gate

`Math.random() + 1` in a plain function is **admitted** by
`eligible_methods_bridged`, while the same `a += Math.random()` inside a loop is
**refused** by `loop_region_rejections` with

```
a bridged builtin result without a lowered consumer (Some(AddF64))
AddF64 on an any operand
```

Both verified at `a49f44d8`: the method form is in the eligible set
(`crates/zun_codegen/tests/dynamic_access_eligibility.rs` exercises the API), the
loop form prints those two lines under `ZUN_JIT_TRACE`. Not explained. The two
paths run the same `any_operand_forms_rejection` body, differing only in the
`within` range and `relational_deopt`, neither of which should matter for a
`CallBuiltin` consumer check -- so one of the two is wrong and I do not yet know
which.

The cost of the looser one is a wasted compile, not a wrong answer: the
translator keeps real kinds on its own stack and refuses independently
(`refuse_any_operands`, the `stloc`/`ret`/join arms). For a whole method that
refusal is cached against the failing member **and** the requesting entry rid, so
a mis-admitted callee also takes its caller off Tier 1.

Found while retiring the stale `a_dynamic_result_still_needs_a_lowered_consumer`
fixture (below). Deliberately not frozen into a test: asserting today's
whole-method answer would cement whichever side is the bug.

## The stale test that said a bridged `addAny` is refused

`a_dynamic_result_still_needs_a_lowered_consumer` sat red on `main` and is now
retired. Its premise was that `acc + o.s` on an `any` accumulator is an `addAny`
builtin with no Tier 1 lowering. `addAny` is declared `[Opaque, Opaque] ->
Opaque` (`crates/zun_natives/src/collections.rs:1493-1499`), so the generic
bridge lowers it, and its result meets an `any` local -- a legitimate consumer.

The dates settle it: the fixture was last touched on 2026-12-01 (`aa7406ca`),
the generic bridge landed on 2026-12-09 (`cf070391`) without updating it. So the
method became legitimately eligible and the assertion was simply left behind.
Rewritten to assert that, with the history in the comment so it is not read as a
regression later.

## `seal_all_blocks` at the end, against the stated invariant

`CLAUDE.md` says: "Seal every block exactly once; loop headers are sealed only
after the back-edge." The translator instead calls `self.builder.seal_all_blocks()`
once at the very end (`crates/zun_codegen/src/translate/mod.rs:1241`). Sealing
late is not *incorrect* -- `cranelift-frontend` tolerates it -- but it is not what
the invariant says, and it has a measurable consequence.

Found by a design analysis of the 0.48 ns residue in `8dbced47` (read line by
line, not probed): because the header is sealed in creation order, a reference or
`any` local read inside the region gets a header block parameter, and the
back-edge lookup then lands in a still-unsealed body block and keeps it. The
result is a redundant `h = phi(entry, h)`. `remove_constant_phis` would delete it,
but the safepoint spiller runs first, inside `finalize`, and the GC-rooted `obj`
word is live across the back-edge poll's cold call because branch arguments count
as live. So the loop executes a `stack_store` at the top of the header and a
`stack_load` before the back-edge: a loop-carried recurrence through memory beside
the `addsd` chains.

**Measured, attribution not:** the floor row is 1.34-1.40 ns with an `any` bound
and 0.85-0.92 ns with a `number` bound, both reaching 171 refused loops. The
~0.48 ns gap is consistent with store-to-load forwarding (5-6 cycles) against a
4-cycle `addsd` recurrence, but no CLIF was dumped and no counter was read, so
the gap is not yet *shown* to be this. On a core with memory renaming the
attribution would be wrong.

**Two cheap checks before anyone acts on it:** dump `ctx.func.display()` for the
floor region and look for `stack_store` at the header top and `stack_load` before
the back-edge jump; and, for measurement only, disable the
`declare_value_needs_stack_map` at `mod.rs:217` and re-run the floor row alone.

**Two candidate fixes, neither attempted.** Narrow: in region mode, for a slot
`RegionLocalUse` reports as never written, have `LoadLocal`, `load_any_local` and
`store_osr_locals` use the entry-block values directly instead of SSA variables --
semantically identical, since the region contains no `def_var` for it, and the
entry values are already declared rooted. Principled: seal each block as the walk
passes its last predecessor, which is what the invariant actually asks for, covers
whole-method translations too, and is riskier because every predecessor must be
known exactly. Either needs the equivalence suite under `ZUN_GC_STRESS`.

**Deliberately not done now.** It is worth at most 0.48 ns per iteration on loops
that read a reference or `any` local -- 1.5x at the floor, under 1% of a median
41x row -- while 171 loops are still refused and a refused loop costs ~210 ns per
iteration. Recorded so it is not rediscovered, and so the invariant's violation is
written down next to its cost.

## Two regex divergences from node, observed not yet attributed

Both reproduce at `684a47fe` against node 24, verified side by side:

```
new RegExp("").source        zun ""                            node "(?:)"
"x\u{1F600}y".match(/./g)    zun ["x","😀","","y"]              node ["x","\ud83d","\ude00","y"]
```

The second is the interesting one. Without the `u` flag, `.` matches a single
UTF-16 code unit, so node yields the two surrogate halves as separate matches.
Zun yields the astral character whole **and then an empty string**, so the match
count is right by accident while two of the four elements are wrong. The empty
piece suggests the surrogate halves are matched individually and then re-paired
somewhere above the matcher, leaving a zero-width match behind.

`tests/regex/regexp-object-protocols.ts:60` already asserts `(?:)` for the first
one, but that fixture dies earlier on
`Object.getOwnPropertyDescriptor(...).get` being undefined, so the assertion is
never reached and the conformance counts do not see either of these.

Surfaced while gating `684a47fe` (the regex engine sharing). **Believed
pre-existing but not proved:** both are outside the lines that commit changed --
it converts a per-match clone into a borrow and shares what is a pure function of
`(source, flags)` -- and the strict per-fixture conformance set was identical
before and after. Proving it needs a release build at `5fa260ce`, which was not
spent. The astral path is the one that touches the `fallback` twin machinery
`684a47fe` moved, so it is the one to check first if that belief turns out wrong.
