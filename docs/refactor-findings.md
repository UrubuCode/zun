# Refactor findings

Pre-existing issues surfaced during the pure-refactor reorganization (files →
submodules, giant-function splits). The refactor itself changes no behavior;
this file records defects found along the way so they are not lost. Each entry
is marked OPEN or FIXED (with the commit that fixed it).

Discovered 2026-11-06 during the `oxc.rs` and `zun_ilgen` reorganizations.

## crates/zun_syntax/src/oxc/ (the OXC → HIR adapter)

- **FIXED** — Duplicate, unreachable `Expression::Super` match arm in
  `convert_expression` (caused 3 "unreachable pattern" warnings).
- **FIXED** — Unreachable `_ =>` arms in the binary-operator and
  compound-assignment `AssignmentOperator` matches (all operators are already
  covered, so the catch-all is dead).
- **FIXED** — `convert_block_statement` is dead code (never called).
- **FIXED** — `prev_start = 0usize` is assigned and never read.
- **FIXED** — A doc comment ("Convert a single OXC class declaration…") sits on
  the `PRIVATE_SCOPES` `thread_local!` instead of on `convert_class_declaration`
  (caused an "unused doc comment" warning).
- **FIXED** (commit `8e259c2a`) — `static COMPUTED_FIELD_COUNTER`
  (class.rs), `static DESTRUCTURE_TEMP` (destructure.rs) AND `YIELD_STAR_COUNTER`
  (thread-local, mod.rs, never reset) generated synthetic temp/field names
  (`__cf`/`__ck`, `__zd`, `__fa_`/`__ys_`) that were **not deterministic** across
  multiple compiles in one process / across threads. Harmless for the
  conformance oracle (one program per process) but a latent bug for any
  multi-compile host (eval, a watch server). Fix: all three are now thread-local
  `Cell<u32>` (mirroring the existing `YIELD_STAR_COUNTER` style) and reset to 0
  at the top of `parse_subset` (next to the existing per-compile resets).
  Behavior-preserving on the single-compile path. A regression test
  (`synthetic_names_are_deterministic_across_repeated_compiles` in
  `tests/class_field_defaults.rs`) compiles source with a destructuring binding
  plus a computed class field twice and asserts the programs are identical.

## crates/zun_interp (interpreter)

- **FIXED (commit `09144837`)** — latent correctness bug (NOT a refactor
  artifact). In
  `call_inner`, the `Opcode::Call` MemberRef/external path rebinds
  `let body = read_body(&callee.code, …)` (~lib.rs:2012), shadowing the current
  frame's `body`. When the callee returns `Err(RunError::Thrown(exception))`,
  the handler (~lib.rs:2031) calls
  `route_exception(&body, &mut stack, &mut pc, next - size, &exception)` using
  that **shadowed callee-module `body`**, so a thrown exception from a
  cross-module member call is routed against the *callee's* handler table and
  pc arithmetic instead of the current method's try/catch/finally. Every other
  call arm routes against the correct outer `body`. A real bug for cross-module
  calls that throw. FIX: the shadowed binding is renamed `callee_body` (used
  only for its `param_count`); the `route_exception` call now routes against the
  current frame's outer `body`. Regression test
  `cross_module_member_call_throw_routes_to_caller_catch`
  (`zun_interp/src/method_tests.rs`) links two modules (`app` imports `core`),
  has `app.main` wrap a throwing `core.boom()` in try/catch, and asserts the
  catch runs (returns 7, prints 42). Fails before the fix (the throw escapes).
- **FIXED (commit `6f73b48b`)** — `fn value_object` (collections/runtime_iter.rs)
  was a byte-for-byte duplicate of the `object` free fn in `collections/mod.rs`.
  Converged on the single `pub(super) fn object` in `mod.rs`: the duplicate
  `value_object` is deleted and its callers (`runtime_iter.rs`, `generator.rs`,
  `array_construct.rs`) now call `object(...)`. Pure dedup, behavior-identical;
  covered by the existing green `zun_interp` suite.

## Goal phase status — verified against the tree at HEAD (2026-11-07)

- **Phase 1 (3 latent bugs): DONE.** Two have fail-before-fix regression tests
  (see the section below); the third (`value_object` dedup, `6f73b48b`) is a
  behavior-identical de-duplication with no dedicated test by design.
- **Phase 2 (native parser retirement): DONE & verified.** `crates/zun_syntax/src/`
  contains only `ast.rs`, `lib.rs`, and `oxc/`. A workspace-wide grep for
  `parse_native` / `native_parser` / `parser_helpers` finds nothing; the only
  `class_field_defaults` hits are an unrelated runtime state `HashMap` in
  `zun_interp` (class field default *values*), not the retired parser file.
- **Phase 3 (static monomorphization): PARTIAL.** `prove.rs` analysis +
  `specialize.rs` emission with a soundness gate are in; the metric is now
  reproducible (two committed harnesses). The remaining lever, partial
  specialization (relax `BailReason::AnyArgument`), is proposed and **awaiting
  user approval** — it is the only un-gated path left that moves the metric.
- **Phase 4 (typed Array/Map/String floor): SLICE A done.** Shared string core
  `crates/zun_core/src/string_ops.rs` (12 pub fns) landed (commit `9c975def`).
  Slices D (GC kind-tag) and E (string representation) are **deferred by the
  user** (touch the GC object model / frozen string layout).
- **Phase 5 (Tier0 type feedback): foundation done.** `crates/zun_interp/src/
  feedback.rs` (12 pub fns) hooked on the slow/miss path in
  `collections/dynamic_call.rs`, env-gated (commit `d665ab1e`). Further hardening
  is downstream of the phase-6 decision.
- **Phase 6 (speculative Tier1 + deopt): surveyed read-only only.** Needs user
  decisions on the feedback→JIT flow and the bridge Any-carrier ABI (JIT ABI is
  a conditioned category).
- **Option B (metadata marking + verifier pairing for phase 3): proposed,
  awaiting approval** (touches the `.zm` contract).

Everything marked awaiting/deferred is gated on an explicit user decision under
the goal's propose-before-change conditions for the `.zm`/JIT/GC/string-layout
categories; none can be done unilaterally.

## Phase 3 partial specialization — IMPLEMENTED, flag-gated off (2026-11-07)

Approved by the user with conditions. Landed in commits `6bbc2bf0` (sema + gates)
and `476d43b3` (`zun prove --partial`).

- **What it does.** Relaxes the all-or-nothing `BailReason::AnyArgument`: a
  parameter that is one concrete type at some intra-module call sites and `any`
  at others becomes a candidate. The concrete sites route to the typed twin; the
  `any` sites keep calling the generic. Sound without a guard — `route_call`
  already requires an exact per-site type match, so an `any` argument never
  selects a concrete twin, and the generic always remains.
- **Flag.** `ZUN_PARTIAL_SPEC` env (mirrors `ZUN_FEEDBACK`), **off by default**.
  `check_specialized_partial` / `prove_program_with(.., true)` /
  `zun prove --partial` force it on for tests and measurement. No `.zm` change:
  the twin is an extra MethodDef, verifier pairing via the existing mechanism.
- **Before/after (prelude scale, `prove_prelude_scale.rs`).** partial OFF:
  candidates=5, any-argument bails=8. partial ON: candidates=12 (+7), all 8
  any-argument bails cleared, 1 became no-concrete-param; the 26 any call sites
  stay on the generic (that is `any` remaining the expensive exception).
- **Emitted vs candidates.** Over the raw prelude corpus, emission is 0: the 5
  non-partial candidates are already fully typed (skip), and the +7 partial
  candidates are rejected by the conservative emission gate on library bodies.
  Emission + routing is validated end-to-end by the sema gate test (one twin
  emitted, concrete site routed, `any` site kept on the generic).
- **Gates (all green).** 8 sema gate tests (positive route-split + negative
  soundness: read-as-value, closure capture, reassignment rejected, default
  param, eval/`new Function`, dynamic import); interp==JIT equivalence with the
  flag ON 221/221; round-trip + verifier load of a specialized module
  (byte-stable); hot-path bench unaffected (flag off → hot path byte-identical).
- **Pending to flip the default:** the user wants the compile-path emitted count
  and conformance re-checked once there is a corpus that actually emits twins
  (library bodies do not); phase 6 is explicitly deferred until phase-5 feedback
  numbers are gathered.

## Phase 5 feedback census over the conformance corpus (2026-11-07)

Item 2 of the user's decision: wire the Tier0 feedback into the corpus and
report how polymorphic the residual dynamic `any` is, to decide phase 6. Method:
ran every `tests/**/*.ts` fixture through `zun prove --runtime` (feedback on),
aggregated each recorded dynamic `any` call-site as monomorphic (every
receiver/arg histogram has one distinct tag) vs polymorphic (any histogram has
>1 tag or overflowed). Measured on the default compile path (partial spec off;
emission over these small/library programs is ~0 either way, so the flag does
not move the dynamic picture).

- fixtures: 85 ran (82 error/timeout — the same ones that fail conformance).
- **dynamic any call-sites: 1388 total — 1377 monomorphic (99.2%), 11
  polymorphic (0.8%).**
- **dynamic any calls observed: 311,980** (the residual `any` dispatch volume).
- The Rust hot-path microbenches are fully-typed loops with no dynamic `any`,
  so they record nothing — the typed floor already carries them.

Phase-6 reading: residual `any` dispatch is overwhelmingly **monomorphic at
runtime** (99.2% of sites, and the 311,980 calls are dominated by them). A
speculative Tier1 monomorphic specialization with a cheap guard + deopt would
therefore hit its fast path almost always (guards rarely fail), which is a
strong signal that phase 6 is worth doing. Decision is the user's.

## Typed floor is slow — two root causes, measured (2026-11-07)

Triggered by the phase-5/6 time study. A "typed" `const s: string;
s.charCodeAt(i % 26)` loop ran at ~11 µs/iter in debug; release 5-run medians
(startup subtracted via a 0-iteration twin) isolate two independent defects.

Release medians (2M iterations, `target/release/zun.exe`, startup ≈ 63 ms):
- arith loop (`acc += i % 26`) **in `main`**: ~304 ns/iter.
- same arith loop **in a called function `hot()`**: **~6.4 ns/iter** (JIT speed).
- `s.charCodeAt(i % 26)` in `main`: ~987 ns/iter; in `hot()`: ~1003 ns/iter.
- `any` `s.charCodeAt`: ~1151 ns/iter.

**Root cause 1 — module entry (`main`) is not JIT-compiled.** The identical hot
loop runs ~48× faster in a called function than in `main` (6.4 vs 304 ns/iter),
so top-level/module-entry code runs on the Tier0 interpreter. Hot work written
directly in `main` never tiers up.

**Root cause 2 — `String.charCodeAt` has no typed JIT path for a realistic
index.** Even in a JIT-able function and with a statically-typed `string`
receiver, `charCodeAt` lowers to the dynamic `call.builtin 354`
(`collections::stringMethod`, member name pushed as a string, result boxed then
unboxed) — ~1000 ns/call regardless of container. Reason
(`check/expr/mcall_string.rs:135`): the typed native (`managed_methods.rs:152`,
index `U64`) is used only when the index `is_int()`, but loop counters and
arithmetic are `f64` (number), and even a bitwise `i & 15` is `conv`-ed back to
`f64` before the call. It is intentional (comment lines 133-134: the integer
native cannot express JS out-of-range NaN/undefined — the same open typed-OOB
finding). Net effect: typed char-access is only ~19% faster than `any` because
both take the same dynamic path; the typed string floor is effectively absent
for char-access.

**Decision impact.** Per the user's rule, the typed floor must be fast before
phase 6 is worthwhile: phase 6 would speculate a guard onto a "typed" path that
today is itself dynamic. Priorities surfaced (not implemented): (1) make
module-entry/`main` JIT-eligible or move its hot body onto a tierable method;
(2) give `String.charCodeAt`/`charAt`/`codePointAt` a typed JIT path for `f64`
indices (coerce + bounds-check producing JS NaN/undefined), so a typed string
receiver leaves the dynamic `stringMethod` builtin. Measurement programs live in
the session scratchpad; nothing here was committed as a fix.

## Tiering/OSR + interpreter base cost — deep diagnosis (2026-11-07)

Follow-up time study (release, 5-run medians, startup subtracted). Per-iteration
over 2M, `acc += i % 26`:
- in a called function `hot()`: **~6.4 ns/iter** (Tier1 native).
- in `main`, eligible (no `print`): **~438 ns/iter** (interpreter).
- in `main` with a trailing `print`: ~304 ns/iter (interpreter).
- `hot()` with a `print` *inside* the loop: ~2160 ns/iter (interpreter).

**Finding 1 — OSR (interp→JIT) is not wired into the run path.** The machinery
exists: the interpreter calls `hook.on_backedge_state` on every back-edge
(`lib.rs:976-1015`), `JitHook` keeps per-loop back-edge counters with
`DEFAULT_THRESHOLD = 2` and builds `OsrRequest`/`OsrSnapshot`s, and codegen has
`zun_jit_osr_poll`. But the only callers of `take_osr_requests` /
`take_osr_snapshots` outside `#[cfg(test)]` are tests — nothing in
`run_with_eval_host` / `execute_*` drains or applies them. So a method that
starts on the interpreter never transfers to native mid-loop. The entry method
`main` is always interpreted, so a hot loop written at top level never tiers up
(~438 vs ~6.4 ns, ~68×). `zun_jit_osr_poll` only replenishes the counter of a
loop already running in Tier1. This matches the predicted "separate function
fast, main slow ⇒ missing OSR."

**Finding 2 — a non-eligible `CallBuiltin` disqualifies the whole method.**
`eligible.rs:115` only admits `CallBuiltin` for date/math/collection/allocation/
string builtins; `print` is none, so any method containing `print` (or other IO)
is JIT-ineligible and runs entirely interpreted (hot+print = ~2160 ns/iter).

**Finding 3 — interpreter base cost ≈ 20-23 ns/opcode.** The arith loop body is
pure f64 (ldloc/const.f64/cmp/br/rem.f64/add.f64/dup/stloc/pop), ~18-20
opcodes/iter, with **no** box/unbox, allocation, name lookup, or Value clone.
The cost is structural (`lib.rs:554-564`): every instruction re-runs
`decode_one(&code[pc..])` (byte re-parse, no decoded cache) plus two frame
bookkeeping writes (`active_frame`, `call_stack` `frame.pc`) before the match;
each back-edge also runs `poll_gc` + the hook. Re-decode + bookkeeping dominate.

**Finding 4 — charCodeAt under JIT (in a JIT-able `hot()`):** typed-declared
string ~1003 ns/iter vs `any` ~2766 ns/iter (~2.75×). Both are dominated by the
non-inlined dynamic `call.builtin 354` (`stringMethod`) with box/unbox; the typed
U64 intrinsic is never used for an f64 index, so even "typed under JIT" is ~1 µs.

**Evidence-backed priority (user's provisional order, not implemented):**
1. Get the JIT into loops: wire interp→JIT OSR (machinery exists, unused) and/or
   compile + natively enter the entry; revisit the `print`/CallBuiltin cliff.
2. Interpreter base cost: pre-decode/cache instructions, trim per-op bookkeeping.
3. Typed string intrinsics for f64 indices (proposal A).
4. Int narrowing (proposal B).
5. Phase 6 only after the above.

## Typed-floor / JIT defects — enumerated, with two measurements (2026-11-07)

### The four defects (file:line + numbers)
- **D1 — OSR interp→JIT is not applied in the run path (only in tests).** The
  interpreter raises back-edges (`zun_interp/src/lib.rs:976-1015`
  `on_backedge_state`), `JitHook` counts them (`zun_vm/src/jit_hook.rs:23`
  `DEFAULT_THRESHOLD=2`, `:50-52` request/snapshot buffers) and GC can rewrite
  the snapshot roots (`:148` `take_valid_osr_snapshots`), but the only callers of
  `take_osr_*` outside `#[cfg(test)]` are tests. Result: the entry `main` and any
  method that starts interpreted never tier up mid-loop. Same arith loop: ~6.4
  ns/iter in a called function vs ~438 ns/iter (eligible) / ~304 ns/iter in
  `main` (~48-68×).
- **D2 — a non-eligible `CallBuiltin` disqualifies the whole method.**
  `zun_codegen/src/eligible.rs:115` admits `CallBuiltin` only for string/
  collection/math/date/allocation builtins; everything else (print, the
  dynamic-`any` core ops, class setup) makes the method JIT-ineligible.
- **D3 — `charCodeAt` (and the char-access family) with an f64 index falls into
  the dynamic `stringMethod` builtin (354).** `zun_sema/src/check/expr/
  mcall_string.rs:135` gates the typed native on `is_int()`; loop counters and
  arithmetic are f64, and even `i & 15` is `conv`-ed to f64, so char-access on a
  statically-typed string takes the same dynamic path as `any` (~1 µs/call).
- **D4 — the interpreter re-runs `decode_one` per instruction, no pre-decode.**
  `zun_interp/src/lib.rs:554-562`: each executed instruction re-parses its bytes
  and writes two frame-bookkeeping fields before the match. Base cost ≈ 20-23
  ns/opcode on a box/alloc-free arith loop.

### Measurement A — why builtin 354 (`stringMethod`) costs ~1 µs even under JIT
Path: JIT does not inline it — it is an out-of-line native call. Inside
(`zun_interp/src/collections/string_num.rs:140-155` →
`zun_interp/src/string_dyn.rs:124`): per call it unboxes the receiver `Any`,
**clones the member-name string** (`name.clone()`), **dispatches by string-name
`match`** over all String methods, clones the args, builds a fresh `Value::Str`,
and **boxes the result into the GC heap** (`box_any`, an allocation); the caller
then `unbox.any` + `conv`s. A typed intrinsic (direct charCodeAt on a known
string, f64 index, raw f64 result) would be a few ns inline with none of this.

### Measurement B — JIT eligibility census (bridged) over the corpus
105 fixtures compiled; 45,924 methods-with-body (inflated: the prelude links into
every module — read the ratios, not the absolute counts):
- eligible 4,825 (**10.5%**); rejected 41,099 (89.5%).
- rejected carrying a `CallBuiltin`: 27,141 (66%); throw/rethrow 3,231; castclass
  654; callindirect 419.
- rejected with a `CallBuiltin` and **no** throw/cast/indirect (D2 upper bound):
  **23,390 (~57% of rejected)**.
- top blocking builtins in rejected methods: `addAny`, `globalSet`,
  `dynamicCall0/1`, `classSetFieldDefault`, `realmDescriptor`, `typeofAny`,
  `looseEquals`, `numberCoerce`, `stringCoerce`, `classSetMethod` — the
  dynamic-`any` core ops and class setup. So D2 is the single largest eligibility
  lever. (Measurement: `zun_codegen/tests/zz_eligibility_census.rs`, ignored.)

### Design proposals (NOT implemented — one PR each, flag-gated for JIT/GC)
- **D2 (priority 1) — bridge unsupported builtins instead of disqualifying.**
  Lower a nonlisted `CallBuiltin` to a slow call into a `zun_jit_call_builtin`
  thunk that runs the interpreter's native dispatch, with a stack map at the call
  (precise GC roots) and the result marshaled back — the exact analogue of the
  existing direct-`Call` bridge (`eligible_methods_bridged`). Files:
  `zun_codegen/src/eligible.rs` (stop hard-disqualifying when a builtin-bridge is
  available), `translate/mod.rs` (lowering), `thunks/` (new thunk),
  `zun_codegen/src/lib.rs` (symbol), `zun_vm/src/jit_bridge.rs` (wire to interp
  dispatch). Risk: medium-high — GC safepoint/roots across the call and
  exception propagation back to Tier0 (non-throwing builtins first; throwing
  ones need the exceptional-return channel). Tests: interp==JIT equivalence on
  methods using print/typeofAny/looseEquals/coerce; GC stress with a safepoint at
  the bridged call; a builtin that throws caught in Tier0. Gain: up to ~57% of
  rejected methods become JIT-candidates; unblocks the dynamic-`any` hot methods.
- **D1 — get the JIT into loops; two options.**
  (a) **Enter eligible methods (incl. the entry `main`) natively** instead of
  always interpreting the entry. Files: `zun_vm/src/lib.rs` entry invocation,
  `jit_hook.rs`. Risk: low-medium (entry ABI). Gain: fixes top-level hot loops
  ~48-68× — but only once the method is eligible, so it is paired with D2 (main
  is usually ineligible via `print`).
  (b) **Wire the existing OSR into the run path**: drain `take_osr_requests`/
  snapshots at threshold, rewrite roots, transfer the live frame into a native
  OSR entry. Files: `zun_vm/src/lib.rs`+`jit_hook.rs`, `zun_codegen` OSR entries,
  GC root rewrite (`rewrite_osr_snapshot_roots` exists). Risk: high (mid-method
  frame/root transfer, stack-map correctness). Gain: rescues any loop that heats
  up mid-method regardless of entry.
  **Recommendation: do (a) first** (low risk; with D2 it fixes the measured
  main-loop case with no mid-frame transfer), and keep (b) OSR for a later PR to
  cover loops that only get hot deep inside an already-running method.
- **D3 (proposal A) — typed char-access for an f64 index.** Relax
  `mcall_string.rs:135` to accept `Ty::F64` and route `charCodeAt`/`charAt`/
  `codePointAt`/`at` to a typed native that does ToInteger + bounds-check and
  returns the JS out-of-range result (NaN / undefined / "") as a typed value,
  JIT-lowerable (ideally inline). Files: `zun_sema/src/check/expr/
  mcall_string.rs`, `zun_natives/src/string.rs`+`managed_methods.rs`,
  `zun_codegen` (inline lowering), `zun_interp`. Risk: medium (exact JS semantics
  for fractional/negative/NaN/OOB indices and wtf16/lone-surrogate), no JIT-ABI/
  GC. Tests: conformance char-access fixtures byte-identical to Node;
  interp==JIT; closes the open typed-OOB finding. Gain: the ~99% residual-`any`
  char-access (311,980 calls) leaves the ~1 µs dynamic path.
- **D4 — interpreter body pre-decode cache.** Decode each method body once into
  an indexed `Vec<Instruction>` with precomputed branch targets
  (`decode_all_with_offsets` already gives the offset↔index map), cached per
  method; trim per-instruction frame bookkeeping to call/throw/safepoint sites.
  Files: `zun_interp/src/lib.rs` (run loop + per-method cache), maybe `zun_il`
  (decoded form). Risk: medium (exact semantics, branch-target mapping, cache
  memory). Tests: interp==JIT + conformance unchanged; **mandatory bench** — the
  arith-loop ns/opcode before/after. Gain: removes the per-instruction re-decode
  (the dominant Tier0 base cost); helps everything that stays on Tier0.

Rules (user): one PR per item; flag-gated when touching JIT or GC; interp==JIT
and conformance no regression; bench before/after; phase 6 and Option B remain
suspended; approval item by item.

## D3 — typed f64-index char-access — DONE (option A, interp floor) (2026-11-07)

Scope (authorized): `charCodeAt` / `charAt` / `s[i]` accept a JS `number` (f64)
index with exact JS semantics; audit (not change) the other `is_int`-gated
methods. No JIT-ABI (option A): the typed natives are interp-only this PR; JIT
inlining is the C work, bundled with D2/D5.

- New natives (`crates/zun_natives/src/string.rs`): `charCodeAtNum (Str,F64)->F64`
  (NaN out of range), `charAtNum (Str,F64)->Str` ("" out of range),
  `charIndex (Str,F64)->Str|undefined` (ECMAScript canonical index: non-negative
  integer in range only; fractional/negative/OOB -> undefined). ToIntegerOrInfinity
  via `string_ops::integer_or_infinity` (NaN->0); code unit read lazily with
  `wtf16::encode(..).nth(i)` — no per-call allocation.
- Sema: `check/expr/mcall_string.rs` routes `charCodeAt`/`charAt` with an `f64`
  index to the typed natives (result F64/String, no boxing); an explicit integer
  index keeps the existing U64->U32 native (so a `String` class method declared
  `charCodeAt(u64): u32` still type-checks — the near-regression that proved this
  gate matters). `check/expr/member.rs` lowers `str[i]` to `charIndex` (fixing the
  prior `.at` desugaring, which wrongly counted negative-from-end and truncated
  fractionals), reusing the already-checked index (no double `check_expr`).
- **Semantics: byte-identical to Node** (committed fixture
  `tests/string/char-access-f64-index.ts`): charCodeAt/charAt/`[]` across
  fractional, negative, NaN, ±Infinity, OOB, and a surrogate pair.
- **Perf (release, 5-run median, startup subtracted):** typed `charCodeAt` loop
  **987 -> 497 ns/iter (-50%)** — the dynamic `stringMethod` path (member-name
  clone + name-match dispatch + GC box) is gone, and removing a per-call
  `Vec<u16>` collect (first cut 735 -> 497) took the rest at the interpreter
  level. `hotcc2m` 1.07 s. The remaining cost is interpreter dispatch + the
  out-of-line native call; a further ~90% needs machine-level JIT (C: inline
  bounds-check + `movzx` + `cvtsi2sd`), which needs D1 for `main` and D5 first.
- **Gates:** fmt clean; clippy `-D warnings` clean (touched crates); interp==JIT
  equivalence all green; conformance **83 -> 85 / 168** (one new fixture + one
  previously-divergent fixture now byte-identical; the lone remaining divergence
  is the pre-existing flag-independent `web-streams-encoding`). `cargo test
  --workspace` green except the two `zun_runtime/tests/shared.rs` tests, which
  load the standalone `zun_runtime` cdylib and fail (`-2`) until it is rebuilt
  (`cargo build -p zun_runtime`) — the same stale-artifact ordering quirk as
  `zun_vm.lib`/aot, not a regression. No `.zm` change.

## S6 — heap.strings is append-only and never frees strings (2026-11-07)

**OPEN (do not fix now, recorded per decision).** `Heap::intern_string`
(`crates/zun_gc/src/strings.rs:6-10`) pushes into a `Vec` indexed by a stable
handle and never removes entries; GC compaction does not touch the strings table
(`compact_impl` leaves it alone). So every distinct string interned during a run
is retained for the life of the heap — an unbounded leak that grows with program
runtime (dynamic string creation, `box_any` of strings, etc.). Handles never
reindex, which is what makes the ZStr handle path GC-safe, but the flip side is
no reclamation. Deferred: a future string-table GC (or the WTF-16/handle string
model, option 3) is where this gets addressed.

## C / ZStr string header — plan (3 PRs, approved) (2026-11-07)

Approved layout change behind an opaque `ZStr` so future moves (GC-handle string,
WTF-16) stay internal to it. Sequence: (a) mechanical `Value::Str(ZStr)` +
`heap.strings: Vec<ZStr>`, ZStr wrapping `Rc<str>` with no header, no behavior
change; (b) header `{ascii, len16}` computed once at creation + O(1) interp fast
paths for `length`/`charCodeAt`/`charAt`/`s[i]`; (c) Cranelift inline reading the
header, behind a flag, target `hotcc2m` « 0.1 s. `ZStr` is opaque (private
fields; access only via `From<&str>`/`From<String>`/`ZStr::from` and
`Deref<Target=str>`). JIT (PR c) never offsets into the `RcBox`: it takes
`Rc::as_ptr` and reads a `#[repr(C)]` `StrHeader` at fixed offsets (DST built with
documented unsafe; `triomphe::ThinArc` considered as the thin-pointer
alternative — chosen and documented in PR b/c). `len16` counts each lone
surrogate as one UTF-16 unit (matching `wtf16::len16`); a size past `u32` fails
or takes the slow path, never a silent truncation. `ascii = true` only when
`is_ascii()` proved. Gates per PR: equivalence, conformance, OOB/NaN, the
eligible⟺lowering invariant, and a 100k-linear bench (interp and, for c, JIT).

## D5 — eligible-but-untranslatable methods recompile on every backedge (2026-11-07)

**Latent, pre-existing JIT tiering defect** (found while wiring D3; independent
of it). When a method is JIT-eligible but its body fails to translate, the
failure is not memoized, so the lazy-tiering path retries a full Cranelift
compilation on every interpreted loop backedge.

Mechanism:
- `is_compiled(rid)` is defined as merely "in the eligible set"
  (`crates/zun_codegen/src/lib.rs:953-955` — `self.eligible.contains(&rid)`),
  not "has a finalized body".
- `Jit::define_method` returns `Err` on a translation failure and, by design,
  resets the builder and leaves `rid` **out** of `self.defined`
  (`crates/zun_codegen/src/lib.rs:830-856`); `ensure_compiled` propagates the
  `Err` without recording it (`:787-817`). `rid` stays in `self.eligible`.
- The interpreter raises `on_backedge` on every back-edge
  (`crates/zun_interp/src/lib.rs:976-1015`); `JitHook::on_backedge`
  (`crates/zun_vm/src/jit_hook.rs:390-398`) then sees
  `is_compiled(rid) && !is_defined(rid)` true and calls `ensure_compiled`
  **again** — one failing full compile per iteration.

Measured: a JIT-eligible `hot()` whose body used a builtin with no lowering
entry ran at **10.53 s / 2M iters**, vs ~2.07 s for the clean interpreter
fallback and ~1.55 s once the builtin was removed from eligibility — a ~5× and
~7× slowdown from pure recompilation churn, not wrong output (the result stayed
byte-correct). It bites any method the eligibility predicate admits but the
lowering table cannot translate (an easy `eligible.rs` vs `builtins_table.rs`
mismatch).

**FIXED** (D5 PR): negative-cache the failure. `Jit` gains a `failed: HashSet`
and a per-method `attempts` counter (`crates/zun_codegen/src/lib.rs`).
`ensure_compiled` short-circuits to `Ok(false)` when the rid is cached-failed and,
on a `define_method` error, records both the failing member and the requested
entry as failed. `is_compiled` is now `eligible && !failed` (no longer "merely in
the eligible list"), so the `on_backedge` gate (`is_compiled && !is_defined`)
stops retrying a failed method — it falls back to the interpreter exactly once.
Tests: `failed_translation_is_attempted_once_then_cached` (force an eligible
method whose body has `print` — an unlisted CallBuiltin — to be translated;
assert `compile_attempts == 1` and that 1000 further `ensure_compiled` calls do
not re-attempt) and `every_eligible_builtin_has_a_lowering` (iterate all native
ids: any builtin an eligibility predicate admits must have a `builtin_desc` entry
or be one of the hand-lowered `op_call_builtin` names — fails if `eligible.rs`
and `builtins_table.rs` drift apart). Before/after: the storm measured 10.53 s /
2M iters (~2M recompiles); after, one attempt (unit test) and the interpreter
fallback (~1 s class). The C work (JIT thunks for the D3 char-access natives, +
the shared ASCII fast-path bit) lands with D2 phase 1, the matching JIT-ABI
effort.

## Conformance baseline correction: 83/167, not 84 (2026-11-07)

Measured with the current `target/debug/zun.exe` via `scripts/tests_check.sh`
(`JOBS=2`): **83 pass, 1 Zun-divergent**, identical with `ZUN_PARTIAL_SPEC` on
and off. The divergent fixture is `tests/streams/web-streams-encoding.ts`
(`UnhandledPromiseRejection` instead of the stream output); it fails the same way
with the flag OFF and when run standalone, so it is a **pre-existing,
flag-independent** regression, not caused by partial specialization. The earlier
"84/167" figure predates this binary. OPEN (out of scope here): triage
`web-streams-encoding` separately.

## Phase-1 regression tests — fail-before-fix demonstrated (2026-11-07)

The two phase-1 bugs with dedicated regression tests were verified to fail
against their pre-fix code and pass once restored, non-destructively (revert the
code hunk on the working tree, keep the HEAD test, run, restore — no commit, no
worktree):
- `typed_array_single_any_arg_is_checked_once` (zun_sema): against the pre-fix
  `new_realm.rs` (`4d88c756^`) the arg-count diagnostic is emitted TWICE
  (`left: 2, right: 1`); passes at HEAD.
- `cross_module_member_call_throw_routes_to_caller_catch` (zun_interp): with the
  `body`/`callee_body` shadow reintroduced on HEAD `lib.rs`, the cross-module
  throw escapes the caller catch (`Thrown(..)` propagates); passes at HEAD.
The third phase-1 item (`value_object` dedup, `6f73b48b`) is a behavior-identical
de-duplication with no dedicated test by design (covered by the existing suite),
so it has no fail-before-fix to show.

## crates/zun_sema (checker)

- **FIXED (commit `4d88c756`)** — in `check_new`'s realm BufferView path
  (`check/expr/new_realm.rs::new_ctor_buffer_view` / `new_typed_single_arg`),
  `new <TypedArray>(x)` with a single `any`-typed argument checked that argument
  with `self.check_expr` TWICE: once in the numeric/array single-arg probe (which
  falls through when the arg is neither), then again in the tracking-view path.
  FIX: `new_typed_single_arg` now returns `Result<Expr, Expr>`, handing back the
  already-checked argument as `Err(checked)` on fall-through; the caller reuses
  it instead of re-checking `args[0]`. Regression test
  `typed_array_single_any_arg_is_checked_once` (`check/tests.rs`) checks
  `new Uint8Array(take())` where `take()` is `any`-typed and emits one arg-count
  diagnostic per check, asserting the diagnostic is emitted exactly once. Fails
  before the fix (emitted twice).

## Pre-existing clippy/rustc baseline warnings (not introduced by the refactor)

These are the warning baseline; the refactor must not add to it. Listed so a
later cleanup pass can clear them deliberately.

- `zun_core`: a type "does not implement `Debug`" (missing_debug_implementations).
- `zun_sema`: `unused variable: init`.
- `zun_ilgen`: `too_many_arguments` on `push_protected`; `byte_char_slices` in
  `program.rs`.
- `zun_syntax`: `parser_helpers.rs` warnings and a `class_field_defaults` test
  warning (native-parser path, transitional).

## Repo-wide hygiene

- **OPEN** — The repository is **not `cargo fmt`-clean** at baseline. Running
  `cargo fmt --all` reformats many unrelated files, so `cargo fmt --all -- --check`
  cannot be used as a per-PR gate until a dedicated, isolated "format the whole
  repo" commit lands. Until then, refactor commits preserve each file's existing
  style.
- **Note** — This machine FREEZES on concurrent cargo builds and on
  `cargo {test,build,clippy} --workspace`; validation is done per crate
  (`-p <crate>`), one build at a time. See CLAUDE.md / the build-limits memory.

## Workspace dependency boundary (CLAUDE.md rule)

- **FIXED** — `zun_codegen` declared `zun_compiler` as a normal `[dependencies]`
  entry but only used it in `tests/equivalence.rs`; moved to `[dev-dependencies]`
  (commit `7799abf0`), removing a runtime→compile-time edge from the build graph.
- **RESOLVED (documented exception)** — `zun_compiler → zun_loader`: the audit
  found this is NOT a strict CLAUDE.md breach. `zun_loader` holds the module
  *container contract* (`ModuleScope`/`ModuleManifest`/`ModuleLoader`/`Export`,
  pure data/registry over the format crates) AND both the compiler and the VM
  (`zun_interp`/`zun_vm`) depend on it — so it is a shared lower layer, not a
  compile↔runtime cross-edge. The only cost is cohesion: the compiler
  transitively links `zun_loader`'s runtime IO/crypto (ed25519/sha2/ureq).
  DECISION: document the exception (chosen) rather than create a new crate —
  priority 5 gates a new crate on a measured `cargo build --timings` win, which
  this machine cannot run safely (workspace/concurrent builds freeze it). The
  OPTION, if that win is ever measured: extract a format-layer `zun_scope` crate
  (ModuleScope/Manifest/Loader-container/Export + byte helpers; deps
  zun_metadata+zun_module+zun_types only), leaving fetch/trust/index/Zmlib in
  `zun_loader`, so the compile-time graph stops pulling crypto/network. For now
  `zun_loader/src/lib.rs` is split into cohesive submodules in-place (no new
  crate), which also realizes the scope/fetch boundary at the file level.
- **INTENDED (to document)** — `zun_vm → zun_compiler` is `optional = true`
  (feature-gated): the eval-capable runtime (PLAN §4.1/§5, "one eval-capable
  runtime"; `new Function`/eval compile at runtime). Keep it; document the
  exception in `zun_vm/Cargo.toml`.

## cargo fmt convergence (diagnosed)

`cargo fmt --all -- --check` does not pass. CORRECTION: this is NOT a rustfmt
limitation — the content is ordinary formattable code (e.g.
`zun_interp/src/collections/array_iterate.rs` just needs normal line-wrapping,
no string-literal/idempotency problem). The real blocker is SCOPE: the gate
requires the ENTIRE repo (~347 files) to be fmt-clean, and the repo was never
fmt-clean to begin with (hundreds of pre-existing diffs in files this refactor
never touched). Making it pass means a repo-wide `cargo fmt --all` reformat
commit — behavior-neutral and reversible, but a large change unrelated to the
"reorganize in small steps" mandate and not requested. It is available on
request; the few files that needed a second `cargo fmt` pass (the 5 new/extracted
ones) format cleanly when run through rustfmt directly.

## Benchmark baseline (post-refactor, recorded)

`cargo run --release --example bench -p zun_codegen` (the interpreter/JIT bench):
- interpreter Tier 0 arithmetic loop: 264.9 ns/iter; JIT Tier 1: 2.34 ns/iter
- i32 Map mutation loop: interp 659.7 ns/iter; JIT 36.4 ns/iter
- field load/store loop (Tier 0): 266.6 ns/iter
Matches the pre-refactor call_inner baseline (~256-265 ns/iter) — no hot-path
regression from the interpreter/collections/translate splits.

## Workspace validation baseline (recorded)

The machine freezes on concurrent/workspace cargo builds, so validation was done
the only safe equivalent way — per crate, serially, one build at a time:
- `cargo test -p <crate>` for ALL 23 workspace crates: 23/23 GREEN (serial sweep).
- `cargo clippy -p <crate> --lib/--all-targets` per touched crate: no NEW warnings
  vs each crate's measured baseline (the repo has hundreds of PRE-EXISTING
  warnings, so a literal `--workspace -D warnings` cannot pass regardless).
- `scripts/tests_check.sh` (cross-runtime conformance oracle): 84/167 pass,
  re-run and unchanged after every refactor step.
- Interpreter/JIT equivalence suite (zun_codegen): 373 pass, unchanged.
- Hot-path benchmark: see the baseline section above (no regression).
`cargo {test,clippy,build} --workspace` and `--timings` are intentionally NOT run:
they build many crates concurrently and freeze this machine (see the build-limits
note). The per-crate serial results above are the faithful, safe equivalent.

## Workspace clippy + full test run (machine free, recorded)

Run with the machine idle (it only freezes under concurrent load):
- `cargo test --workspace`: GREEN, except the 5 `zun_cli/tests/aot.rs`
  interpreter-fallback tests, which link `zun_vm.lib` and have a guard that fails
  if that artifact is older than the runtime sources. `--workspace` does not
  rebuild the standalone `.lib` in the right order. Fix/flow: run
  `cargo build -p zun_vm` before `cargo test -p zun_cli` (then aot = 20/20). Not
  a regression — a build-artifact ordering quirk.
- `cargo clippy --workspace --all-targets`: 0 ERRORS, ~442 warnings, ALL
  pre-existing (zun_interp 231, zun_sema 36, zun_vm 32, zun_codegen 22, zun_gc 19,
  …: missing `# Safety` docs, too_many_arguments, etc.). This refactor introduced
  no new warnings (verified per crate vs baseline). `-- -D warnings` therefore
  cannot pass without a SEPARATE lint-cleanup pass over the whole codebase
  (~442 fixes, many via `clippy --fix`), which is out of scope for a
  behavior-preserving reorganization.
- `cargo fmt --all -- --check`: CLEAN (commit 124232b1).

## Phase 3 primary metric (`zun prove`) is not reproducible — OPEN

- **OPEN (process/evidence gap, not a code defect)** — The goal's primary
  metric ("`any` becomes the expensive exception") was tracked in-session as
  `zun prove` reporting ~653 any-argument call sites, ~231 monomorphization
  candidates, and 66 emitted static specializations. Those numbers were produced
  by ad-hoc `zun prove` runs over a prelude-prepended corpus during the session;
  there is **no committed harness** that reproduces them, so the baseline is lost
  on memory/context clear and cannot be regression-gated per phase.
- The clean, un-gated fix is a small committed measurement test that runs
  `prove_program` over a fixed corpus and asserts the counts, so each phase can
  show the number moving. **DONE** — two committed harnesses:
  `crates/zun_compiler/tests/prove_baseline.rs` (a small hand-derivable corpus,
  exact verdicts) and `crates/zun_compiler/tests/prove_prelude_scale.rs` (the
  whole prelude, structural invariants + printed snapshot).
- **Correction to the in-session metric.** The "653 any-argument sites / 231
  candidates / 66 specializations" figure quoted during the session could NOT be
  reproduced: no committed corpus or path produces it, and its exact input is
  unknown. The honest, reproducible prelude-scale snapshot (`with_prelude("")`,
  all top-level functions analyzed) is:
  `total=40, candidates=5, generic=35, any_call_sites=26`, with bail histogram
  `no concrete parameter=24, any-typed argument=8, async=2, spread/default=1`.
  So at prelude scale the partial-specialization lever (the 8 `any-typed
  argument` bails) could convert up to 8 more functions; the 24 `no concrete
  parameter` bails are functions with no intra-module callers and are not
  addressable by partial specialization. The 653/231/66 numbers should be
  treated as retired/unverifiable, not as a live baseline.
- Known lever to move the metric, within the approved phase-3 envelope but
  beyond its literal "all call sites agree" rule (so it needs explicit approval,
  per the goal's propose-before-change conditions): **partial specialization** —
  relax the all-or-nothing `BailReason::AnyArgument` in `prove.rs` so a parameter
  that sees one concrete type at some static sites and `any` at others still gets
  `f$T(T)`, routing only the statically-`T` sites to the twin and leaving the
  `any` sites on the generic. Sound without a guard (static per-site dispatch;
  generic remains the fallback); stays entirely in `zun_sema` (prove.rs +
  specialize.rs routing); does not touch `.zm`, JIT, GC, or the string layout.

## Workspace validation — current at HEAD 35338991 (recorded)

The per-crate serial baseline in the sections above was re-confirmed at the
current HEAD (35338991): 23/23 crates `cargo test -p <crate>` green,
`cargo test -p zun_cli` 20/20 after `cargo build -p zun_vm` (the stale-`.lib`
guard, not a regression), conformance 84/167 unchanged, interp==JIT equivalence
373 unchanged, `cargo fmt --all -- --check` clean, hot-path bench ≈ baseline
(JIT arith ~2.3 ns). Remaining goal phases (4 typed floor completion, 5 feedback
hardening, 6 speculative Tier1, Option B metadata marking, slices D/E) are gated
on explicit user design decisions on the conditioned categories and are not
started.

## crates/zun_natives string typed floor (found during phase 4 slice A)

- **OPEN (latent, likely non-spec)** — the TYPED `zun:string` floor errors
  ("index N is out of bounds") for `charCodeAt`/`codePointAt` with an
  out-of-range index, while JS/Node returns `NaN` / `undefined` (the dynamic
  `any` surface already returns NaN/undefined correctly). Only reachable on a
  statically-typed string receiver. Preserved as-is by the surface convergence
  (Slice A); needs a spec-correctness decision + fix (make the typed floor
  return NaN/undefined) with a regression test.

## crates/zun_sema number interceptor overlap (found during table-driven eval)

- **OPEN (latent, order-dependent)** — `mcall_number_a` and `mcall_number_b`
  (crates/zun_sema/src/check/expr/mcall_number.rs ~:37 vs ~:133/:175) both match
  the same `(F64, name)` keys for `toExponential`/`toPrecision`/`toFixed`; only
  the first-match ORDER makes `_a` win. A reorder would silently change behavior.
  When the ordered method_call chain is later table-driven, add a duplicate-key
  `debug_assert` and a test pinning this precedence (and the array-before-managed
  exclusion in array_method_descriptor).

## A typed field on a borrowed receiver (found while typing unannotated fields)

Both measured on `decb80c8`, with the **annotated** spelling, so both predate
`zun_sema::literal_field_ty` and neither is caused by it. The dynamic slot
(`FIELD_ANY`) masked them, which is why typing an unannotated field un-masked
them; the inference refuses the shapes below instead of shipping over them.

- **OPEN (wrong answer)** — a public typed field read through a method borrowed
  onto a plain object answers from the `LoadField` by-name fallback, which hands
  back a `Value::Any`; typed arithmetic on it then yields `NaN`.

      class Counter { n: number = 0; bump(by: number): number { this.n += by; return this.n } }
      const bump: any = Function.prototype.call.bind(Counter.prototype.bump);
      bump({ n: 10 } as any, 5)      // -> NaN; node and `n: any` both say 15

  The fallback finds the right property; what is missing is unboxing it to the
  slot's kind before the typed expression consumes it. Covered by
  `tests/fn-meta/call-apply-bind-semantics.ts` (`borrowed_on_plain`) only in the
  unannotated spelling, which is why it went unnoticed.

- **OPEN (reads raw bytes)** — a `#private` typed field read on a receiver that
  reached `ldfld` unboxed answers from the receiver's slot bits, because
  `private_field_brand_ok` does not see a dynamic object there:

      class S { #v: number = 8; read(): number { return this.#v } }
      const e = new S().read; const xs: any[] = [{}];
      e.call(xs[0])                  // -> 1.060997897e-314  (a pointer as an f64)
      e.call(xs[0])                  // -> TypeError, with `#v: any`
      const z = xs[0]; e.call(z)     // -> TypeError, with `#v: number`

  Two defects compose: the argument is not boxed when the element read is
  inline (a local in between fixes it), and the brand walk therefore starts from
  a bogus rid. This is the severer of the two and is why the inference refuses
  private fields outright.

Both sit inside the receiver gate (`LoadField`/`StoreField` fallback,
`private_field_brand_ok`, the dynamic-call argument packing), so they want their
own change with their own fixtures.

## A declared field is invisible to `delete` and `defineProperty` in every representation (found while making the field inference regression-free)

Measured 2026-12-12 on the working tree, and identically with `x: any = 1` and
with `x: number = 1`, so this is about a **declared** field and not about
`literal_field_ty`'s inference: refusing the inference moves the slot from kind
`Num(F64)` to kind 14 (`FIELD_ANY`) and changes neither answer.

```text
class P { x = 1 }
const o = new P()
delete (o as any).x          // true, and o.x is still 1   (node: true, undefined)
Object.keys(o)               // ["x"]                      (node: [])
"x" in o                     // true                       (node: false)

Object.defineProperty(o, "x", { value: "text" })
;(o as any).x                // "text"  -- an expando beside the slot
o.x                          // 1       -- the slot        (node: "text" for both)
```

- **OPEN (wrong answer)** — `deleteStrict` (`collections`) removes a *dynamic*
  property and never reaches a declared instance field, while still reporting
  `true`. The declared field has no "absent" state in either representation;
  the dynamic one at least *could* hold `undefined`, which is why the
  inference is now refused for a name the program deletes.
- **OPEN (two answers for one property)** — `define_property_native` writes
  into the object's dynamic property map, so after
  `Object.defineProperty(instance, "<declared field>", …)` a dynamic read
  answers the descriptor's value and a typed `ldfld` answers the slot. This
  half stays open: `defineProperty` still writes a bag entry beside the slot,
  so it can still list a declared field twice.

  The other half is **FIXED** (coerced slot plus recorded foreign value, see
  below): `instance_member_set` no longer answers `Unhandled` for
  `SlotFit::NoRepresentation`, so `null`/`undefined` into an unboxed slot no
  longer creates an expando at all, and the non-string-into-a-string-slot case
  is a `TypeError` rather than a second answer.
- **FIXED (silently dropped write)** — `(o as any).f = null` on
  `class P { f: number = 1 }` used to leave the slot at `1` and report the
  write as handled by an expando. The slot now takes the kind's own coercion
  (`0`) and the foreign `null` is recorded in the heap's `any_fields` side
  table beside it, so every **by-name** read — `(o as any).f`, `Object.keys` /
  `values` / `entries`, `JSON.stringify`, a structured clone, a decorator's
  `access.get` — answers `null` as node does, through the single helper
  `zun_interp::value::load_field_by_name`. The **typed** read still answers the
  coercion: a compiled typed read loads an SSA value of a static kind and there
  is no general deopt, so making Tier 0 alone consult the record would break
  interp/JIT equivalence. Integer slots keep their `TypeError`.

  Two consequences of the expando going away, both of which were recorded here
  as separate defects: a declared field is no longer **listed twice** by
  `object_own_entries` (the slot's entry plus a bag key of the same name), and
  the record is no longer **immune to invalidation** — it is validated against
  the slot on every read, so a later typed store supersedes it without the
  compiled raw store paying anything.

  What still diverges from node: the typed read (node has one read, and answers
  `null`), and a later typed store of *exactly* the coerced value (`u.age = 0`
  after a foreign `null`), which leaves the record live where node answers `0`.
  Closing the second would mean dropping the record on every typed store, which
  a compiled raw store cannot do — so Tier 0 alone would, and the tiers would
  stop agreeing. Pinned in `crates/zun_vm/tests/foreign_typed_slot_record.rs`.

Both routes are in the dynamic property floor
(`zun_interp::collections::object_descriptor`, `Interp::instance_member_set`),
not in the receiver gate. Pinned against node by
`tests/classes/inferred-field-foreign-writes.ts` (seven lines, listed in the
fixture) and by `delete`/`defineProperty` fixtures in
`crates/zun_vm/tests/equivalence_inferred_class_fields.rs`.

## An integer or reference field slot aborts the engine on a foreign write

Measured 2026-12-12; the `i32` case is pinned by
`tests/classes/int-field-foreign-write.ts`, which is therefore a `zun_error`
fixture on purpose.

`value::unboxed_field_rejects` answers "representable" for every non-nullish
value in a `Num(int)` or reference slot, so `encode_field` reaches
`Value::as_int` / `Value::as_object`, both of which panic:

```text
class C { n: i32 = 1 };      (c as any).n = "text"   -> panic value.rs:178 "expected int, found Str"
class C { n: i32 = 1 };      (c as any).n = 3.7      -> panic value.rs:178 "expected int, found Float"
class H { d: Date = …   };   (h as any).d = "text"   -> panic value.rs:233 "expected object, found Str"
```

An `f64` slot coerces (ToNumber, so `NaN`), a `bool` slot collapses every
non-`true` to `false`, and a `string` slot coerces with ToString. The three
lines above are the only ones that abort, and each is reachable from ordinary
JS through a single `as any`. The fix is a representation decision (reject like
`null` and fall back, or widen the slot), which is why it is recorded here
rather than patched at the panic.

### FIXED 2026-12-12 — `value::slot_fit`

The representation decision taken: a typed slot admits exactly the values its
type can represent, and refuses everything else with a `TypeError`.
`unboxed_field_rejects` became `slot_fit`, the one predicate, applied to the
**unboxed** value at all ten `store_field` call sites (`store_field` now
reports whether the slot took the value, so none of them can abort).

- An integer slot takes an integral number inside its own range, **stored
  exactly** -- `(c as any).n = 5` was the worst of the three lines above and now
  answers node's `5`. A fraction, `NaN`, an infinity, a value past the width, a
  string, a boolean and an object are a `TypeError`.
- A reference slot takes an object, or `null`/`undefined` as the null
  reference. A number, a string, a boolean and a function value are a
  `TypeError`.
- The coercing slots are untouched: `f64`/`f32` still ToNumber, `bool` still
  collapses to `false`, `string` still ToStrings on the dynamic route, and
  `null`/`undefined` in an unboxed slot still throws on the typed route while
  falling through to an expando on the dynamic one. Those three remain
  incoherent on purpose; each is its own representation decision.

  **The third of those is since resolved** (see "two answers for one property"
  above): `null`/`undefined` in an unboxed non-integer slot now takes the
  kind's own coercion on *every* route and records the foreign value in the
  heap's `any_fields` side table, which by-name reads consult through
  `value::load_field_by_name`. No expando, so no duplicate key and no record
  that survives a later typed store. The integer slots keep the `TypeError`,
  and the first two coercions are unchanged — `(h as any).n = 'text'` on a
  `number` field is still `NaN` where node stores the string.
- `tests/classes/int-field-foreign-write.ts` is a `zun_diverge` fixture now,
  not a `zun_error`: node stores the string, Zun refuses it.

Still open, found while fixing this:

- **Tier 1 ignores `Object.freeze` on the typed store path.** Tier 0 now
  refuses a write to a declared field of a frozen instance, as the by-name
  route and node (strict) already did. Getting the predicate right took three
  attempts, each refuted by measurement rather than argument:
  - `Heap::dynamic_is_frozen` reads a **sealed** typed instance as frozen. Its
    granular arm is `non_extensible && every own key non-writable`, and it
    scans the property table, which a typed instance leaves empty because the
    declared fields live in the fixed layout -- so `all` holds vacuously.
  - `integrity::named_store_refusal` judges the field a **new key** for the
    same reason (`dynamic_has_own` does not see the fixed layout) and answers
    "Cannot add property x, object is not extensible".
  - Both made `Object.seal(s); s.x = 5` throw where node writes 5.

  The right predicate is the *existing property* branch of
  `DynamicObject::can_set`, now named `can_set_existing` and reached through
  `Heap::dynamic_can_set_declared`: a declared field is always already there,
  so freezing refuses a write to it and sealing does not. `can_set` calls it
  for a key it does hold, so there is one expression, not two.

  Tier 1 is still not checked. The compiled typed store is a single `store`
  instruction and the integrity flags live in a `HashMap` keyed by the object
  address -- there is no header bit -- so checking it would mean a host call on
  every typed field store, against a read/write fast path measured at 0.46-0.64
  ns above the benchmark floor. Left as a tier divergence: a frozen instance
  written in a JIT-compiled method still takes the write. A header bit is the
  fix that would pay for itself; it was not in this change's scope.
- **Two identical heap probes in the typed `StoreField` arm.** `dynamic_target`
  and `plain` are the same `with_current_heap(|h| h.is_dynamic_object(obj) &&
  !h.is_instance_bag(obj))` call, bound twice a few lines apart, both
  pre-existing. One of the two should go; neither was touched here to keep this
  change's diff to the abort and the refusal.
- **A refused write names the wrong constructor.** Every refusal message in the
  engine says `of object '#<Object>'` (six sites, `integrity.rs` the canonical
  one); node names the class, `#<F>`. Engine-wide and pre-existing, so it was
  not fixed at one site here -- that would have made the typed route disagree
  with the by-name route it was just unified with.
- A function value in a reference slot is a `TypeError` rather than a store,
  because a `FunctionHandle` is two words and the slot is one. In JS a function
  is an object, so this is a layout limit, not a type rule.
- **Debug info dominates a module: 21225 sequence points, 339600 bytes, for
  `console.log(1)`.** That is 66% of the 511942-byte `.zm`, and 776 distinct
  methods -- the prelude is the whole of it, since every program compiles it in.
  `Module::source_span_at` is now indexed so lookup no longer scales with that
  table (see `crates/zun_module/src/span_index.rs`), but the *size* is a separate
  question: trimming the points of prelude methods a program never calls, or
  making the debug section optional/lazily mapped, is a format decision and was
  out of scope here. Recorded so the measurement is not lost; the number is
  printed by `crates/zun_compiler/tests/prove_sequence_point_scale.rs`, which
  asserts only a loose floor so an unrelated std edit does not fail it.
- **`new Error` still costs ~3.3 us after the span index, and it is not the
  span lookup.** Measured on the release binary (benchmark floor 1.11 ns):
  `new Error` 3204 ns = a plain two-field class with no capture 1740 ns +
  `captureStackTrace()` 1171 ns + ~300 ns. So what remains is ordinary typed
  object construction plus the per-frame string building in
  `Interp::render_stack_trace` (three `format!` allocations per frame; a
  three-part concat alone measures 279 ns). Neither is a scan, and neither was
  in scope. `new TypeError` measures the same 3189 ns, so nothing is special to
  the `Error` base.
- **`Error.stackFrames` is not JS-observable, and our `stack` is a prototype
  getter where node's is an own property.** `Object.keys`, `JSON.stringify` and
  spread of an `Error` all give empty in Zun and in node, and
  `hasOwnProperty("stackFrames")` is false in both, so the declared field in
  `crates/zun_prelude/builtin/error.zun` leaks nothing. But
  `Object.hasOwn(err, "stack")` is true in node and false in Zun, because ours
  resolves through the prototype. Pre-existing divergence, left alone: moving it
  to an own property is an Error-shape change, not a lookup change.

## A reference-typed field slot aborts the engine on every *load* that uses it

Measured 2026-12-13, with the stores-side `value::slot_fit` change already in
(`5e22c0ef` / `887406b2`). That change made typed slot **stores** total; the
loads were never covered.

A reference slot encodes absence as address zero and `decode_field` turns a
zero slot into `Value::Null`. Every consumer of such a slot was written for an
object, and reached `Value::as_object`, which panics:

```text
class B0 { xs: number[]; }
class T extends B0 { xs: number[]; }
new T().xs.length        -> panic value.rs:228 "expected object, found Null"
new T().xs[0]            -> the same, from the LoadArray arm
new T().xs[0] = 7        ->   "   "   , from StoreArray
new T().xs.push(1)       ->   "   "   , from ArrayPush
new T().xs.pop()         ->   "   "   , from ArrayPop
new CD().c.r(1, 2)       -> panic value.rs:239, from op_call_virt_rest
```

Ordinary TypeScript in every line, no cast anywhere. The field has to be
declared on **both** a base and a derived class of one chain to reach this:
with a single declaration `zun_sema::unset_fields::may_be_unset` widens the
slot to a dynamic one, and the dynamic route already threw correctly.

### FIXED 2026-12-13 — `proto_methods::{member_access_message, array_receiver}`

Every array arm now takes its receiver through `value::field_receiver` (the
total form of `as_object`, already used by the field arms) and reports a
non-object as the `TypeError` node throws. Both rest-argument virtual call arms
(`lib.rs` for `CallVirtRestArray`, `call_rest.rs` for `CallVirtRest`) got the
null check the fixed-arity `CallVirt` arm has carried since nullable references
landed. `field_receiver_message` was split so that
`proto_methods::member_access_message` is **the one place** that builds
`Cannot {read,set} properties of X ({reading,setting} 'm')`, shared by the
dynamic route, the typed field arms, the array arms and the JIT's
null-dereference raise.

`Value::as_bool` and `Value::as_str` were deleted: they panicked on value
shapes ordinary code produces and had **no caller in the workspace** (every
`as_bool()` / `as_str()` in the tree is `Any::as_bool` or `ZStr::as_str`).
`Value::as_int` became total (JS `ToInteger` on `as_number`), as `as_number`
already was. `Value::as_object` is the one accessor that cannot be made total —
a reference has no in-band absent value — and its remaining callers are
operands a preceding check has settled (an awaited promise, a compiler-built
rest array, a `JitKind::Object` slot that `slot_fit` guarantees).

### Still divergent from node, by measurement

- **An array method or collection member on the builtin route says nothing
  about the member.** `t.xs.join(",")`, `t.xs.map(f)`, `t.m.get(k)`,
  `t.s.add(1)` answer `TypeError: invalid argument to built-in function` where
  node answers `Cannot read properties of undefined (reading 'join')` and so
  on. Catchable, so nothing aborts, but the text is the generic one:
  `builtins::execute_builtin` has only the native's id, and by the time the
  `BadToken` surfaces `call_builtin` has already drained the receiver off the
  stack. Naming the member would mean peeking the receiver before every
  builtin call (a check on the hot dispatch path) or deriving the member from
  the native's name at each of the dozens of `object(args.first())` sites.
  Left as its own change; the comment at the mapping site says so.
- **`for...of` and spread name no expression.** Now `TypeError: value is not
  iterable` (it was `invalid argument to built-in function`), which is the
  wording the engine already uses for this condition in `runtime_iter`,
  `mapset` and `generator`. node says `TypeError: t.xs is not iterable`, naming
  the source expression, which Tier 0 does not carry.
- **A call through a null function-typed field says `f is not a function`**
  where node says `t.f is not a function` — the member without its receiver
  expression. Same cause as above.
- **`null` where node says `undefined`.** Every message in this family says
  `null` where node and Bun say `undefined`, because a reference slot has one
  encoding for absence (address zero) and decodes it as `Value::Null`. This is
  the layout decision already recorded in this file, not a wording bug, and it
  is why the three new `tests/classes/null-*-slot-*.ts` fixtures print the
  error **name** only: Bun words these messages a third way
  (`undefined is not an object (evaluating 't.xs.length')`), so a fixture that
  printed the text would be `bun_node_diverge` and prove nothing. The exact
  strings are pinned in
  `crates/zun_vm/tests/equivalence_typed_slot_loads.rs` instead.
- **Tier 1 cannot reach an array field at all.** `eligible::field_jit_ok`
  admits `Num | Bool | Object | String` and not `Array`, so a method touching
  one is refused compilation, and Tier 1's array ops have no null check
  (`emit_null_check` is used only for field access and calls). Verified with
  `ZUN_JIT_TRACE=1`. When `Array` is admitted, those ops need the check first.

## Optional class fields (`a?: T`) — stage notes

Found while carrying a class field's `?` from the OXC front end into sema, and
deliberately **not** fixed in that stage:

- **`obj.m?.()` fails verification.** An optional call of a method raises
  `verification failed: in method '<main>' at offset N: StackUnderflow`. It has
  nothing to do with `?` on a field: the same program with a **non-optional**
  method, `class C { m(): string { ... } }` and `c.m?.()`, fails identically.
  So the optional-call lowering drops a stack entry; measured with
  `target/release/zun.exe run` on a three-line program.
- **`obj.m!()` reports a bogus arity.** A non-null assertion on a method
  reference, then a call, gives
  `error: [SEM0001] function value expects 1 to 1 argument(s), found 0` — sema
  appears to treat `m!` as a bare function value that still wants the receiver
  as its first argument. Also reproduces with a non-optional method, so it is
  independent of `?`. `obj.field!.member` (the same assertion on a *field*) is
  fine, so this is specific to a method reference.
  Both are why `tests/classes/optional-field-slots.ts` and
  `crates/zun_vm/tests/equivalence_optional_class_fields.rs` call an optional
  method through a `meth.m ? meth.m() : "absent"` guard rather than either
  idiomatic spelling.
- **`a?: C` for a class `C` answers `null`, node answers `undefined`.** An
  optional field of class type keeps a typed, null-capable reference slot, so
  an unassigned read decodes as `Value::Null`: `String(x) + "|" + typeof x`
  prints `null|object` where node and Bun print `undefined|undefined`. This is
  the layout divergence already recorded above for `C | null`, reached by a new
  spelling; `== null`, which all three runtimes answer `true`, is what the
  fixture compares, and the exact Zun strings are pinned by
  `equivalence_optional_class_fields.rs`. Giving node's answer would mean
  widening every optional class-typed field to `Ty::Any`, which is the trade
  `C | null` already settled the other way.

## "Does the constructor always set this field?" — stage notes

Found while turning `zun_sema::unset_fields::may_be_unset` from a presence test
into a path test (the early-return unsoundness of #27), and deliberately **not**
fixed in that stage:

- **A `this` that escapes before a `throw` reads the typed zero.** A throwing
  constructor hands no object back, which is why the analysis treats a `throw`
  as a path that cannot observe the slot and keeps `if (n < 0) throw ...;
  this.a = n;` on a typed slot — the dominant argument-validation idiom, whose
  widening would cost every well-typed class. The hole is a constructor that
  publishes `this` first:

  ```ts
  let sink: any = null;
  class C { a: number; constructor(a: number) { sink = this; if (a === 3) throw new Error("no"); this.a = a; } }
  try { new C(3); } catch (e) {}
  sink.a            // Zun: 0        node and Bun: undefined
  ```

  Measured on `target/release/zun.exe` before and after the stage: unchanged,
  `0` both times. Closing it means an escape analysis over `this` — any use of
  `this` other than as the object of its own field access — which is a bigger
  analysis than the path walk and would also have to admit the `const self =
  this` alias the same stage added. Not pinned in a fixture, because a fixture
  pinning it would be a `zun_diverge` row.

- **A store through a method the constructor calls is not followed.** `class C {
  a: number; constructor(n: number) { this.init(n); } init(n) { this.a = n; } }`
  widens the slot. Following the one call is **not** merely out of scope, it is
  unsound as stated: `init` is an ordinary virtual method, so a subclass can
  override it with a body that stores nothing, and `new D(8).a` is `undefined`
  in node. A sound version would have to require the callee to be
  non-overridable — a `#private` method, or a method of a class nothing extends
  — and then walk it with a recursion guard. Both halves are pinned (the
  overridden one as the answer that must not change) in
  `crates/zun_vm/tests/equivalence_unset_field_paths.rs` and
  `tests/classes/constructor-paths-that-skip-a-field.ts`.

- **`zun_sema` has no AST expression walker, which an alias set would need.**
  When the `const self = this` alias is credited (see the blocker below), the
  analysis has to refuse an alias that is assigned again, or a store through it
  reaches a different object. A walk over statements only — the depth
  `check::ast_scan::stmt_returns_value` walks — covers `self = other;` as a
  statement, which is the spelling `const` even permits, but misses an
  assignment buried in an expression (`f(self = other)`). Doing it properly
  needs a general AST expression walker; the crate's only walker,
  `prove.rs::walk_expr`, is over HIR, and `ast::Expr` has roughly fifty
  variants with no catch-all recursion. Worth writing once, since this is the
  second analysis to want it.

- **BLOCKER — three guaranteed shapes stay widened because a typed numeric slot
  silently coerces.** `zun_sema::unset_fields` can prove a store happens on
  every path for three more shapes than it credits, and credits none of them:

  1. a store inside a `try` — body with a storing `catch`, body with no handler
     at all, or a store in `finally`;
  2. a `switch` whose every arm including `default` stores (fall-through
     followed);
  3. a store through an alias, `const self = this; self.a = n`.

  Each is a **measured speed win**: a widened field is `Ty::Any`, whose slot
  kind byte 14 (`FIELD_ANY`) is the one `zun_codegen::eligible::field_jit_ok`
  refuses, so every loop reading one stays on Tier 0, and the instance pays the
  `any_fields` side table on allocation.

  What holds them back is a different defect: **a store into a typed numeric
  slot runs `ToNumber` silently** instead of deoptimizing the field or
  throwing. Measured on `target/release/zun.exe`, with the shapes credited
  (the implementation existed and was reverted) and without:

  ```
  class C { a: number; constructor(n: any) { const self = this; self.a = n; } }
  new C("x").a            credited: NaN     widened: x     node/Bun: x

  class C { a: number; constructor(n: any) { switch (1) { case 1: this.a = n; break; default: this.a = n; } } }
  new C("x").a            credited: NaN     widened: x     node/Bun: x
  ```

  So the widened slot is the *only* reason those shapes answer node's value
  today, and narrowing them trades conformance for speed — which this project
  does not do. It is already true for a plain `this.a = n` (`NaN`, pre-existing
  and unchanged), so fixing the coercion is what unblocks all of it at once.

  **Order: fix the `ToNumber`-on-store defect first, then credit the three
  shapes.** The code to credit them is a small addition to `Scan::statement`
  (the `Stmt::Switch` and `Stmt::Try` arms, plus an alias set threaded through
  `Scan::is_this`); the arms carry a comment pointing here. The counter-example
  is pinned, so it cannot be narrowed by accident:
  `the_guaranteed_shapes_stay_widened_for_an_any_store` in
  `crates/zun_vm/tests/equivalence_unset_field_paths.rs`, the `any-widened`
  line of `tests/classes/constructor-paths-that-skip-a-field.ts`, and the
  `..._stays_widened` unit tests in `unset_fields.rs`.

  Note that the *soundness* half of those two statements is kept and must stay:
  a `return` inside a `try` or a switch arm is a path out of the constructor and
  is counted. Reading either statement as "contributes nothing" would be issue
  #27 again in a new shape —
  `try { if (n === 3) return; } finally { } this.a = n;` answers `undefined` in
  node, and `switch (n) { case 1: return; } this.a = n;` likewise.

- **The AOT gate reports staleness for an edit it cannot be stale for.**
  Beside the fixed-depth defect closed in `95850d39`,
  `crates/zun_cli/tests/aot.rs::newest_runtime_source()` takes the newest mtime
  across **every** crate's `src`, while the artifact it guards,
  `zun_vm.lib`, contains only the runtime. `zun_vm` does not depend on
  `zun_sema` (the layering rule in CLAUDE.md), so a sema-only change makes the
  gate fail with "zun_vm.lib is older than the runtime sources" while cargo
  reports `Fresh zun_vm` — and the remedy the message prints,
  `cargo build -p zun_vm`, is a **no-op for exactly the edit that trips it**.
  Measured: 7 of 22 tests failed that way after a change confined to
  `crates/zun_sema/src/unset_fields.rs`; forcing a re-emit of the staticlib
  (same code, same flags) made all 22 pass in 10.81s, so they did link and run.
  The fix is to scan only the crates the staticlib links — the dependency
  closure of `zun_vm` — rather than all of `crates/`. Any future
  compile-time-only stage hits this.

## Engine state keyed by a user-writable string key — census, after fixing `WeakMap`

Found while fixing the `WeakMap` value box. The engine marks several internal
objects with a **string property name** and then recognises them by that name,
so a program's own object carrying the same key is mistaken for engine state.
`WeakMap`'s `__wmv` was the measured instance:

```
const val = { __wmv: 42, real: 1 };
wm.set(key, val); const got = wm.get(key);
            Zun (before)          node v25.9.0 / Bun
got === val false                 true
got.real    undefined             1
got         42                    the object
```

Ordinary JavaScript — no cast, no function value, no exotic receiver. Fixed by
moving the payload into a nameless typed slot (`DynamicObject::weak_value`,
reached through `Heap::alloc_weak_value_box` / `dynamic_weak_value`), the
hidden-slot analogue of a CLR MethodTable bit. Renaming was never an option: JS
has computed keys, so no string is unreachable — the NUL-prefixed `"\0fn"` is
forged by `p["\0fn"] = fn`.

**The remaining keys, measured** (`grep -rn --include=*.rs`, non-test files
only, at HEAD 63a7c728 + this stage). The later sweep starts here:

| key | engine-side files | exploitability |
|---|---|---|
| ~~`__boxedFn`~~ | 0 -- **resolved**, see below | was the function-box marker |
| ~~`__classDesc`~~ | 0 -- **resolved**, see below | was the class-record marker (`DynamicObject::class_token`) |
| ~~`"\0fn"` (`FUNCTION_CELL_KEY`)~~ | 0 -- **resolved** with `__boxedFn`, see below | was the canonical function cell |
| ~~`"\u{1}sym"` (`SYMBOL_CELL_KEY`)~~ | 0 -- **deleted**: the write had no reader | the cell is an identity, not a payload |
| `__target` / `__args` | 4 (function, runtime_class_proxy, runtime_iter, decorators) | bound-function and decorator state |
| ~~`__elemAcc`~~ | 0 — **resolved**, see below | was the element accessor marker |
| `__instance` | 2 (dynamic_call, namespace) | |
| `__settleMode` / `__settlePromise` | 2 (collections/mod, runtime_class_proxy) | promise settle plumbing |
| `__newTarget` | 1 (collections/reflect.rs) | |

Three mechanisms already exist and no fourth is needed: a typed field on
`DynamicObject` (as `raw_json`, `instance_bag` and now `weak_value`), an
address-keyed side table on `Heap` (as `proxies`, `bigints`, `symbol_cells` —
the sync-block analogue, with relocation and sweep plumbing written), and
private symbols (weakest: only holds while every reflection path filters them).
`__classDesc` is larger than that stage and may still want the side table.
`__boxedFn` was expected to want one too; it did not -- a single typed slot on
`DynamicObject` carried it, because a box holds exactly one callable (see
"`__boxedFn` and `"\0fn"` resolved" below).

**Not affected, by measurement** (same reproducer shape, run against node before
the change): `WeakSet` keys each member to itself and never boxes a value;
`WeakRef` holds its referent in `WeakSlot`'s typed fields; and
`FinalizationRegistry` holds its held value as `FinalizerEntry::held`, an
arbitrary `Any`. All three already answered as node does and are kept as the
regression floor in `tests/gc-weak/weak-value-boxes-are-not-user-keys.ts`.

**The `"\0fn"` sibling is not hypothetical — measured on the fixed binary**
(`target/release/zun.exe`, 2026-12-13 22:34):

```ts
const faux: any = {}; faux["\u0000fn"] = () => 7; faux.real = 3;
wm.set(k, faux); const got = wm.get(k);
            Zun                      node v25.9.0
got === faux  false                  true
typeof got    "function"             "object"
```

So a stored object carrying the function-cell key comes back as a **function**.
It needs a computed key, which `__wmv` did not, but it is the same defect and it
is reachable from a program. It is `FUNCTION_CELL_KEY` /`__boxedFn`, deliberately
out of that stage's scope, and it is the reproducer the next stage took (below).

### `__elemAcc` resolved — the array element accessor record (2026-12-13)

The second row of the census, fixed the same way. `Object.defineProperty(arr,
"3", { get })` stores a one-slot accessor record in the element slot, and the
five sites that handled it marked and recognised it by the string key
`__elemAcc`. Measured against node v25.9.0 on the pre-change binary:

```ts
const arr: any[] = [{ __elemAcc: true, v: 5 }];
JSON.stringify(arr)             // Zun: [null]  node: [{"__elemAcc":true,"v":5}]
JSON.stringify(arr.map(x => x)) // Zun: [null]  node: [{"__elemAcc":true,"v":5}]
JSON.stringify(arr[0])          // both correct
```

Direct indexing being right is what identified the element readers
(`array_iterate.rs`, `runtime_typed_array.rs` ×2, `json.rs`) rather than the
writer. Now a nameless `bool` slot (`DynamicObject::element_accessor`, reached
through `Heap::alloc_element_accessor_record` / `dynamic_is_element_accessor`).
Cheapest of the family: a `bool` adds no GC edge, so none of the tracing,
relocation or sweep plumbing `weak_value` needed applies.

**It is in the hand-written `PartialEq`**, unlike `raw_json` and
`instance_bag`. A marker left out of equality makes an engine record and a
program object holding the same `"v"` accessor compare equal — the same
confusion, one layer down. The two older markers want the same treatment and
did not get it here; `PartialEq` for `DynamicObject` is reachable only from
tests today, so this is latent rather than measured.

**Found and not fixed: a plain index store ignores accessor elements entirely.**
Measured on the fixed binary, node v25.9.0 beside it:

```ts
const a: any[] = [1, 2, 3];
Object.defineProperty(a, "1", { get: () => 42, configurable: true });
a[1] = 99;        // Zun: stores 99, a[1] -> 99
                  // node: TypeError: Cannot set property 1 of [object Array]
                  //       which has only a getter
const b: any[] = [1];
Object.defineProperty(b, "0", { set: v => { w = v; }, configurable: true });
b[0] = 11;        // Zun: stores 11, w stays null; node: calls the setter
```

Unrelated to the marker — the store path never consulted `__elemAcc` under
either encoding, so it is a missing accessor check, not a mistaken one. Pinned
in `crates/zun_vm/tests/end_to_end_element_accessor_records.rs`
(`writing_an_accessor_index_through_a_plain_store_is_a_separate_pre_existing_gap`)
and kept out of the `tests/` fixture, where it would read as a regression of
this stage.

### `new.target` stopped reading a user-writable property (2026-12-13)

Not the `__classDesc` *carrier* — one consumer of it. Sema lowered `new.target`
inside a class constructor to `box(this).constructor.__classDesc`
(`zun_sema/src/check/expr/ident.rs`): two `DynamicGet`s through the prototype
chain, so `C.prototype.constructor` was where the engine kept it, and that is a
property any program assigns. Measured against node v25.9.0 on the pre-change
binary:

```ts
class A { seen: any = null; constructor() { this.seen = new.target; } }
class B {}
(A.prototype as any).constructor = B;
new A().seen === A            // Zun: false    node: true

class C { t: any = null; constructor() { this.t = new.target; } }
(C.prototype as any).constructor = { __classDesc: 5 };
typeof new C().t              // Zun: "number" node: "function"
```

`typeof new.target` cannot be `"number"` in JavaScript: the second read found
the forged key on the program's own object. Replaced by one native,
`newTarget.newTargetClass` (new module, appended last in `MODULES`), reached
through `CallBuiltin` exactly as `realm_descriptor_expr` does, returning
`canonical_class_descriptor(this.typedef_rid())`. The header rid is the same
fact, and `zun_gc/verify.rs` already gates its consistency. No opcode, no `.zm`
format change, no verifier fixture.

**`Reflect.construct(C, args, newTarget)` was checked first, and the intrinsic
does not regress it** — because it was already wrong. `reflectConstructNew`
(`zun_interp/src/collections/reflect.rs`) builds the instance with
`construct_class_from_descriptor`, which *runs the constructor body*, and only
then relinks the result's prototype to `newTarget.prototype`. The body therefore
never sees an explicit new-target under either encoding. Measured, pre- and
post-change identically: `Reflect.construct(P, [], Q)` gives `new.target === P`
where node gives `Q`. Pinned as a known divergence in
`crates/zun_vm/tests/end_to_end_new_target_class.rs`. Threading an explicit
new-target through construction is its own stage; whoever does it will have to
pass it to the intrinsic rather than derive it from the receiver.

**Still open, deliberately**: the `__classDesc` carrier itself (13 live sites,
all in `zun_interp` now that sema no longer names the key in code). It is
what a constructor *record* is recognised by, so a program object carrying the
key is still taken for a class value on the remaining paths — the reproducer
above only stopped being reachable through `new.target`.

### `__boxedFn` and `"\0fn"` resolved — the function box (2026-12-14)

The first row of the census, fixed the same way as `__wmv` and `__elemAcc`. A
callable has no `Any` tag, so every function that rides an `any` lane is wrapped
in a hidden dynamic object; the box was marked by the string key `__boxedFn`,
the canonical identity cell by `"\0fn"`, and every reader treated anything
carrying one as the function it held. Measured against node v25.9.0 on the
pre-change debug binary:

```ts
const o: any = {}; o.__boxedFn = function () { return 1; };
typeof o                       Zun "function"   node "object"

class K { v: number = 1; } const k: any = new K();
k.__boxedFn = function () { return 2; };
typeof k                       Zun "function"   node "object"
k.v                            Zun undefined    node 1
```

The instance case cost more than `typeof`: a box is not a plain property holder,
so recognising the instance as one disabled the inline dynamic read of every
field. The *typed* read was always right, which is again how the dynamic readers
were identified as the mistaken ones rather than the writer.

Now two nameless slots on `DynamicObject`: `boxed_function: Option<FunctionHandle>`
and `canonical_cell: bool`, written only through `Heap::alloc_function_box` /
`Heap::function_cell` and read only through `Heap::boxed_function`. The two
funnels landed first as a pure refactor over the old string keys (9 writers, 11
reader sites, several of which already said
`function_of_cell(x).or_else(|| dynamic_get_function(x, "__boxedFn"))` — the
same thing spelled twice), so the representation flip touched `zun_core` and
`zun_gc` only.

**Why `canonical_cell` has to exist.** The `function_cells` index is rebuilt
lazily from the live boxes after a collection, and it decides which object is a
callable's identity for `Set`/`Map`. Under the string encoding the rebuild
matched `get_function("\0fn")`, so carried boxes were *not* eligible — they used
the other key — but a **program's own object** carrying `"\0fn"` was, and could
be handed out as a callable's canonical cell. Collapsing both kinds onto one
slot is what makes carried boxes eligible, so the flag is the price of the
collapse: without it a carried box could be chosen and the entry filed under the
real cell would be missed by `set.has(f)`. Pinned by
`only_a_canonical_cell_is_indexed_as_a_callable_identity`.

**The GC edges.** Unlike `element_accessor`, a `FunctionHandle` is a reference:
its captured environment is a managed address. The slot therefore joined
`function_handles()` / `function_handles_mut()` — the deliberate pair that feeds
`object_references` and `rewrite_object_references` (full pass and young pass) —
and `alloc_function_box` takes the write barrier, as `dynamic_set_function` does.
No `string_references` edit was owed (a handle holds a method rid and an
environment address, never a string handle) and no sweep edit (the slot dies
with its `dynamic_objects` entry). `DynamicObject` is never cloned anywhere in
the workspace, so no copy can inherit box-ness. Checked with `ZUN_GC_VERIFY=1`
over a program that boxes 2000 closures and forces collections, and pinned by
`an_evacuated_function_box_keeps_and_rewrites_its_closure_environment`.

**Also deleted: the `"\u{1}sym"` write.** `symbol_cell` stored the symbol under
that key and nothing ever read it back; the cell is an identity, held by the
`symbol_cells` root table, and hashes by address.

**Found and not fixed: `zun-node` reads the key from TypeScript.**
`zun-node/src/{util,events,assert}` unwrap a function box with
`value["__boxedFn"]` (`__utilUnbox`, `__evUnbox`, `__asUnboxFn`, `__evIsBox`,
`__utilIsBox`). Measured on the fixed binary, that read is now `undefined` on a
genuine box — which is what node answers for a function, so the fixture agrees,
but those helpers stop unwrapping. The engine-side defect is the one this stage
had to close; giving the submodule a supported way to ask (a `zun:core`
intrinsic, not a property name) is the follow-up, and the five call sites above
are the whole surface.

## A method's fixed facts are computed once, not per call (`PreparedMethod`)

Tier 0 recomputed, on **every** call, facts that cannot change for the life of a
method: `read_body` twice (once in the caller's `Call` arm purely to learn the
callee's `param_count`, once in `call_inner`), each parsing the body header and
building a handler `Vec`; a thread-local hash lookup plus a `memcmp` of the whole
method body to find the decoded instruction table, plus an `Rc` clone;
`strings.get(method.name).ends_with("@rest>")`, a string-heap fetch and a suffix
compare; and a `decode_one` of the first instruction to test for `async_start`.

Now `crates/zun_interp/src/prepared.rs`: a `PreparedMethod` per method rid, built
on first call, in a `Vec<Option<Rc<PreparedMethod>>>` indexed by rid - 1. It holds
the parsed `MethodBody` whole (the dispatch loop and every cold arm it calls
already thread `&MethodBody`, so owning it there is what removes the parse), the
`DecodedBody`, `has_rest` and `starts_with_async_start`. The prepared form is the
existing `Instruction` plus cached facts; there is no second opcode encoding.

**What it cost, measured.** A method the JIT declines stays on Tier 0, which the
benchmark needs: `ZUN_JIT_TRACE=1` is the only check that the measurement is of
Tier 0 at all, and silence from it means *compiled*, not declined. An unreachable
`CallRest` inside the loop declines both the callee (`method add3 stays
interpreted: opcode CallRest`) and the caller's loop (`loop run@0x0014 stays
interpreted`), the second being necessary -- with the `CallRest` outside the loop
the caller still printed `osr-enter run@0x0033` and the loop ran natively.
20,000,000 calls against the same loop with the callee inlined as the floor:

| release, before | with the call | floor | per call |
|---|---|---|---|
| | 10,988 ms | 4,645 ms | **317 ns** |

The after number on the release build is not in this entry: the local machine was
not to run a release build, and the measurement is owed from the fast machine.
What *was* measured locally is the size of the removed work, with the old
per-call recomputation re-done behind an env var in a debug build and thrown
away: 2,673 ns per call with it, 1,520 ns without. So 1,153 ns -- 43% of the
debug call -- was this recomputation.

**The `new Function` trap, and what it actually is.** `Module::link` appends to a
*clone* of the live module, so after it `self.module` is a different module.
The brief expected the appended rids to "read as zero flags"; they do not, and
the reason is worth recording. The table is grown on demand, so an appended rid
simply misses it and is prepared from `self.module`, which is already the new
one. A table sized once at load would have had the defect. The entries left over
from before the link do describe the previous module, but `link` only appends:
every pre-existing rid keeps its body offset and its bytes, and the previous
module is leaked so an `Rc` a running frame holds stays valid. The explicit
`forget_prepared_methods()` in `link_generated` is therefore belt-and-braces, not
a bug fix -- it keeps the invariant "every entry describes `self.module`" true
rather than true-by-coincidence. Pinned by
`a_rest_parameter_function_linked_after_load_packs_its_arguments`, which fails
when `has_rest` is forced to `false` (checked) and so really tests the flag of a
post-load rid, and by
`methods_linked_after_load_are_prepared_from_the_new_module`.

**Found and not fixed.**

- **The per-call thread-locals are not method facts.** The brief listed "five
  thread-local accesses per call (`ASYNC_BYPASS`, `CALL_ARGC_MARK`,
  `CALL_ARGC_CURRENT`, `CALL_ARGC_RAW_RID`)" among the fixed properties.
  They are not: all four carry per-*call* information from the call site to the
  callee (how many arguments the caller really passed, whether this entry is the
  adapted re-entry of a coroutine). Preparation cannot remove any of them. The
  count is also four in the common path, not five -- the second `ASYNC_BYPASS`
  read is behind `&&` after the `async_start` test, so a method that does not
  start with `async_start` never reaches it. Retiring them means threading the
  announced argc through the dispatch signature, which belongs with the
  contiguous value stack stage, not here.
- **`read_body` still runs per call on the colder call arms**: `call_rest.rs`
  (five sites), `CallVirtRest` and the `Function`-as-a-value arms in `lib.rs`,
  and the arity queries in `metadata.rs`, `property_ops.rs`,
  `collections/runtime_iter.rs` and `collections/runtime_class_proxy.rs`. Each is
  the same header parse the prepared table already holds; the plain `Call` and
  `CallVirt` arms were converted here because they are the hot ones.
- **The `ends_with("@rest>")` suffix compare survives** at
  `collections/runtime_iter.rs:1321` (`Function.prototype.length`),
  `collections/runtime_typed_array.rs:636`. Neither is per call on a hot path.
  A third name test nearby, `collections/dynamic_call.rs:733-737`, is *not* the
  same question -- it asks whether the method takes a receiver (`"@this>"`,
  `"@this@rest>"`, `"@this"`) -- so it wants its own prepared flag, not this one.
- **`end_to_end_arrays_and_functions::array_custom_extensions_are_preserved`
  fails at HEAD** with a *sema* diagnostic (`SEM0001: array length must be an
  integer`), so nothing in the interpreter can have caused it.

## GC collection policy: one policy, adaptive backstop, no pointless compaction

**Found and not fixed.**

- **`tenured_live_bytes` is written only by a compaction.** It names "bytes the
  last compaction left in tenured storage", so on a heap that has only ever
  evacuated it stays 0, and the backstop condition `allocated >=
  tenured_live_bytes` is then trivially true: the first backstop always fires at
  the 64th young collection whatever has been allocated. The backstop's
  non-moving arm now records it (`Heap::note_backstop_collection`), but the
  nursery budget ceiling (`nursery_budget_ceiling`) still reads a figure that a
  non-compacting heap never updates, so a large program that never compacts
  keeps the `NURSERY_TENURED_MIN_CEILING` nursery rather than one proportional
  to its live set. Fixing that means accounting promotion into
  `tenured_live_bytes` on every evacuation, which is a separate change.
- **`CompactionPlan` measures the whole record table, not tenured storage.**
  Its `reclaimable_slots` counts every dead record, including young ones whose
  storage the nursery release reclaims for free, so it reads as high
  fragmentation in exactly the steady state where a compaction would free
  nothing. The compaction gate therefore uses
  `Heap::tenured_fragmentation_percent` (the old generation's free list) instead.
  `CompactionPlan` is still the public plan primitive; nothing else should read
  it as a compaction signal.
- **`ZUN_GC_STRESS` now also pins the JIT allocation path's budget**, because
  both tiers read one budget. That is the point (a stress mode that only
  stresses Tier 0 cannot find a Tier 1 root bug), but it makes
  allocation-heavy tests much slower under stress: the 140 000-allocation
  `jit_allocation_helper_collects_using_the_registered_stack_map` goes from
  instant to 24.5 s in a debug build.
- **`string_sweep_tests::a_rope_node_is_accounted_at_its_own_size_until_it_is_flattened`
  fails under `ZUN_GC_STRESS=1`** (and only there): stress sets the string-sweep
  threshold to 1 byte, so the test's `assert!(!heap.string_sweep_wanted())`
  cannot hold. It is a test that is not stress-safe, independent of the
  collection policy.

## Scalar replacement of object literals: what is left on the table

**Found and not fixed.**

- **The dynamic `+` is now the whole remaining gap.** After scalarisation,
  `for (..) { const o = { x: i, y: i }; a += o.x; }` lowers to `ldloc; box.any;
  ldloc; box.any; call.builtin 337; unbox.any 9; conv 9` -- no allocation and no
  dictionary, but still two boxes and a bridged builtin call per iteration,
  because the read is typed `any` and the pass restores that type with
  `BoxAny`. Measured with the *debug* CLI, 300k iterations: literal 11680 ->
  2010 ns, class-with-fields 703 ns, floor 3.3 ns. The remaining 2010 vs 703 is
  that `+`. A fold of `unbox(call.builtin(add, box(a:f64), box(b:f64)))` to a
  plain `add.f64` -- JS `+` on two numbers *is* f64 addition -- would close it,
  and would help every `any` arithmetic site, not only scalarised literals. It
  is a separate pass over a separate shape, which is why it is not in this one.
- **A second dynamic add in one expression declines the loop.** `a = a + o.x +
  o.y` after scalarisation reports `[jit] loop run@0x0018 stays interpreted: a
  bridged builtin result without a lowered consumer (Some(LoadLocal)) at
  0x0044`. The first `+` leaves a bridged builtin result that the second
  consumes through `ldloc`, which `zun_codegen::eligible` does not accept. This
  predates the pass and has nothing to do with literals; it is pinned as a
  `refused` fixture in
  `crates/zun_vm/tests/equivalence_scalar_object_literals.rs` so it is not
  mistaken for a refusal of the literal.
- **A literal-string computed key is refused where it need not be.** `o["a-b"]`
  and `{ ["a-b"]: 1 }` are as static as `o.a_b`, but the first arrives as
  `DynamicGetValue` and the second as an `Install` of `objectDefineProperty`
  (`check::literals` routes every string computed key through `define`, because
  `["__proto__"]` must not set the prototype). Folding a constant-string key to
  `ObjectKey::Named` / `DynamicGet` in the checker would widen this pass and
  several others for free.
- **An unread property's store is dead.** `const o = { x: i, y: i }` with only
  `o.x` read leaves `ldloc 2; stloc 5` for `y`. It is one move, and dropping it
  needs a side-effect-free test on the initializer, so it was left; a general
  dead-store pass over HIR locals would take it.
- **`crate::inline` and `crate::loop_counters` have no tests at all.** Their
  `InlineBail` / `PromotionBail` enums are not referenced anywhere outside their
  own module, so no fixture asserts either pass's decision. The trick used by
  `scalar_literals`'s tests works for both: run the pass a second time over the
  already-rewritten HIR and the bail list of the first run is reproduced.
- **`crates/zun_vm/tests/any_values.rs::a_mismatching_unbox_in_compiled_code_fails_the_run_like_tier0_and_does_not_fault`
  fails at HEAD.** Tier 0 now *succeeds* where the test expects the run to fail
  with `cannot convert Bool(true)` (`expect_err` receives `Ok(Void)`). Verified
  independent of this stage: the failure is byte-identical with
  `ZUN_NO_SCALAR_LITERALS=1`, and the program contains no object literal.

## The host-helper column: what it unpinned, and what it did not (2026-12-14)

`zun_il::Opcode::host_helper` adds a column beside the master table naming the
runtime helper that implements an opcode the code generator does not open-code,
plus whether calling it may collect or throw;
`zun_codegen::translate::host_helper` is the importer's generic default arm for
it, and `eligible::opcode_supported` now reads the column instead of growing its
`matches!`. The CLR's `inc/jithelpers.h` is the same arrangement.

Findings from doing it, in the order they changed the plan:

- **`MakeClosure` needs no helper, and never did.** Tier 0's arm validates the
  token's rid, pops an `Object` and pushes `Function(rid, Some(addr))`: it
  allocates nothing, throws nothing, and calls into no runtime, so there is no
  semantic to extract and no safepoint to publish. What pinned every
  closure-bearing method to Tier 0 was the **representation** — a
  `JitKind::Function` operand is one word holding the method rid, and one word
  cannot also hold the environment. Fixed by `Translator::fn_envs` /
  `fn_env_vars`, carrying the environment beside the stack entry and beside a
  `Function` local the way an `any`'s `bits`/`obj` ride beside its tag. That is
  much narrower than the two-word carrier in
  `docs/design/jit-closure-carrier.md`, which widened `abi_word_count` and
  rippled through the shim, the bridge, `thread_edge` and the deopt encoding;
  **that document's "Representation" and "Slicing" sections are now
  superseded** for the operand stack, though its GC analysis still holds.

- **`MakeClosure`'s lowering is currently unreachable from TS source.**
  `zun_sema::closures` (`closures.rs`, the `hir::ExprKind::Closure` it builds)
  types *every* closure expression as `Ty::Function(hir::DYNAMIC_FUNCTION)`,
  unconditionally — even an arrow that never leaves its enclosing function. So
  `zun_ilgen::lower_indirect_call` emits `call.indirect MethodDef[0]`, a rid-0
  dynamic indirect call, which eligibility refuses because a one-word carrier
  cannot pin the monomorphic rid the bridge dispatches on. Measured: with
  `new.dynamic` and `mkclosure` both lowered, `const add = v => v + n` in a hot
  loop still reports `[jit] loop run@0x002c stays interpreted: dynamic indirect
  call or call returning a function: CallIndirect at 0x0042` — the only
  remaining decline, down from `opcode NewDynamic` / `MakeClosure`. **Giving a
  non-escaping closure a concrete `Ty::Function(index)` is the next step for
  this workload, and it is a sema change, not a JIT one.** Note the index spaces
  differ: `lower_closure` tokenises `closure_method_base + function + 1` while
  `lower_indirect_call` tokenises `*func + 1`, so HIR has to distinguish them.
  Pinned as `a_captured_arrow_is_still_refused_for_its_dynamic_indirect_call` in
  `crates/zun_vm/tests/equivalence_host_helper_dynamic.rs`, which is written to
  fail (and be promoted to `compiles`) the day sema stops erasing.

- **An object *literal* needs `InitDynamic` too.** `{ x: 1 }` lowers to
  `new.dynamic` + `stdyn.init` (`InitDynamic`), not `stdyn`, and `InitDynamic`
  has no lowering and no helper row. So lowering `new.dynamic` alone compiles
  `const o = {}; o.x = i;` but not `const o = { x: 1 };`. `InitDynamic` does not
  fit the generic arm as written: the arm lowers a *nullary producer with no
  inline operand*, and `InitDynamic` pops two and carries a `StringRef`. The
  cheap route is not to generalise the arm but to route `InitDynamic` through
  the existing `zun_jit_dyn_access` buffer protocol with a new site bit, beside
  `LoadDynamic`/`StoreDynamic` in `translate/dynamic.rs`.

- **The generic arm covers one shape, deliberately.** Nullary, no inline
  operand, result `None` or one `Object`. Helpers that take operands need the
  buffer protocol `translate/dynamic.rs` already has; unifying the two is the
  real "one helper path" and was left out of this change.
  `zun_il`'s `host_helper_agrees_with_the_row` fails if a row ever declares
  something the arm cannot call.

- **A conditional helper ABI segfaulted the engine.** The first version passed
  `(caller_sp, caller_fp)` only when the row said `may_gc`. `realm.global` was
  declared `may_gc: false` while its thunk still took both, so the call passed
  none and the thunk published a frame at two garbage registers;
  `zun run` on a program using `globalThis` in a compiled loop died with
  SIGSEGV. Nothing on either side of an FFI boundary can see that mismatch, so
  every host helper now has the one fixed shape
  `extern "C" fn(usize, usize) -> R` whatever `may_gc` says. (`realm.global` is
  also genuinely `may_gc`: `Heap::global_object` falls through to
  `alloc_dynamic` on first use.)

- **`Translator::osr_error` is the general translation-refusal channel, not an
  OSR-only one.** `translate_body` turns it into `Err` for every translation,
  and `thread_edge` now uses it for a closure value that cannot cross a block
  edge. The name is wrong and invites exactly the mistake of assuming a refusal
  there only affects OSR.

- **`zun_interp --lib` has no failing test on the build machine.** The brief for
  this stage named `string_sweep_tests::a_loop_of_short_lived_strings_keeps_the_table_bounded`
  as a known pre-existing failure; `cargo test --release -j 8 -p zun_interp
  --lib` on the Linux build machine reports **370 passed, 0 failed**. Whatever
  that failure is, it is local to the Windows debug build, not to the code.

### The measurement that decided `new.dynamic` (2026-12-14)

Lowering `new.dynamic` **made its own workload 2.65x slower**, so it ships with a
working helper and no table row. Release build on the Linux build machine,
2 000 000 iterations of `const o = {}; o.x = i; total = total + o.x;` inside a
function, three runs each:

| | refused (HEAD 9fe757a8) | compiled (row enabled) |
|---|---|---|
| `new.dynamic` loop | 2612 / 2635 / 2612 ms | 6887 / 6955 / 7029 ms |
| same, helper not publishing its frame | — | 6818 / 6775 / 6932 ms |
| floor (same loop, no object) | 90 / 91 / 91 ms | 92 / 93 / 92 ms |
| `realm.global` loop (200k iters) | 216 / 216 / 220 ms | 192 / 195 / 191 ms |
| captured arrow (2M iters) | 2457 ms | 2456 ms |

What it is **not**: the helper's safepoint. Removing the frame publication
entirely changed nothing (row 2).

What it is: making the loop eligible routes its `stdyn`/`lddyn` through
`zun_jit_dyn_access` — a bridge round-trip into the interpreter, per access — in
place of Tier 0's inline `try_store_dynamic_fast` / `try_load_dynamic_fast`,
which answer an own data property of a plain object without publishing an
activation at all. `realm.global` does not regress because its object is one
singleton reused every iteration rather than a fresh, cold dictionary.

The general lesson, and the correction to the premise that an unlowered opcode is
simply a missed optimisation: **lifting the Tier 0 pin is only a win if the rest
of the method's body is cheaper in Tier 1 than in Tier 0**, and a body made of
dynamic accesses is not, until Tier 1 has an inline dynamic-access path (the
shape test / inline cache `translate/dynamic.rs` defers to "later stages"). That
inline path, not more helper rows, is what the dynamic workloads are waiting on.

### Three `zun_vm` tests already fail at HEAD 9fe757a8 (measured 2026-12-14)

Triaged by building HEAD from `git archive` on the Linux build machine and running
the same binaries before and after this stage's change. Identical counts both
ways, so none of these is a regression of it:

| test binary | failing test | before | after |
|---|---|---|---|
| `end_to_end_classes_and_tiering` | `adaptive_tiering_compiles_hot_methods` | 37 passed, 1 failed | 37 passed, 1 failed |
| `end_to_end_arrays_and_functions` | `array_custom_extensions_are_preserved` | 42 passed, 1 failed | 42 passed, 1 failed |
| `any_values` | `a_mismatching_unbox_in_compiled_code_fails_the_run_like_tier0_and_does_not_fault` | 3 passed, 1 failed | 3 passed, 1 failed |

The `any_values` one was already recorded above. The other two are new to this
list; neither test touches `globalThis`, closures or dynamic objects.
`adaptive_tiering_compiles_hot_methods` builds its own bridge-less
`zun_codegen::Jit` and asserts `sq` (a pure `n * n`) is compiled after five calls
at threshold 2, so whatever broke it is in tiering or eligibility generally, not
in any opcode lowering.

Conversely, the brief for this stage named
`string_sweep_tests::a_loop_of_short_lived_strings_keeps_the_table_bounded` as a
known pre-existing failure, and it does **not** fail here: `cargo test --release
-j 8 -p zun_interp --lib` reports 370 passed, 0 failed, both before and after.
That failure appears to be specific to the Windows debug build.

## A concrete function type for a non-escaping closure needs the IL to *define* the shape first (measured 2026-12-14, HEAD 04a87523)

The stage brief for "a closure that does not escape gets a concrete function
type" scoped the work as a `zun_sema` change: stop typing every closure
expression as `Ty::Function(hir::DYNAMIC_FUNCTION)` at
`crates/zun_sema/src/closures.rs:411`, and the `MakeClosure` lowering added by
`04a87523` becomes reachable. The measurement that motivated it is real and
reproduced exactly on the build machine (release CLI, `.zm` pre-built so no
compile time is counted, 2 000 000 iterations):

```text
const add = (v: number): number => v + n;  in a loop   2452 / 2452 / 2504 ms
the same arithmetic inlined by hand (the floor)              43 / 43 / 44 ms
const add = addTop;  (a *top-level* function value)      425 / 430 / 423 ms
```

```text
[jit] loop run@0x002c stays interpreted: dynamic indirect call or call
      returning a function: CallIndirect at 0x0042
```

So the prize is about 5.8x on this workload (2452 -> 425 ms is what the already
working environment-less concrete path achieves for the same loop shape), and
the diagnosis of *why* is correct. What is wrong is the claim that sema is the
only thing in the way. **`call.indirect <concrete MethodDef of a closure
method>` is not a shape the IL defines today**, in three independent ways.

### 1. Tier 0 rejects it outright

`crates/zun_interp/src/lib.rs:1774`:

```rust
if !dynamic
    && (handle.environment().is_some() || handle.method_rid() != token.rid())
{
    return Err(RunError::BadToken);
}
```

A concrete token on an environment-carrying handle is `BadToken` — an engine
fault, not a catchable throw. `MakeClosure` (`lib.rs:752-779`) *always* sets an
environment: the opcode pops an Object and passes `Some(addr)` unconditionally,
so not even a capture-free closure escapes this guard. A sema-only change
therefore does not make the loop faster, it makes Tier 0 abort — and Tier 0 is
the always-correct reference. The rid-equality half of the guard is exactly the
monomorphism assertion the change wants; the `environment().is_some()` half is
what must go, and that is an interpreter change, not a sema one.

### 2. Three mutually inconsistent arity conventions

A closure method's `param_count` counts the hidden environment as local 0. Who
is expected to supply it differs by crate:

| site | operands expected for a 1-arg arrow |
|---|---|
| `crates/zun_module/src/stack_effect.rs:62` (`param_count + 1`) | 3: handle, env, arg |
| `crates/zun_interp/src/lib.rs:1494` (`param_count`) | 3: handle, env, arg |
| `crates/zun_codegen/src/translate/calls.rs:357` (`param_count`) | 3: handle, env, arg |
| `crates/zun_vm/src/jit_bridge.rs:166` (`param_count - env_offset`) | 2: handle, arg |

`stack_effect.rs` lives in a **format crate** and is what the verifier's
height check reads, so the first row is not an implementation detail: it is the
IL's statement about the instruction. Emitting the shape with the handle
supplying local 0 (the natural convention, and the one `callvirt` already uses
for `this`) means changing `zun_module::stack_effect`, the interpreter arity
read, the Tier 1 arity read, and the pinned expectation at
`crates/zun_verify/tests/opcode_coverage.rs:179` (`CallIndirect => Some((2, 1))`)
together. Today the inconsistency is invisible only because no front end can
produce the shape.

### 3. The index space is worse than "two spaces"

The brief flagged that `lower_closure` tokenises `closure_method_base + function
+ 1` while `lower_indirect_call` tokenises `*func + 1`. That is true and it is
the smaller half. The real hazard is that **any tagging scheme below
`u32::MAX - 2` is invisible to every existing test**: `1 << 31` is less than
`DYNAMIC_REDUCER`, so a high-bit closure index passes
`matches!(func, DYNAMIC_*)` and `func < hir::DYNAMIC_FUNCTION` as a *concrete
`functions` index* and is then used to index tables it has no entry in. There is
no compile error at any of these; the failure is a panic at best and a silently
wrong answer at worst:

- `crates/zun_ilgen/src/helpers.rs:15` — `is_concrete_function` is
  `index < hir::DYNAMIC_REDUCER`, and `helpers.rs:54` uses it to stamp a local
  as `JitKind::Function`, i.e. a bare one-word method rid. That is precisely the
  claim `04a87523` established must never be made for an environment-carrying
  closure. **The single most dangerous ordering test in the tree.**
- `Checker::signatures` has **no closure entries at all** — it is grown only for
  AST functions and class members (`check/signatures.rs:122,327,395`). There is
  no table parallel to `Program::closures` holding a `Signature`. The concrete
  path in `call_function_value`
  (`check/expr/call_indirect.rs:221,235,238`) reads `self.signatures[func as
  usize]` and has nothing to read; `optional_count` and `default_count` have no
  `ClosureFunction` equivalent to synthesize from.
- Silently-wrong folds rather than panics: `check/expr/field.rs:883,916,923`
  folds `.name` and `.length` off `self.signatures[func]`, and
  `check/builtins/object.rs:611` keys `deleted_fn_meta` by the same space.
- `crates/zun_sema/src/class_layout.rs:197` — `is_assignable` special-cases only
  a `DYNAMIC_*` *target*, so a concrete-closure-typed slot would reject every
  other function value, and two syntactically distinct closures would be
  mutually unassignable.
- About a dozen `== Ty::Function(hir::DYNAMIC_FUNCTION)` equality tests
  (`check/expr/assign.rs:47`, `check/helpers.rs:315`,
  `check/expr/mcall_managed.rs:171,213,328,334,346,372,377`,
  `mcall_arrays.rs:505,955`, `new_realm.rs:208`, `hir.rs:192`) stop matching for
  a concretely-typed closure, skipping the "treat as a dynamic callback" branch.
- `crates/zun_ilgen/src/expr/call.rs:161` (`lower_indirect_call_rest`)
  tokenises `*func + 1` with **no sentinel test at all**.

### What the stage actually is

Not a sema pass with a prove-or-bail escape analysis bolted on, but, in order:

1. Define the shape: the handle supplies local 0. One change across
   `zun_module::stack_effect`, `zun_interp`, `zun_codegen::translate::calls` and
   the `opcode_coverage` expectation, with verifier fixtures for the new arity.
2. Relax the Tier 0 guard to rid-equality only, and give the bridge the same
   rid-equality assertion (`jit_bridge.rs:156` dispatches on
   `handle.method_rid()` while the JIT derived arity from the *token*, with only
   a word-count check as backstop).
3. Make the closure index space explicit rather than tagged: a
   `fn signature_of(&self, func) -> Option<&Signature>` in sema and a
   `fn method_rid(&self, func) -> u32` in ilgen, and turn
   `is_concrete_function` into a positive test for "a plain `functions` index".
   A tag below `u32::MAX - 2` must not be used.
4. Only then the escape analysis in sema.

Steps 1-3 are the stage; step 4 is cheap once the shape exists. Tier 1 needs no
new code — `fn_envs` + `emit_bridged_indirect_dispatch` +
`bridge_call_indirect` already carry the environment, which is what `04a87523`
built.

Steps 1-3 were then done in this stage, after reporting; step 4 was deliberately
split off so a wrong shape would be found before an escape analysis sat on top
of it.

### What steps 1-3 left behind

**Still owed, and the whole point of the next stage:** nothing in sema emits a
concrete closure type, so `a_captured_arrow_is_still_refused_for_its_dynamic_indirect_call`
stays `refused` and the 2452 ms captured-arrow loop is unchanged. The shape is
legal, executable on both tiers and verified; it is simply not produced. That is
not a regression and the fixture now says so in its own comment.

**No closure `Signature` table.** `Checker::signatures` is parallel to
`Program::functions` only, so `Checker::signature_of` returns `None` for a
closure index and `callable_func_index` erases such an index back to
`DYNAMIC_FUNCTION`. That is the conservative answer and it is unreachable today,
but the escape-analysis stage must build the table (synthesising from
`ClosureFunction`: `locals[..param_count]`, `return_ty`, `rest_param`;
`optional_count` and `default_count` have no closure equivalent) before a
concrete closure type can survive `call_function_value`.

**`receiver_funcs`, `by_name`, `methods_by_class` and `deleted_fn_meta` are
still keyed by the `functions` index space.** Only `deleted_fn_meta` was given
the positive test (`has_plain_signature`); the others are reached only by
name/vtable resolution today. If a closure index ever reaches them they collide
silently with an unrelated function's key.

**A closure with a rest parameter is untested in the concrete shape.**
`zun_interp`'s `pack_rest_call_args` runs only `if counted || dynamic`, and
`zun_ilgen::program` deliberately does not set the rest flag on a closure's blob
(its rest-ness is the `@rest>` name marker). A concrete token at a rest closure
would therefore not pack. Nothing emits that combination; the escape analysis
must bail on a rest closure, or this must be fixed first.

**Direct-call token sites in `zun_ilgen::expr::call` still spell `*func + 1`
by hand** (`lower_call`, the method/static call family, `lower_function_ref`,
and the generator rid pushed as a bare `Imm32`). Those are reached only from
name/vtable resolution, never from a `Ty::Function`, so they cannot see a
closure index — but they are a second copy of the mapping that `method_rid`
now owns, and the next person adding an index space will have to find them.

**`crates/zun_verify/tests/opcode_coverage.rs`'s `resolver` cannot answer the
concrete shapes** because it sees no module. Its `CallIndirect => Some((2, 1))`
is now documented as the dynamic shape, with a pointer to where the concrete
and closure arities are covered, rather than being a silently partial mirror of
`resolve_call_effect`.

Discovered 2026-12-14 while scoping the stage that would give a non-escaping
closure a concrete `Ty::Function`. The stage was **not** written: the four
findings below say why, and the first of them is what this change fixes.

## The closure fast path: four findings, measured at `f5399dd0`

Release CLI on the build machine, 2M iterations, best of three, `find crates
-name '*.rs' -newer target/release/zun` clean before each measurement:

```text
captured arrow   `const add = (v: number): number => v + n`   1755 ms
top-level value  `const add = addTop` (no environment)         492 ms
floor            arithmetic hand-inlined                        93 ms
```

**3.6x, not 5.8x.** The earlier 5.8x figure came from a different machine state;
the ratio is what carries over and it is smaller. Start the next brief from
these three numbers.

**1. FIXED (this change) — an OSR entry cannot reconstruct a closure's
environment.** `translate::build`'s entry prologue defines a `Function` local's
environment as the constant 0, and its comment named `op_make_closure`'s refusal
as the protection. That refusal only fires for a `mkclosure` *inside* the
region; real code creates the closure before the loop and calls it inside, which
re-enters with the right rid and no environment — so the closure's body reads
its captures off nothing and neither Tier 0's nor the bridge's rid-equality
assertion sees it. `loop_region_rejections` applies only per-instruction
predicates, so none of the method-level function-value rules (function-typed
parameter, closure into a field slot) protected the region either. Unreachable
today only because sema erases every closure to `DYNAMIC_FUNCTION`, i.e. it is a
hole that the concrete-type stage would have *armed*. Fixed conservatively:
`eligible::osr_closure_environment_rejection` refuses a loop region in any method
that makes a closure at all. Keying it on a `Function` local would be narrower
and would also never fire: sema erases closures, so `jitkind_byte` stamps the
local that holds one `JitKind::Other` and `local_kinds` holds no `Function` byte
(measured — the fixture failed against that first version). What it over-refuses
is a closure-making method with an unrelated hot numeric loop, pinned by a test.
The general fix is a two-word OSR entry encoding for a `Function` local, which is
an ABI change and deliberately not done here.

**2. OPEN — the closure environment is a dictionary, and that, not the dynamic
indirect call, is what pins the method.** `zun_ilgen`'s `lower_closure` opens
with `NewDynamic` and stores each capture as `box.any` + `stdyn <name>`;
`NewDynamic` has no Tier 1 lowering, so **every** closure-creating method
declines as a whole, whatever its closures are typed as. `ZUN_JIT_TRACE=1` on
the arrow loop prints two declines, not one:

```text
[jit] loop run@0x002c stays interpreted: dynamic indirect call or call
      returning a function: CallIndirect at 0x0042
[jit] method run stays interpreted (2 calls): opcode NewDynamic
```

The canary fixture's comment, `translate/closures.rs`'s module doc and
`f5399dd0`'s commit message all named only the first. All three now name both.
The consequence for sequencing: a typed, fixed-layout environment (a slot per
capture) has to land *before* the concrete type, because it is both the larger
share of the 3.6x and the only thing that lets a closure-creating method compile
at all. It is also what makes a GC test of `op_make_closure`'s stack-map
environment possible: that variable, added in `f5399dd0`, still cannot be
exercised from TypeScript, because no method containing `mkclosure` compiles.

**3. OPEN — the concrete-type stage must also flip `jitkind_byte`.**
`zun_ilgen::helpers::is_concrete_function` asks `as_plain_function`, so a closure
index becomes `JitKind::Other`. An `Other` local is an `any`, and `StoreLocal`
into one boxes the value, which is refused for a function value. A sema-only
change therefore moves nothing in Tier 1: the stamp has to change with it.

**4. FIXED (this change) — two comments written in `f5399dd0` contradict each
other.** `ilgen/helpers.rs` says a closure index must never be stamped
`JitKind::Function`; `translate/closures.rs` says a `Function` local is "the one
sink that was made to carry it". The rule is the frame: within one JIT frame a
`Function` local carries a closure, because `fn_env_vars` gives it a second
variable; a parameter, a return value, a field or static slot and an OSR entry
parameter are one word each and drop it. Both comments now state it, because the
next reader will find one and not the other.

## 2026-12-14 — the typed, shape-shared closure capture environment

**5. FIXED (this change) — finding 2 above.** `lower_closure` builds an instance
of a class keyed on the ordered slot-kind vector and `newobj`s it; the cell is a
shared one-field class too. `NewDynamic` is now reached only by a closure with a
`Function`-typed by-value capture. The remaining Tier 1 decline is the first one
in finding 2's trace: `eligible::function_value_call_ok` refuses a rid-0
`CallIndirect` for whole methods as much as for loop regions, so a
closure-creating method still declines, and a GC test of `op_make_closure`'s
stack-map environment is still not reachable from TypeScript. That is the next
stage, not this one.

**6. OPEN — a by-value capture of a *module-scope* binding keeps an `any` slot,
because `declare_forward_captures` returns early at module scope.** There, a
binding declared below a closure that reads it gets no forward cell — it is
"reached through the realm store" — so the closure still reads the frame slot
while it holds `undefined`, and nothing at capture-analysis time separates that
from an ordinary read. `hir::Capture::may_be_absent` is therefore set for every
module-scope capture. It costs the field typing, not the allocation this change
removes, and the fix is a module-scope definite-assignment answer rather than
anything in `zun_ilgen`.

**7. OPEN — cells are one shared `any`-field class, not one per value kind.**
The design called for `<cell:f64>`, `<cell:obj>` and so on. Two things argue
against it and were not resolved here. A cell outlives the frame that made it
and is read by closures that only ever see it through an environment slot, so
its field kind has to be one every frame that touches it agrees on; and
`emit_param_cells` builds a captured parameter's cell *before* the default-value
prologue runs, where a typed parameter the caller omitted still holds the `null`
sentinel, which an unboxed slot refuses (`newobj` throws). The measured cost —
`alloc_dynamic`'s heap object plus its `dynamic_objects` side-table insert — is
removed either way; what a per-kind cell would additionally save is one
`any_fields` insert per cell.

**8. OPEN — `loop_counters` and `typed_element_locals` rewrite `cx.locals[slot]`
after capture analysis has copied the type into `hir::Capture::ty`.** Both
narrow (`Any` → `F64`, `F64` → `Int`), so a stale `Capture::ty` is the *wider*
type and the slot kind chosen from it is conservative, which is safe here. A
pass that ever widened a captured local after the fact would instead put a value
in a slot that refuses it, and `newobj` would throw. Nothing asserts the two
agree.

**9. FIXED (this change) — dynamically compiled code may declare no types, and
the first cut of this stage made every `new Function` body declare one.**
`zun_module::link` rejects an ephemeral module with a non-empty `type_defs`,
`field_defs`, `type_refs`, `member_refs` or `module_refs`, because
`relocate_token` relocates only a `MethodDef` and `zun_interp::eval` publishes
the linked module *without* rebuilding its `TypeSystem` — an appended TypeDef
would have no descriptor. Emitting `<cell>` unconditionally therefore broke
`sloppy-this-in-new-function`, `module-scope-and-global-object` and
`scoping-functions-and-calls`, every line of them, including bodies with no
closure. `zun_ilgen::lower_linkable` / `zun_compiler::compile_linkable` keep the
`DynamicObject` representation for that path. Lifting the restriction properly
means relocating the TypeDef/FieldDef tables at link time *and* refreshing the
interpreter's type system when the grown module is published; then dynamically
compiled closures would get typed environments too.

## 2026-12-15 — compiling a closure body, on its own, is a pessimization

**10. MEASURED, and the stage it implies is deliberately NOT taken yet.** The
typed-environment change left closure *bodies* worse off on paper: a body reads
its captures with `ldloc 0; ldfld`, sema declares local 0 `Ty::DynamicObject`
(`zun_sema/src/closures.rs:104`) which maps to `JitKind::Other`, and Tier 1
lowers `ldfld` only on an `Object`/`Array` receiver. Measured with
`ZUN_JIT_TRACE=1`, comparing decline **lists** against a 7fb371e6 binary, a
capture-reading arrow went from compiling (no trace line: a decline prints, a
compile does not) to declining with "LoadField on an any operand".

Stamping local 0 `Object` for a `Typed` environment does fix the receiver, and
on a probe whose capture is a definitely-assigned `const` the arrow then
compiles. **It made that workload 11% slower** (2.61 s to 2.90 s, best of 3, one
VM, md5-confirmed distinct binaries). Where the capture is a *parameter* the
decline only moves one step, to "field kind of LoadField (Other(byte 14))",
because `may_be_absent` gives it an `any` slot and `field_jit_ok` admits only
Num, Bool, Object and String.

The reason the compiled body loses is the *entry*, not the body: the interpreter
reaches it through `jit_hook::try_call`, which per call does a `RefCell` borrow,
three hash lookups, two `Vec` allocations, a `RootArray` and
`register_heap_layouts`. The compiled body saves less than the entry costs. This
is the same shape as the earlier measured result that enabling the `new.dynamic`
host helper made its workload 2.65x slower: lowering more opcodes is not a win
while the boundary dominates.

So the stamp is *premature*, not wrong. It belongs with, or after, a cheap
interpreter-to-JIT entry (one `Vec`-indexed record per rid in place of the hash
lookups, `register_heap_layouts` hoisted). The patch is kept out of tree
deliberately; re-measure it on top of that work, not before. A capture that is a
parameter additionally needs either a definite-assignment proof or JIT support
for `any` fields.

**The gate that missed this.** Correctness suites, the interp/JIT equivalence
suite, conformance and `ZUN_GC_VERIFY` were all green with the regression in
place, because none of them measures *tier coverage*, and a successful compile
prints nothing. A `ZUN_JIT_TRACE=1` decline list, diffed as a list against the
previous binary, is now part of the gate for any change to the shape of emitted
IL. It costs seconds and needs no purpose-built baseline, provided the previous
binary is kept.

**11. The interpreter-to-compiled-code entry, measured.** `jit_hook::try_call` now
enters a defined method through one `Vec`-indexed `zun_codegen::FastEntry` per rid
(filled in `refresh_virtual_table`, so only from `defined`), with no hash lookups,
no signature clone, no duplicate `RootArray` and no per-call `Vec`.
`ZUN_NO_FAST_JIT_ENTRY=1` (read once at hook construction) restores the old path in
the same binary. A/B, best of 3, 2M iterations: `const f = inc; f(i)` 1344 -> 915 ms
(672 -> 458 ns per call); direct `inc(i)` 91 ms (floor, OSR-compiled whole);
`mk(i)()` 2322 -> 2283 ms and `scale` via `map` 605 -> 605 ms, both unchanged
because the closure bodies are declined (finding 10) and never reach the boundary.
Callgrind on the plain loop puts ~4000 instructions per iteration, of which the
whole boundary is now ~1200; the rest is the interpreter's own loop body, so the
"600 ns per call" was mostly Tier 0 executing the loop, not the entry.

### `__classDesc` resolved -- the class record carries a token (2026-12-15)

The last row of the census that held a payload. A constructor *record* (the
object `x.constructor`, `classBox` and the `Iterator` namespace answer) stored its
class as a descriptor `Any` under the string key `__classDesc`, and thirteen
sites recognised a record by that key, so `{ __classDesc: C }` was taken for `C`
(`typeof` answered `"function"`, `===` compared by token). A descriptor is
already just a metadata token (`USER_CLASS_FLAG | typedef rid`), so the record
now holds `DynamicObject::class_token: Option<u32>` -- a nameless slot with no GC
edge -- reached through `Heap::alloc_class_record` / `dynamic_class_token`. The key
was never emitted into a module (it is runtime-internal), so there is no `.zm`
change and `PRELUDE_CACHE_VERSION` does not move. Tests:
`crates/zun_vm/tests/end_to_end_class_record_token.rs`.
