| string in an `any` slot | **reason expired** | landed in `22565f76` once the eval-host bug it exposed was fixed; 64 native loops -> 87 |
| `ret` inside an OSR region | missing mechanism | deopt exit at the `ret` (`maybe_stress_deopt` already did it unconditionally); a 3M-iteration early-return loop went 1,000 ms -> 81 ms |# Allocation, arenas, and what a mature runtime already knows

Findings collected while chasing allocation cost through `bench/` and the .NET
comparison in `bench/dotnet/`. **Nothing here is fixed.** The fixed work is in
`bench/README.md` and in the commits it names; this file is the backlog, so a
finding is not lost between the session that found it and the change that
answers it.

Two sources: the allocation census (`cargo build -p zun_cli --release
--features allocstats`, then run a `.zm`), and a read of the CoreCLR sources at
`src/coreclr/{gc,inc,vm,utilcode,interpreter}` from a sparse checkout of
dotnet/runtime. CoreCLR line references are to that checkout.

Each item says what was **measured**, what was **read**, and what is
**inferred**, because the three carry different weight and this session
produced at least three confident conclusions that measurement later overturned.

---

## 1. What "arena" means in CoreCLR, and why it is not mainly about speed

A grep of the CoreCLR checkout for `mimalloc|jemalloc|tcmalloc` returns
nothing. It runs on the platform allocator and makes it irrelevant with
structure instead. The structures carry at least eight meanings, and only the
first is the one we have been chasing:

1. **Bulk lifetime.** `LoaderHeap`'s destructor releases every block
   (`utilcode/loaderheap.cpp:73-106`), so lifetime equals the owner's. Nothing
   is freed individually.
2. **Failure atomicity.** `LoaderHeap`'s free is named `BackoutMem`, "given this
   horrible name to emphasize that it's purpose is for error path leak
   prevention" (`inc/loaderheap.h:435-437`). `AllocMemTracker` unwinds a partial
   type load in reverse, and `SuppressRelease()` is the commit point
   (`utilcode/allocmemtracker.cpp:41-42`). It also settles a publish race: two
   threads build the same type, one wins, the loser backs out
   (`vm/clsload.cpp:2568-2574`).
3. **Address ownership and identity.** A `RangeList` records every range
   (`loaderheap.cpp:228-229`), so an address identifies its owner and its kind.
4. **Reserve versus commit.** Separate operations
   (`loaderheap.cpp:264-323`), with each commit counted against a hard limit in
   the GC's bookkeeping bucket (`gc/memory.cpp:31-86`).
5. **Placement.** Loader data is reserved near executable code because it "has
   profound effect on e.g. a static variable access performance"
   (`loaderheap.cpp:191-192`).
6. **Protection domain.** `ExecutableAllocator` double-maps for W^X
   (`inc/executableallocator.h`); `InterleavedLoaderHeap` pairs a code page with
   a data page (`inc/loaderheap.h:473-479`).
7. **Inspectability.** A DAC-traversable base class is kept with "DO NOT REMOVE:
   This is needed for layout stability" (`inc/loaderheap.h:176-207`), so a
   debugger can walk the heap out of process.
8. **Bounded retention.** The JIT's arena pages are pooled by the host because
   "frequent commit/decommit has been shown to slow down the JIT significantly
   (10% or more)" (`vm/jithost.cpp:91-93`), with a two-generation flush every
   two seconds and nothing over 1 MiB cached (`:150-216`).

The inventory, each with the problem it solves that a general allocator does
not:

| Allocator | Source | Beyond speed |
|---|---|---|
| `LoaderHeap` | `utilcode/loaderheap.cpp` | 1, 2, 3, 4, 5 |
| `AllocMemTracker` | `utilcode/allocmemtracker.cpp` | 2 |
| `StackingAllocator` | `vm/stackingallocator.h:49-63` | nested checkpoint/collapse scratch |
| `LoaderAllocator` | `vm/loaderallocator.cpp` | the unit of unload |
| `CrossLoaderAllocatorHash` | `vm/crossloaderallocatorhash.h:81-93` | references that cross lifetimes |
| `ExecutableAllocator` | `inc/executableallocator.h` | 6 |
| `HostCodeHeap` | `vm/dynamicmethod.cpp:316-860` | the one code heap with a real free list |
| Interpreter stack | `vm/interpexec.h:51-62` | bounded stack, GC-scannable range |
| JIT `ArenaAllocator` | `jitshared/arenaallocator.h:15-21` | survivable compile OOM |
| `FrozenObjectHeap` | `vm/frozenobjectheap.h:10-22` | never-moving, so code can embed addresses |

Zun has rediscovered (7) nowhere, (2) nowhere, and parts of (1) and (8) by
accident. `zun_codegen` reuses its Cranelift context, and the static store plus
the JIT's constant handling are a partial `FrozenObjectHeap`.

**A correction for this repository's own history:** the interpreter frame arena
prototyped and reverted in `411d16e4`'s series was reverted on an
unrepresentative measurement. In CoreCLR, `FrameDataAllocator`
(`vm/interpframeallocator.cpp`) is the `localloc` allocator; interpreter frames
themselves live on one contiguous 1 MiB per-thread block
(`vm/interpexec.cpp:773-774`) whose pointer exists "for the GC to be able to
scan the stack" (`interpexec.h:56-60`). **Measured:** an interpreted call in Zun
costs exactly 3.00 Rust allocations (60,069,694 for 20,000,000 calls on
`bench/call_t0.ts`) — the caller's argument `Vec`, the callee's `locals`, and
its operand stack. The revert measured `methods.ts`, where no call goes through
an interpreted frame at all.

---

## 2. Failure modes CoreCLR designs for that Zun has not met

Ordered by how badly they break rather than how likely they are.

1. **Memory the collector cannot see.** *Read.* `collection_due`
   (`crates/zun_gc/src/alloc_policy.rs:97-100`) triggers on object count and on
   nursery bytes of object *bodies*. Array elements, property bags, maps, `any`
   fields and buffers live in about 23 address-keyed `HashMap`s
   (`zun_gc/src/lib.rs:365-434`) in the global allocator, and only strings are
   byte-accounted (`strings.rs:31-41`). *Inferred:* a program holding a large
   live set and allocating `new Array(1000)` in a loop can run far past any
   sane footprint before a collection is due.
2. **`eval` / `new Function` leaks a module per distinct source.** *Read.*
   `link` clones the module (`zun_module/src/link.rs:69`), the predecessor is
   `Box::leak`ed (`zun_interp/src/eval.rs:195`), and the cache is keyed by the
   full source text. A hello-world `.zm` is 526 KB. Template engines and schema
   compilers generate distinct sources in a loop. This is Zun's unload case and
   it has no `LoaderAllocator`.
3. **The collector allocates while collecting.** *Read.* The mark stack is an
   unbounded `Vec` (`collection.rs:185`), `RelocationMap` is a `HashMap`
   (`relocation.rs:13-17`), and a full compaction rebuilds every side table at
   full capacity while the old one is still alive (`lib.rs:1509-1569`). Peak
   memory spikes exactly when memory is short. CoreCLR tolerates a mark-stack
   growth failure by recording an overflow range and rescanning
   (`gc/mark_phase.cpp:1808-1811`).
4. **No OOM path.** *Read.* No `try_reserve`, no `handle_alloc_error`, no heap
   limit anywhere in the runtime crates. CoreCLR preallocates the OOM and
   stack-overflow exception objects (`vm/appdomain.cpp:793-801`) precisely
   because you cannot allocate one when you need it.
5. **An object over 512 KiB aborts.** *Read.* `assert!(slots <= CHUNK_SLOTS)`
   (`zun_gc/src/allocation.rs:100,287`). Unreachable today only because large
   data sits in side tables, which is the same reason item 1 exists. A large
   object path is a prerequisite for fixing either.
6. **Address identity without address ownership.** *Read.* Hit three times
   already, each time patched locally: the `TypeSystem` id ABA hazard
   (`zun_types/src/lib.rs:64-77`), the relocation id because "a new address can
   equal the old one of another object" (`relocation.rs:39-41`), and
   `last_remembered` (`zun_gc/src/lib.rs:470-482`). An arena that does not reuse
   an address while its owner lives removes the whole class.
7. **Tenured fragmentation.** *Read.* Free lists are exact-size
   (`free: HashMap<usize, Vec<usize>>`, `lib.rs:448`), and compaction is gated
   at 10% fragmentation. A long-running process whose object sizes drift
   strands blocks.
8. **Interpreter depth is the native stack.** *Read.* `call` recurses on a
   256 MiB worker stack and checks `stack_is_exhausted`
   (`zun_interp/src/lib.rs:504`). CoreCLR's interpreter limit is a number it
   owns, and overflow raises a managed exception
   (`vm/interpexec.cpp:1582-1585`).
9. **Compile memory is unbounded per method.** *Inferred, by absence.* No size
   cap on Tier 1 compilation was found. CoreCLR degrades a huge method to
   MinOpts (`jit/compiler.cpp:3731-3733`) and survives a compile OOM by
   destroying one arena (`jit/compiler.cpp:7660-7675`).
10. **Monotonic tables.** *Read.* `accessor_names` is "every name some object
    was ever given an accessor for" (`zun_gc/src/lib.rs:507-509`); so are
    `failure_details`, `attempts` and `osr_entries`. Bounded by program size
    today, unbounded the moment `eval` appends methods.

---

## 3. Where an arena applies in Zun, in dependency order

Verdicts, not a plan of record. Each needs its own measurement first; this
session's history is the argument for that.

1. **A contiguous interpreter stack** for synchronous frames, with arguments
   passed in place. Removes the measured 3.00 allocations per Tier 0 call.
   Complication, and the reason it is not a straight copy of CoreCLR:
   suspended async and generator frames are not LIFO (`FrameState::Suspended`,
   `parent: Option<Box<ExecutionFrame>>`), so a suspend must copy out.
2. **Collector scratch owned by `Heap`** and retained across collections: the
   mark stack and the relocation map. Small, independent, and it also answers
   failure mode 3.
3. **One reserved address range for tenured storage, and for the nursery off
   Windows.** `Arena::reserve` returns `None` outside Windows
   (`zun_gc/src/nursery.rs:73-76`), so `address_barrier_sound` is never true on
   Linux and **every Linux measurement in `bench/README.md` used the
   record-based barrier, not the dense index**. CORRECTED 2026-12-21: the second half of that sentence is false -- `register_chunk` and `insert_bump` are called for boxed chunks too and are gated only on `ZUN_GC_NO_DENSE_INDEX`, so the dense index is active on Linux. What a missing reserved range really costs there is the address barrier: `address_barrier_sound` is never true, so every reference store goes through `write_barrier_by_record` (measured at ~6 ns more per store, which hits `gcchurn` and linked structures, not the `alloc` row). A reserved range gives the
   dense index everywhere, an address-indexed mark bitmap instead of a hash
   probe per tenured edge, and in-place forwarding instead of `RelocationMap`.
4. **Variable-size payloads into the GC heap**: `any` as an inline 16-byte
   slot, array elements, property bags. Needs (3) and a large-object path.
   This is what makes GC accounting true, and it answers failure modes 1 and 5.
5. **Interned property names**, to remove the per-operation transients on the
   dynamic-access path.
6. **Loader**: read metadata in place rather than rebuilding the interning map
   on load, and make `eval` append to the module instead of clone-and-leak.
7. **Front end**: `oxc_allocator` is used in exactly three places, all in
   `zun_syntax`, and the arena dies at the end of parsing; `zun_sema` and
   `zun_ilgen` allocate alongside it with `Box`/`Vec`/`String`. Arena-izing
   sema is the largest item here, and not recompiling the prelude on every
   build is the cheaper route to the same number.

---

## 4. Removing mimalloc

**Measured at HEAD, interleaved both ways on the development machine:**
mimalloc leads the system allocator by 9-22% on every workload, saving roughly
25-100 ns per allocation. So the dependency currently pays for itself, and
removing it today is a regression on every row.

Two things follow that are easy to state wrongly:

- **"`gcchurn`'s cost is GC, not malloc" is allocator-dependent.** It is true
  under mimalloc. Against the system allocator the same 28M allocations cost on
  the order of 1.5 s. `bench/README.md` carries this correction.
- **mimalloc works against the stability goal.** It holds 10-24% more peak RSS.
  If the objective is bounded memory rather than throughput, it is the wrong
  direction, and that is an argument for the arenas above rather than for the
  allocator.

*Inferred:* the end state "mimalloc is unnecessary" looks reachable for
execution after items 1, 2, 4 and 5, because mimalloc's advantage is a
per-allocation constant and those items drive the count toward zero. It does
not look reachable cheaply for *compile* time, where the 22% stands until the
front end changes. The criterion for dropping it should be an interleaved A/B
inside noise on every row, not an argument.

---

## 5. Open items from the .NET comparison

- **`obj_literal` is the one honest large gap** against .NET 10 (1,005 ms
  against 220 ms). It is the only loop in `bench/dotnet/suite.ts` that never
  reaches Tier 1: `loop b_literal@0x0019 stays interpreted: numberCoerceStrict
  of an operand that is not a boxed f64`.
- **A class with an `any` field keeps its allocating loop in Tier 0** —
  *measured* via `ZUN_JIT_TRACE=1` on a `gcchurn`-shaped probe, reported as
  "field kind not lowered: NewObj". `bench/gcchurn.ts` therefore runs
  interpreted throughout, which is worth knowing before reading any `gcchurn`
  number as a statement about the JIT.
- **`virtual` and `array` in that suite are probably folded by RyuJIT** and
  should be confirmed before being treated as targets.
- **Per-operation costs still unattributed**, measured only by difference:
  about 4.00 allocations per node on a traversal through an `any` local, about
  11 per `throw`, about 17 per `instanceof` iteration, and 8.07 per `dynprops`
  iteration.

---

## 6. `alloc`: measured, and why it is the structural item and not a tweak

State of `bench/dotnet` after the remainder and coercion-guard commits, same
idle Linux box, .NET 10 alongside:

| case | .NET | Zun | |
|---|---|---|---|
| `local` | 79.2 ms | 52 | Zun ahead |
| `mod_static` | 84.2 | 50 | Zun ahead |
| `class_static` | 84.8 | 51 | Zun ahead |
| `field` | 85.9 | 53 | Zun ahead |
| `two_hops` | 86.6 | 54 | Zun ahead |
| `obj_literal` | 220.5 | 56 | Zun ahead |
| `call` | 82.7 | 49 | Zun ahead |
| `fib30` | 7.3 | 11 | 1.5x |
| **`alloc`** | **36.3** | **226** | **6.2x — the gap** |
| `virtual` | 5.5 | 16 | probably folded by RyuJIT |
| `array` | 6.1 | 37 | probably folded by RyuJIT |
| `string` | 7,786.7 | 70 | C# artefact, not a win |

`alloc` compiles — `ZUN_JIT_TRACE=1` is silent for it — so this is native code
against native code: ~75 ns per object against .NET's ~12 ns.

**Measured, and it rules out the obvious reading.** Patching `collection_due`
to return `false` (no collection at all) made the same workload *slower*, 542 ms
against 434 ms standalone. Collection is not the cost; it is a saving, because
it recycles the per-object `Record` and keeps the side structures from growing.
What costs is the per-object bookkeeping itself: every `new` writes an identity
hash, builds a `Record` (address, field count, payload slots, alive, marked,
generation), pushes it, inserts into `AddrIndex`, pushes to `nursery_records`,
and updates the nursery byte count. .NET's allocation is a pointer bump, a
limit compare and one header store.

*Caveat on the figures:* `alloc` measures 226 ms inside the suite and 434 ms
standalone, because by the tenth benchmark the heap has grown and the budget
with it. Any work here must A/B the same program, not these two numbers.

So this row is backlog item 3 and 4 — a reserved address range, an
address-indexed mark bitmap, and bookkeeping that lives in the object's own
header instead of a `Record` beside it — and not a contained fix. It is the
largest remaining item in this file and the one with a real benchmark attached.

---

## 7. The `any`-field store lowering: written, compiles, and wrong

Attempted 2026-12-21 and **not landed**. The work is in
`git stash` (`wip: any-field store lowering, compiles but computes the wrong
answer`); this section is why it is there rather than in a commit.

**What it is.** A field of kind `FIELD_ANY` does not live in the object's slot;
it lives in the heap's `any_fields` side table. Tier 1 had a lowering for the
read (`zun_jit_load_any_field`) and none for the write, so one `any` field kept
every allocating loop of that class on Tier 0 — which is what `bench/gcchurn`
is. The change adds `zun_jit_store_any_field(owner, slot, tag, payload)`,
calling the same `Heap::store_any_field` Tier 0's `value::store_field` calls,
and wires it into both `stfld` and `newobj` (a class with an `any` field was not
constructible in compiled code at all).

**Four refusals had to be lifted together**, which is worth recording because
each one hid the next and only the last was visible at the start:

1. `instr_fields_ok` (`eligible.rs:484`, `:504`): `StoreField` and `NewObj`
   admitted only JIT-representable field kinds.
2. `any_operand_forms_rejections` (`eligible.rs:~2178`): `StoreField` and
   `NewObj` are not in `any_aware`, so an `any` *value* reaching them was
   refused. Lifted per field rather than per opcode — an `any` into a typed
   field must still be refused.
3. `refuse_any_operands` (`translate/any.rs:1117`): the translator's mirror of
   the same rule. It took an `Opcode` and now takes the whole instruction,
   because the decision needs the field token.
4. `op_new_obj` (`translate/objects.rs:26`): "newobj with an any field
   initializer has no lowered form".

**What happens.** All three `bench/gcchurn` loops report `osr-enter`, and the
answer is wrong: `gcchurn=3999800` against the correct `gcchurn=39998000000`.
Reduced to five nodes, the list walk sees **one** node instead of five, and the
value it sees is the head's. So the store appears to succeed and the read finds
nothing: `next` is never linked.

The same probe on a binary built from these files at `HEAD` answers `seen=5`,
so this is the change's own bug and not a pre-existing one.

**Where to look next**, in the order I would try:

- The **foreign-layout branch** in the `stfld` arm. When `class_is_known` is
  false the store takes `emit_foreign_access(FOREIGN_STORE, …)`, which stores
  *by name*, while `zun_jit_load_any_field` reads the side table by slot. If
  those are different places for the same field, the symptom is exactly this:
  a store that writes nowhere the read looks. The first version of the change
  refused that branch outright (`join.is_some()`), and the trace then said
  "stfld of an any field on a receiver of unproven layout" for both `gcchurn`
  loops — so in that benchmark the class is **not** statically known and this
  branch is the one being taken.
- The slot index in `op_new_obj`: it uses the initializer's position, matching
  the typed path's `zun_core::field_offset(i)` and Tier 0's own `store_field`.
  Verified by reading, not by test.
- Whether `build` is whole-method compiled in the probe (it is small and called
  once), which decides whether the bug is in the OSR path or the method path.

**Method note.** The bisect that would have split `newobj` from `stfld` was run
by copying one file back and building; the build failed (the signature of
`refuse_any_operands` had changed in another file) and an older binary answered,
so that result is void. Any retry has to confirm the build succeeded before
reading the number.

---

## 8. `any`-field store: landed, with one regression nobody has explained

Section 7 above described this change as written-and-wrong. It is now landed
(`1af90cc8`) and correct; what follows replaces that section's open questions.

**The bug was the payload word, not the foreign path.** `AnyVal` splits a
carrier into `bits | obj`, and for a managed reference the address is in `obj`;
`join_payload` rebuilds the single word a boundary wants. The first version
passed `any.bits`, so every object stored into an `any` field became an
object-tagged carrier with a null payload: `gcchurn` answered 3,999,800 against
39,998,000,000, and a five-node list walked one node. The foreign-layout branch
— the leading hypothesis in section 7 — was never the problem; `pack_bridge_args`
already carries an `any` as its two words.

Two further mistakes, both caught by the suites rather than by reading:

- `require_reference_agreement` rejected a typed value into an `any` field
  before the lowering was reached. The store has to box what it is given, since
  `o.f = 1` and `o.f = other` push a number or a reference, not a carrier.
- `refuse_any_operands` returned early for the whole `newobj`, dispensing with
  the check for every initializer, so an `any` for a *typed* field passed the
  gate and failed later inside the translator.

**Why the relaxation is gated on `in_loop_region`.** A method that reaches an
`any` field can still meet a different unlowered shape further on — a numeric
array store of an `any` is the one `equivalence_builtin_bridge` exposed — and
in a whole-method translation eligibility saying yes while the translator says
no is a hard compile failure. In a loop region the same disagreement only keeps
the loop interpreted. **That asymmetry is a general fact about this codebase
and worth reusing**: a relaxation is cheap to try in a loop region and
expensive to try for a method.

### The open item: `bench/alloc_obj` is 11% slower

1,026 ms before, 1,138 ms after, reproducible in both measurement orders on an
idle box. What is known:

- Its class `P { x: number; y: number }` has **no** `any` field, so none of the
  new code paths should be reached for it.
- `ZUN_JIT_TRACE=1` output is identical to the baseline's: the same loop
  `osr-enter`s and nothing is declined in either build.
- `bench/alloc_none` — the same arithmetic without the allocation — is 3 ms in
  both, and `compute_fn` is 217 ms in both, so it is not the loop or the
  arithmetic.
- A hello-world run is 47 ms in both, so it is not process start-up and not
  extra JIT compilation at load.
- The output is byte-identical, as are all 324 conformance fixtures.

So the cost is in the allocating path of a class the change should not touch,
and it is not translation time. Unexamined leads, in order: whether
`op_new_obj`'s per-field `field_is_any` lookup changed the emitted store
sequence for a typed field after all (read as identical, not verified against
the disassembly); whether the extra imported symbol perturbs the JIT module's
layout; and whether the measurement is sensitive to the heap's state in a way
`alloc_none` is not.

It landed because the same series is -2.3 s on `gcchurn` against +0.11 s here,
but an unexplained regression in the allocation path is exactly the kind of
thing that is cheap to find now and expensive later.

### Correction: the `alloc_obj` regression is ~3%, not 11%

Re-measured on a healthy machine, eight alternating pairs, minimum of eight:

    alloc_obj   base 660 ms   new 679 ms   +2.9%
    gcchurn     base 8,424    new 7,051    -16.3%

The 11% above came from a box whose baseline for the same benchmark was
1,026 ms against this one's 660 — about 55% slower overall, where a ratio is
not trustworthy. **Both figures were taken with interleaving and in both
orders, which is why this took a second machine to catch: interleaving removes
ordering bias, not a machine that is uniformly degraded.** Any ratio from a run
whose absolute numbers are far off the usual should be re-taken before it is
written down, and this file had it written down twice.

A per-hunk bisect on the healthy machine puts the residual where it should be —
spread across the eligibility and translator changes, which only cost
translation time:

    all four hunks reverted (baseline)   667 ms
    plus eligible.rs                     678
    plus any.rs and mod.rs               690
    minus the newobj hunk                691

So the remaining ~3% is the cost of eligibility and the translator doing more
work per instruction, paid once per compile. It is not in the generated code,
which is what the original 11% implied and what made it alarming.

---

## 9. Refusals converted, and one that is load-bearing for a reason nobody wrote down

Running record of the "a refusal is not correctness" pass, so the next one does
not re-derive it.

| refusal | verdict | outcome |
|---|---|---|
| `numberCoerceStrict` outside the boxed-f64 shape | conservatism, convertible | tag guard + deopt exit (`956bc36c`); `obj_literal` 999 -> 56 ms |
| `looseEquals` against a literal null | conservatism | inline nullish test (`850792d8`); `gcchurn` -13% |
| `any`-field store / `newobj` | missing lowering | thunk + four lifted gates (`1af90cc8`); `gcchurn` -23% |
| closure anywhere in the method refuses OSR | **reason expired** | narrowed to the hazard (`243ce3fe`); 507 refusals -> 33, 45 native loops -> 64, and **two pre-existing test failures were its doing** |
| string in an `any` slot | **reason expired, refusal still needed** | reverted, see below |

### The string case: a stale reason that was also protecting a real bug

**Landed in `22565f76`** after the bug it exposed was fixed. What follows is
the original entry, kept because the sequence is the point.


`packs_into` refuses `(Value::Str(_), JitKind::Other)` with the comment "a
string would be interned on every call (the table is append-only)". That reason
**did** expire: `d29335e8` (2026-11-29) made the string handle table collected,
and `pack_builtin_result` already interns through the sweep-aware
`Heap::intern_string_for_compiled`.

Admitting it works, and is worth something: 64 loops reaching native code
became **86**, and `osr-skip` fell from 212 to 188 over the 324 fixtures.

It also **breaks a fixture**. `tests/syntax/scoping-functions-and-calls.ts`
stops with `EvalError: code generation from strings disallowed` where it used to
run to the end. A method taking a string in an `any` parameter now runs
compiled, and compiled code cannot generate code from a string, so it raises
where Tier 0 would have evaluated. The refusal was keeping `eval` on the tier
that can do it, which is not what its comment says it is for.

Reverted. The prerequisite is that compiled code reaching `eval` **bails to
Tier 0 instead of raising** — at which point the string relaxation is free and
worth 22 loops. That bail is its own change, and it is a correctness
improvement on its own terms: raising `EvalError` because of which tier
happened to run is a tier-visible behaviour, which the equivalence rule forbids.

The general lesson, and the reason this table exists: **a stale rationale does
not mean a removable refusal.** Two of the five above had expired reasons; one
of those two was still doing necessary work, and only the fixture corpus said
so. The closure guard was safe to narrow because its hazard is covered
elsewhere by the VM's own value-level gates; the string refusal had no such
backstop.
