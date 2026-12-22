# Zun execution micro-benchmarks

Representative workloads for timing the VM at runtime, used to find where
execution time actually goes (as opposed to static code hunting).

## Running

```sh
cargo build -p zun_cli --release
powershell -File bench/run.ps1
```

`run.ps1` separates **compile** time (`zun build` → `.zm`) from **execution**
time (`zun run <file>.zm`, best of 3), so the interpreter/JIT cost is isolated
from the front-end.

## Workloads

| file | stresses |
|------|----------|
| `compute.ts` | tight numeric loop at **module top level** |
| `compute_fn.ts` | the *same* loop wrapped in a function |
| `methods.ts` | typed class method dispatch + field access + allocation |
| `dynprops.ts` | dynamic `any` object property read/write |
| `instanceofb.ts` | dynamic `instanceof` in a loop |
| `gcchurn.ts` | allocation churn → GC marking / minor collections |
| `errors.ts` | `throw` / `catch` in a loop |

## Headline finding (2026-11-10), superseded -- see below

The finding below was true when written and is **no longer true**, and the
reason is not the one this file gave for three weeks. The top-level loop is
**no longer interpreted**: it is OSR-compiled out of the module entry frame.

Per-iteration cost settles it. Both files run the identical 50 x 1,000,000
iterations of `sum = sum + (i * 3 - 1)`:

| | total | per iteration |
|---|---|---|
| `compute.ts` (top level), 2026-11-10 | ~39,300 ms | ~786 ns |
| `compute.ts` (top level), 2026-12-01 | 326 ms | **6.5 ns** |
| `compute_fn.ts` (in a function), 2026-12-01 | 137 ms | 2.7 ns |

6.5 ns is about 20 cycles for a three-operation loop body. A bytecode
interpreter cannot do that; 786 ns is what interpreting it looked like. So the
~297x collapsed to ~2.4x because the loop is now compiled, and the residual
2.4x is OSR overhead and whatever the OSR entry's local kinds cost -- **not
interpretation**.

`ZUN_JIT_TRACE=1` prints nothing for `compute.ts`. **That was read here as the
confirmation ("the trace reports declines, and there is no decline"), and the
inference was unsound.** The trace only reported the declines reached while
*building* an OSR entry; every decline taken *after* a build -- a local that
does not pack into its declared kind (re-tested on every back-edge and not
cached), the ping-pong demotion, a failing OSR entry call, a local-count
mismatch -- printed nothing at all. Silence therefore covered both "compiled"
and "refused on every single iteration", and the per-iteration numbers above
are the only thing that distinguished them.

Fixed 2026-12-10, in two halves:

- those declines now print a line prefixed `[jit] osr-skip`, once per (method,
  loop header, reason) so a per-back-edge refusal reports once instead of two
  million times;
- and a loop that *does* reach native code now says so, once, as
  `[jit] osr-enter`. Silence no longer has to be interpreted at all.

Both prefixes are deliberately **not** `[jit] loop`, which `build_osr_loop`
uses and which the JIT census counts; the census is unchanged at 175 loops /
25 methods with an identical identifier list.

Measured over a patched `../rts/bench/analytic.ts`: **118 loops `osr-enter`,
20 loops `osr-skip`** -- 20 loops that were built, counted as compiled by
anyone reading the old silence, and then refused on *every* back-edge. 13 of
them hold an `Any` in a local whose compiled entry declares `Object`, 5 hold an
uninitialized slot against an `f64`, 2 hold a `Str` against `Other`. None of
that was visible before.

### The realm-store mirror, and `ZUN_MIRROR_TRACE=1`

A top-level `let` whose name appears as an identifier word anywhere inside any
function body -- the prelude's included -- gets its writes *mirrored* to the
realm global store, so the loop body carries a `const.str` + `box.any` +
`globalSet` builtin call on top of the plain store. Measured on a 2M-iteration
top-level loop, release build, A/B/A:

```
let sum  = 0; …   2046 ms
let zzq7 = 0; …      3 ms
let sum  = 0; …   2130 ms
```

**680x, from the variable's name alone.** The cause is
`collect_identifier_words` in `crates/zun_sema/src/check/mod.rs` (a word scan
over the source text of every function span) feeding `globals_read_in_functions`,
which `check/expr/assign.rs` consults. `sum` occurs in the prelude; `zzq7` does
not.

Re-measured 2026-12-10 end to end (`zun run` of the `.zm`, A/B/A): 1687 /
66 / 1652 ms, which is the same effect with ~60 ms of process start-up in it.
**And `[jit] osr-enter` settles what the silence could not: both loops are
entered natively via OSR** (`<main>@0x0045` and `<main>@0x0035`). There is no
hidden OSR decline here -- the whole factor is the mirror's `box.any` plus a
`globalSet` host call executed inside the compiled loop, once per iteration.
An earlier reading of this file blamed two silent OSR declines; that was a
guess, and the instrument contradicts it.

It used to be findable only by disassembling `<main>` and recognising the
triple. `ZUN_MIRROR_TRACE=1` now names each mirrored binding at compile time:

```
[sema] realm-store mirror on `sum`: every module-scope write to it also emits
box.any + a globalSet builtin, because the name appears as an identifier word
inside some function body (globals_read_in_functions)
```

**Fixed for numeric bindings, 2026-12-12, and the paragraph above is now
history.** The mirror is still there; its storage changed. A top-level `let`
initialised from a number literal, every assignment to which is syntactically a
number, gets an `f64` static field of the synthetic `<Module>` type, so the
mirror is one `stsfld` and a read inside a function is `ldsfld` -- neither is a
host call and both are lowered by the typed translator. A binding nothing
assigns to folds to its literal instead. (The annotated spellings
`let sum: number = 0` and `const N: number = 5` already did both; the
annotation requirement is what went away.)

Re-measured the A/B/A above in one session, interleaved, end to end:

```
                before (773b0dcf)        after
let sum         1997 / 1567 / 1431 ms    470 / 154 / 128 ms
let zzq7         143 /  142 /  113 ms    135 / 131 / 115 ms
```

The 680x from the variable's name alone is gone. `ZUN_MIRROR_TRACE=1` now says
which of the two forms a mirrored name got, so a measurement cannot read a
`stsfld` mirror as the expensive one.

**What this did not fix, measured on `../rts/bench/analytic.ts`:** a module
binding read by a closure *at module scope* is not a `globalGet` at all -- the
closure captures the entry's local, and a captured-and-assigned local is
cell-boxed, so each read is `ldloc env; lddyn "cell"; unbox.any;
lddyn "value"; unbox.any` against a `DynamicObject` environment. So
`machine Math.floor captured` only fell 1678 -> 1068 ns (the write mirror,
nothing else), `machine Math.sqrt captured` 1648 -> 1114, and the read-only
`machine mask by captured` did not move at all (122 -> 130 ns, against
`mask by literal` at 4.6). The `alloc ... escaping` rows did not move either
(1281.74 ns before and after): their `KEEP` is `let KEEP: any = null`, and
both mechanisms admit only `f64`. 169 `[jit] loop` refusals, 142
`osr-enter`, 2 `osr-skip`, unchanged.

What remains true from the old finding: whole-method eligibility of `<main>` is
still refused (a module body almost always contains a dynamic op, and the std
prelude's `any` statics are folded into the entry), so the *method* is never
Tier 1. Only its loops are, through OSR. The quoted text below is kept for its
soundness note, which still holds.

> The JIT compiles **functions/methods**, not the module top-level entry, and
> eligibility is per-method all-or-nothing. The module body almost always
> contains a dynamic op (`console.log`, a module `let` binding mirrored to the
> realm store, etc.), so the **entire top-level -- including any hot loop in it
> -- runs in the Tier-0 interpreter.**
>
> Measured: `compute.ts` (top level) **~39,300 ms** against `compute_fn.ts` (in
> a function) **~132 ms**, i.e. **~297x faster** once it is inside a function.

JITting the module entry as a whole method (as .NET does for `Main`) is still
deferred -- a heuristic that drops the realm-store mirror for "unread"
top-level bindings was prototyped and reverted because it silently breaks
self-reassigning top-level functions, nested function expressions, exports and
`eval` (the soundness analysis is whole-program, not local). The 2026-12-12
change above does **not** reopen that: it keeps the mirror and changes where it
stores, so no reader loses sight of a binding, and the proof it needs is local
to one binding's initializer and its assignment sites.

## Measured 2026-12-01 (exec x3 min, ms)

| workload | ms |
|---|---|
| `compute` (top level) | 326 |
| `compute_fn` (in a function) | 137 |
| `methods` | 3069 |
| `dynprops` | 1867 |
| `instanceofb` | 199 |
| `gcchurn` | 10274 |
| `errors` | 1579 |

**The top-level penalty is ~2.4x, not ~297x, and it is OSR overhead rather than
interpretation.** The guidance "put hot work in
functions" still pays, but it is now one of the smaller effects in this table,
not the dominant one. `gcchurn` and `methods` are where the time is.

Two cautions about reading this table, both learned the hard way:

- **This machine drifts 30%+ within a session.** Only same-session interleaved
  A/B against a real build means anything. Two runs of the same binary here
  gave `gcchurn` 10274 and 11811 -- a 15% spread, wider than most wins worth
  chasing.
- **These numbers go stale fast and have been trusted after they rotted.** The
  39,300 ms above was quoted as current for three weeks after it stopped being
  true, and it was used to pick optimization targets. Re-measure before
  choosing a target; do not cite this table without checking its date against
  `git log`.

## `call_t0.ts` / `call_t0_floor.ts`: the cost of one interpreted call

These two isolate a **Tier 0** call: the same loop with and without a call to a
one-line callee. Both files carry an unreachable `CallRest`, inside the loop
where there is one, so the JIT declines the callee (`method add3 stays
interpreted: opcode CallRest`) *and* the caller's loop (`loop run@0x0014 stays
interpreted`). Both declines are needed: with the `CallRest` outside the loop the
caller still reported `osr-enter run@0x0033` and ran natively, and the
measurement was of Tier 1, not Tier 0. `DEFAULT_THRESHOLD = 2` in
`crates/zun_vm/src/jit_hook.rs` is why an *eligible* callee cannot be used at
all: it leaves Tier 0 after two calls.

Always confirm with `ZUN_JIT_TRACE=1` before trusting a number here, and read the
trace the right way round: a *decline* prints, a compile does not, so silence
means compiled.

Committed numbers, 20,000,000 calls, release, best of 3:

| | total | per iteration |
|---|---|---|
| `call_t0.ts`, 2026-12-13 (before `PreparedMethod`) | 10,988 ms | 549 ns |
| `call_t0_floor.ts`, 2026-12-13 | 4,645 ms | 232 ns |

so 317 ns for the call itself.

## mimalloc as the default global allocator (2026-12-18)

`zun_cli` installs `mimalloc` as the `#[global_allocator]` of the `zun` binary,
through a default-on `mimalloc` feature; `--no-default-features` restores the
system allocator, which is the baseline every number below is measured against.
Only the binary installs it, so embedding `zun_cli` as a library leaves the
host's choice alone.

It serves the **Rust-side** allocation -- front-end `Vec`/`HashMap`, Cranelift,
`DynamicObject` maps, strings, frames -- and **not** the object heap, which
`zun_gc` bump-allocates in chunks of its own. That split predicts the shape of
the table and the table confirms it: the purely numeric loops barely move, the
allocation-heavy workloads gain ~17%.

Method: two release binaries kept side by side and measured interleaved, best
of 3, **in both orders**, because this machine drifts and whichever build runs
second gets a warm file cache. Deltas are mimalloc against the system
allocator; negative is faster.

| workload | compile A->B | compile B->A | exec A->B | exec B->A |
|---|---|---|---|---|
| `compute` | -41.0% | -21.6% | -24.5% | -8.0% |
| `compute_fn` | -32.1% | -25.6% | -5.3% | -2.8% |
| `methods` | -33.0% | -17.1% | -23.7% | -17.7% |
| `dynprops` | -22.6% | -23.8% | -12.6% | -12.7% |
| `instanceofb` | -26.2% | -22.3% | -7.6% | -7.7% |
| `gcchurn` | -31.9% | -22.2% | **+9.6%** | -16.9% |
| `errors` | -14.7% | -17.1% | -15.8% | -17.3% |

Compile time is ~17-25% lower on every workload, in both orders.

**`gcchurn` disagreed with itself across the two passes (+9.6% / -16.9%)**, and
it is the heaviest row in the file, so it was re-measured alone: 6 alternating
pairs, swapping which binary goes first each time.

```
min   sys  9,064.7   mi  7,679.0   -15.3%
mean  sys 10,331.7   mi  8,859.2   -14.3%
```

So mimalloc wins there too, and the `+9.6%` was noise: the system-allocator
runs alone spanned 9,064 - 13,083 ms in that series. **One interleaved pair is
not enough for `gcchurn`** -- its spread is wider than most wins worth chasing,
which is the caution in the 2026-12-01 section, met in practice.

### The cost: peak working set

| workload | sys | mi | delta |
|---|---|---|---|
| `methods` | 16.0 MB | 17.6 MB | +10.0% |
| `dynprops` | 16.7 MB | 18.7 MB | +12.0% |
| `gcchurn` | 44.6 MB | 55.5 MB | **+24.4%** |
| `errors` | 18.9 MB | 20.6 MB | +9.0% |
| `zun build methods.ts` | 21.9 MB | 20.5 MB | -6.4% |

mimalloc holds memory in thread-local heaps, so the runtime now retains in two
layers: its own GC heap and the allocator under it. ~10% on most workloads,
+24% on allocation churn. Compile-time RSS is slightly *lower*.

Equivalence: 60 fixtures from `tests/*/` produce byte-identical output under
both binaries.

> **Taken under load.** A separate `cargo`/`rustc` build was running on the
> machine throughout this series. That is the likely source of the wide spread
> (`gcchurn` under the system allocator alone ranged 9,064 - 13,083 ms) and of
> the two passes disagreeing on its sign. Interleaving and both-orders keep the
> *direction* trustworthy -- every workload moves the same way in both orders,
> and the re-measured `gcchurn` agrees -- but treat the magnitudes as a floor on
> noise, not as settled figures. Re-measure on an idle machine before quoting
> any single percentage.

## Allocation census (2026-12-18): where the Rust-side `malloc` traffic is

`cargo build -p zun_cli --release --features allocstats` swaps in a counting
allocator over the system one and prints a census at exit. It counts, so a run
under it says *where* allocations are and never how fast anything is. Measured
on an idle 8-vCPU/50 GB Linux box, because the local machine was loaded.

| workload | allocs | total | peak live | `<=32B` share |
|---|---|---|---|---|
| `methods` | 12,191,790 | 541 MiB | 6.3 MiB | 66% |
| `dynprops` | 8,137,614 | 509 MiB | 6.3 MiB | 50% |
| `gcchurn` | 36,090,332 | 2,149 MiB | 33.6 MiB | 56% |
| `errors` | 2,189,935 | 193 MiB | 34.8 MiB | 49% |
| `zun build methods.ts` | 305,087 | 30 MiB | 11.8 MiB | 70% |

Total against peak live is ~100:1 and two thirds of the blocks are 32 bytes or
less: this is churn, not working set.

### Which operation pays, by difference

Four probes, 2,000,000 iterations each, differing by one construct:

| probe | allocs | per iteration |
|---|---|---|
| empty numeric loop | 69,806 | baseline |
| + 2M calls to `add3(i)` | 69,840 | **+0.00** |
| + 2M `new Point(i, i+1)` | 8,190,844 | **+4.06** |
| + 2M `p.dist()` on top | 12,191,787 | **+2.00** |

**A plain function call costs no allocation at all** -- 34 allocations for two
million calls -- which is the direct native call of `c4e4df0e` working. What
costs is `new` (4 per object) and a method call (2 per call), and both numbers
are flat per operation rather than amortised, so they are per-crossing costs,
not container growth.

The GC's own object path is not the source: `alloc_with_payload` bump-allocates
into a nursery chunk and `AddrIndex::insert_bump` writes into a dense slot
array; neither allocates.

**An earlier revision of this section blamed the JIT-to-interpreter bridge
(`bridge_call` building a `Vec<Value>` per crossing). That was wrong, and it
was written here as fact without being traced.** `bridge_call` is never reached
in `methods.ts`. The real chain, verified by reading the code:

- `new Point(...)` lowers to `NewObj; Dup; args...; CallVirt ctor`
  (`zun_ilgen/src/expr/data.rs:70`).
- OSR refuses any loop whose IL range contains `NewObj`/`NewArray`:
  `region_allocates` (`zun_vm/src/jit_hook.rs:336`) gates `OsrLoop::Rejected`
  (`jit_hook.rs:542`). The gate was added in `0765a7b2` because OSR made
  `methods.ts` ~2x *slower*: the native evacuating collection cost more than it
  saved.
- So **the `methods.ts` loop never leaves Tier 0**, and the allocations are in
  the interpreter's own opcode arms plus the interpreter-to-JIT fast entry:
  the `kinds` `Vec` and `pop_n` of the `NewObj` arm (`zun_interp/src/lib.rs:1953`
  and `:1979`), the `pop_n` of the `CallVirt` arm (`:2255`), and the roots
  `Vec<Obj>` in `Jit::call_fast` (`zun_codegen/src/lib.rs:1964`).

That also explains the probe table: `add3`'s loop has no `NewObj`, so it *is*
compiled, and a `Call` inside compiled code has always been a direct native
call. The zero was never about the callee being a plain function; it was about
the *caller's loop* being eligible.

> Still owed: the `ZUN_JIT_TRACE=1` run that would show the decline line
> directly. The machine could not complete a traced run while this was written.

### What this rules out

An interpreter frame arena, on the `FrameDataAllocator` model, was prototyped
first -- a thread-local pool handing `ExecutionFrame` its `locals` and `stack`
buffers and taking them back on drop. It changed the census by **3 allocations
out of 12,191,399**, because the calls in these workloads do not go through an
interpreted frame at all. The prototype was reverted. The lesson is the order:
the census should have come before the design.

The fix these numbers point at is not a faster allocator and not an arena.
Constructors and methods do not fall off the native path *inside* compiled
code: `NewObj` lowers to `zun_rt_alloc` whose fast path allocates nothing
Rust-side, and `CallVirt` is a vtable load plus `call_indirect`, with the
bridge only on the cold null-slot path. What is left is three things, in this
order:

1. Make the Tier 0 `NewObj` and `CallVirt` arms stop allocating (drop the
   `kinds` `Vec`, read the operands in place instead of `pop_n`). Needed
   whatever happens to tiering, since Tier 0 is the always-correct fallback.
2. Let `Jit::call_fast` root without building a `Vec<Obj>` per call.
3. Reconsider the allocating-loop OSR gate. It is a *measured* trade-off from
   November and the GC has changed since (bump nursery), so lifting it needs
   its own interleaved A/B, not an argument.

## The allocating-loop OSR gate is gone (2026-12-19)

`JitHook::region_allocates` refused OSR for any loop whose IL range contained
`NewObj`/`NewArray`, from `0765a7b2`: in November 2026 the transfer measured
about **2x slower** on `methods.ts`, because the native nursery filled as fast
as the interpreter's and the evacuating native collection cost more than the
native loop saved. That refusal is why `methods.ts` never left Tier 0, which is
what the allocation census of 2026-12-18 ran into.

Two things changed since: the bump nursery, and `NewObj` plus the call arms no
longer allocating Rust-side. So the trade-off was re-measured rather than
argued, interleaved in both orders, on an **idle 8-vCPU Linux box** (the local
machine was loaded, and its own run agreed: -90.9% and -1.4%):

| workload | gated | OSR allowed | delta |
|---|---|---|---|
| `methods` | 1,915 ms | 166 ms | **-91.3%** |
| `gcchurn` | 10,896 ms | 10,385 ms | **-4.7%** |
| `alloc_obj` | 699 ms | 702 ms | +0.4% |
| `escape_gc_stress` | 78 ms | 78 ms | 0.0% |
| `dynprops` | 1,884 ms | 1,919 ms | +1.9% |
| `errors` | 423 ms | 429 ms | +1.4% |

The gate cost 11x on `methods` and bought nothing on the two workloads it was
written for: `gcchurn` is *faster* without it and `alloc_obj` is inside its own
noise. So it is removed, and `allocating_loop_stays_interpreted` is now
`allocating_loop_transfers_and_matches`.

Conformance is byte-identical to the pre-change report: 270 pass, 305
reachable, 88.5%.

### Measured 2026-12-19, idle 8-vCPU Linux box (exec best of 3, ms)

| workload | ms |
|---|---|
| `compute` | 228 |
| `compute_fn` | 223 |
| `methods` | **159** |
| `dynprops` | 1,881 |
| `instanceofb` | 127 |
| `gcchurn` | 10,410 |
| `errors` | 435 |
| `alloc_obj` | 683 |

Not comparable to the 2026-12-01 table above, which was taken on the Windows
development machine; `methods` went 3,069 -> 159 across both the hardware
change and this series, and only the A/B above separates the two causes.
`gcchurn` is now far and away the slowest row, and the census says most of its
remaining allocations are on the `any` field paths (`n.next = head`, `p.v`),
which have not been traced.

## The series end to end (2026-12-20), and what `gcchurn` says about it

Seven commits, from the allocation census through the `any`-field side table.
A/B against the tree as it stood before any of them (`7aa28d85`), both
binaries built from the same toolchain on an **idle 8-vCPU Linux box**,
interleaved in both orders, best of four:

| workload | before | after | delta |
|---|---|---|---|
| `methods` | 2,080 ms | 167 ms | **-92.0%** |
| `errors` | 523 ms | 444 ms | -15.1% |
| `instanceofb` | 151 ms | 132 ms | -12.6% |
| `dynprops` | 2,021 ms | 1,875 ms | -7.2% |
| `gcchurn` | 10,690 ms | 10,437 ms | **-2.4%** |
| `alloc_obj` | 692 ms | 688 ms | -0.6% |
| `compute_fn` | 227 ms | 225 ms | -0.9% |

Nearly all of `methods` is the OSR gate; the rest of the table is the
allocation work.

**`gcchurn` is the result worth reading.** Its allocation count fell 22%
(36,090,332 -> 28,038,464) and its time fell **2.4%**. So the allocations were
not what it was spending its time on: it is dominated by GC marking and
collection of 4,000,000 live-then-dead objects, which no amount of `malloc`
removal touches. Two things follow:

- Removing an allocation is worth doing where allocation is the cost, and the
  census is how you tell. It was the cost on `methods`; it is not on `gcchurn`.
- `gcchurn` stays the slowest row in this file by a factor of 60, and the next
  change for it is in the collector, not the allocator. Its remaining
  per-iteration allocations (~2.9 on the stores, ~4 per node on the traversal,
  both on the dynamic-access path through an `any` local) are worth removing
  for their own sake, but this table says not to expect them to show up here.

Equivalence for the whole series, run on the same box where the full suite fits
in memory: `cargo test -p zun_vm --no-fail-fast` gives **1,105 passed / 30
failed**, against **1,098 / 30** on the pre-series tree, and `diff` of the two
failure lists is empty. The +7 are this series' new tests; the 30 are
pre-existing on Linux.

## Against .NET 10, case by case (2026-12-20)

`bench/dotnet/` holds a matched pair: `suite.ts` and `Program.cs`, twelve
shapes, same constants, same iteration counts. Both were run on **one idle
8-vCPU Linux box** with .NET 10.0.405, so the comparison is same-machine.

| case | .NET | Zun before | Zun after | note |
|---|---|---|---|---|
| `local` | 79.2 ms | 282 ms | **50 ms** | |
| `mod_static` | 84.2 | 297 | **50** | |
| `class_static` | 84.8 | 294 | **50** | |
| `field` | 85.9 | 287 | **53** | |
| `two_hops` | 86.6 | 295 | **53** | |
| `call` | 82.7 | 279 | **49** | |
| `virtual` | 5.5 | 15 | 16 | .NET likely folds the loop |
| `array` | 6.1 | 37 | 42 | .NET likely hoists the load |
| `alloc` | 36.3 | 212 | 195 | |
| `obj_literal` | 220.5 | 1,268 | 1,005 | Zun's loop stays on Tier 0 |
| `string` | 7,786.7 | 35 | 35 | not a Zun win; see below |
| `fib30` | 7.3 | 11 | 11 | |

Three of these rows should not be read as scores:

- **`string` is a .NET artefact, not a Zun win.** It is `s = s + "x"` 200,000
  times, which is quadratic against immutable strings. A `StringBuilder` would
  erase the row. Do not quote the 222x.
- **`virtual` at 5.5 ms and `array` at 6.1 ms are too fast for 3,000,000
  iterations.** RyuJIT is very likely devirtualising and hoisting the whole
  loop body. Before treating either as a target, confirm what .NET actually
  executes; a benchmark the other compiler deletes is not a comparison.
- **`obj_literal` is the one honest large gap left.** `ZUN_JIT_TRACE=1` says
  `loop b_literal@0x0019 stays interpreted: numberCoerceStrict of an operand
  that is not a boxed f64`. It is the only loop in the suite that never reaches
  Tier 1, and it is the dynamic-property path.

The six rows that moved are one cause, diagnosed by difference and fixed in
`zun_core::float_rem`: see that module, which records the measurement in full.
The lesson it carries is the generalisable part -- **six shapes at an identical
factor were one cost, not six problems**, and the uniformity is what said so.

## Correction: "its cost is GC, not malloc" was allocator-dependent

The section above on the end-to-end series says `gcchurn`'s allocation count
fell 22% while its time fell 2.4%, and concludes that its cost is GC marking
rather than `malloc`. **That conclusion holds only under mimalloc**, which is
the default and which makes an allocation cheap. Measured against the system
allocator on the same machine, the same 28M allocations cost on the order of
1.5 s, and mimalloc is 9-22% ahead on every row of this file at HEAD.

So the honest statement is narrower: *with mimalloc installed*, removing an
allocation from `gcchurn` buys little, because what is left is collection. The
allocations are not free in general; they are cheap because of a dependency
this project would like to drop. Any plan to drop it has to re-measure these
rows against the system allocator, not against the current default.

Two further caveats on every "idle Linux box" number in this file:

- `Arena::reserve` (`crates/zun_gc/src/nursery.rs`) returns `None` off Windows,
  so `address_barrier_sound` is never true on Linux and those runs used the
  record-based write barrier, not the dense address index. Windows and Linux
  figures are therefore not measuring the same barrier.
- mimalloc costs 10-24% more peak RSS. For a throughput target that is a trade;
  for a bounded-memory target it is the wrong direction.

## Correction (2026-12-21): `virtual` is an artefact, `array` is not

The .NET section above guessed that RyuJIT folds both the `virtual` and the
`array` loops and said each "should not be read as a score". Half of that was
right. Measured on the same idle box, each loop paired with a version written
to defeat the optimisation:

| | as written | optimisation defeated |
|---|---|---|
| `virtual` | 4.1 ms | **31.5 ms** (varying receiver) |
| `array` | 4.8 ms | **4.0 ms** (element rewritten each pass) |

- **`virtual` is an artefact, confirmed.** RyuJIT devirtualises the final
  override and hoists the loop-invariant call. With a receiver it cannot
  predict, .NET pays ~10.5 ns per call; Zun pays ~5 ns (15 ms for 3,000,000).
  **Zun's virtual dispatch is already faster than .NET's unfolded dispatch**,
  and the row only looks bad because the other compiler deletes the work. Not a
  target.
- **`array` is real.** Defeating the hoist changes nothing, so .NET genuinely
  reads 3,000,000 elements in ~5 ms (1.6 ns each) where Zun takes 37 ms
  (12 ns each). A 7.7x gap, and the largest one left after `alloc`.

### Why an element read costs 12 ns

Two causes were listed here from reading the code, and the ordering was wrong.
They are kept below with the measurement that corrects them:

1. **`number[]` is stored as `Vec<Any>`** (`zun_core::arrays::ArrayStorage`).
   Every element of a statically typed `number[]` is a 16-byte carrier, so a
   read is a carrier load plus a tag test plus an unbox, against `List<double>`'s
   raw 8-byte load. This is backlog item 4 in
   `docs/analysis/allocation-and-arenas.md`, the same item the `any` fields are.
2. **Both read paths are host calls.** `ldelem` lowers either to the `any`
   carrier read or to `array_load_f64_fref`, and both are a call per element;
   .NET's is an inlined bounds-checked load. In an OSR region the typed path is
   refused outright ("array element load in an OSR loop region needs an Any
   carrier"), and `b_array`'s inner loop is an OSR region.

#### Measured attribution (2026-12-21, 8-vCPU Colab high-mem box)

The list above names a third cost without noticing it: `Heap::array_get` is
`self.arrays.get(&(object.addr() as usize))` — **a hash lookup keyed by the
object's address, per element** (`zun_gc/src/arrays.rs:11`; `arrays` is one of
25 address-keyed `HashMap`s on `Heap`, `zun_gc/src/lib.rs:370`).

Measured in situ with `elem_read.ts` against its control `elem_noread.ts`
(150,000,000 reads; execution time only, best of 6, both probes reverted):

| build | read | control | per element |
|---|---|---|---|
| HEAD | 2,019 ms | 743 ms | **8.51 ns** |
| probe 1: one-entry memo replaces the hash lookup | 1,522 | 742 | 5.20 ns |
| probe 2: thunk returns a constant, heap untouched | 1,516 | 745 | 5.14 ns |

So the 8.51 ns splits:

| layer | cost | share |
|---|---|---|
| the `extern "C"` call itself | 5.14 ns | **60%** |
| the address-keyed hash lookup | 3.31 ns | **39%** |
| `Vec<Any>` load + tag test + unbox | ~0.06 ns | **~1%** |

**Cause 1 above is not measurably the cost.** The 16-byte carrier and its tag
test are what the structural backlog item targets, and they are ~1% of the
read. Probe 2 removes the entire heap access and lands within noise of probe 1,
which still does the carrier load: once the call is paid for, the out-of-order
core hides the loads behind it.

What this redirects the work to: the element read must be **inlined** (60%),
and inlining is impossible while the storage is only reachable through a hash
lookup (39%) — so the storage has to be reachable from the object at a fixed
offset. That is a narrower change than "variable-size payloads into the GC
heap": it needs a length word and an element pointer at fixed slots, which is
the `ArrayBuffer` shape the frozen-layout rule in `zun_core/src/lib.rs:70-88`
already defines and whose comment says "the array stage depends on it".

#### Result: the hash lookup removed (2026-12-21)

A managed array now carries a two-word cache of its dense prefix — the prefix
length and the address of its first element — in payload slots of the object
itself (`zun_core::ARRAY_ELEMENTS_LEN_SLOT`). `Heap::array_get` reads the
element from the object with no side-table lookup; `ArrayStorage` is still the
owner, and the sparse tail and everything past the prefix are untouched.

Interleaved A/B against the pre-change binary on the same box, best of 5 each,
alternating every repetition:

| workload | before | after | |
|---|---|---|---|
| `elem_read` | 2,015 ms | **1,520 ms** | **−24.6%** |
| `elem_noread` (control) | 741 | 744 | +0.4% |
| `gcchurn` | 9,576 | 9,451 | −1.3% |
| `alloc_obj` | 1,087 | 1,085 | −0.2% |
| `alloc_none` | 125 | 125 | 0.0% |
| `compute` | 284 | 284 | 0.0% |
| `methods` | 256 | 260 | +1.6% |
| `dynprops` | 3,050 | 3,070 | +0.7% |

Per element: **8.51 ns → 5.11 ns**, which lands on probe 1's 5.20 ns and probe
2's 5.14 ns — the hash lookup is gone and nothing else moved. The last four rows
are within the run-to-run noise of this harness; the array object grew by 16
bytes and every array mutation now re-syncs two words, and neither shows.

Verified: 324 fixtures byte-identical between the two binaries; conformance
268/303 from both binaries on this machine (the repo's 270/305 is the
development machine — the Colab box's Bun 1.5.0 and Node 22.24 disagree on two
more fixtures, which moves them out of the denominator for *both* binaries);
`zun_vm` 1,109/28, `zun_codegen` 549/11, `zun_interp` 387/0, `zun_gc` 240/0, all
at their documented baselines.

**The remaining 5.11 ns is the `extern "C"` call**, which is what the cache was
the prerequisite for: the JIT can now reach the elements from the object, so
`ldelem` can be lowered inline instead of calling a thunk. That is the next
step and the other 60%. (Done — see the section below.)

Caveat on probe 2: it measures a call whose callee is trivial, so it understates
nothing on the call side but also cannot separate the raw call from the
optimisation barrier it imposes on the loop (no unrolling, GC-live values spilled
around the safepoint). Both are removed by inlining, so the split between them
does not change what to do next.

#### Result: the call removed too (2026-12-21)

`LoadArray` is now lowered inline (`Translator::emit_array_load_inline`). Three
guards — the receiver is non-null, its header says it is an array, the index is
inside the cached dense prefix — and then the element is two loads at
`ptr + i * 16`. The helper call survives as the cold path, one per element
shape, so anything the guards reject is decoded exactly as before.

Interleaved A/B against the pre-change binary on the same box, best of 8 each,
alternating every repetition (a second run of 5 gave the same figures within
0.4 points):

| workload | before | after | |
|---|---|---|---|
| `elem_read` | 1,437 ms | **744 ms** | **−48.2%** |
| `elem_noread` (control) | 561 | 562 | +0.2% |
| `compute` | 222 | 220 | −0.9% |
| `alloc_none` | 102 | 103 | +1.0% |
| `dynprops` | 2,437 | 2,407 | −1.2% |
| `gcchurn` | 9,489 | 9,654 | +1.7% |
| `methods` | 262 | 242 | −7.6% |
| `alloc_obj` | 1,148 | 1,009 | −12.1% |

Per element: **5.84 ns → 1.19 ns** on this box (its baseline differs from the
run above; only the within-run pair is comparable). Against the original 8.51 ns
attribution the read is now about one seventh of what it cost, and what is left
is roughly the bounds check plus the two loads.

The last two rows reproduce across both runs and are **not** claimed as a
result: neither `methods` nor `alloc_obj` indexes an array, and `gcchurn`, which
allocates just as hard, moved the other way. Three flat controls rule out a
general "the new binary is faster" effect, so the likely cause is code layout in
the allocation path. It is recorded here so the next measurement is not
surprised by it.

Verified: 324 fixtures byte-identical between the two binaries; `zun_vm`
1,109/28, `zun_codegen` 556/11 (549 + the 7 new ones, the same 11 failures),
`zun_interp` 387/0, `zun_gc` 241/0 — all at their documented baselines.

The guards found a live bug in the cache that shipped above: `Heap::array_get`
read the object header before checking for a null address, where the side-table
lookup it replaced simply missed. A null array reference reaching the JIT
helper crashed. Fixed in `dense_prefix`, with a test in each crate.

There is also a smaller, self-inflicted one worth recording:
`eligible::array_load_is_any` reads the element as an `any` when **the next
instruction is `unbox.any`** — but an `unbox.any` immediately after is evidence
that the consumer wants an `f64`, which is the argument for the *typed* read,
not against it. The condition is sound (storage really is `Vec<Any>`, so a
typed read needs the tag) but it is written as though it were about intent.

## Current state of the pair (2026-12-21), on the fastest box yet

Taken after the remainder, coercion-guard, nullish and `any`-field commits, on
an idle 8-vCPU box noticeably faster than the ones above (.NET's `local` reads
43.4 ms here against 79.2 ms earlier), so **compare within this table, not
across the tables in this file**:

| case | .NET 10 | Zun | reading |
|---|---|---|---|
| `local` | 43.4 ms | 44 | parity |
| `mod_static` | 51.1 | 46 | Zun ahead |
| `class_static` | 51.2 | 45 | Zun ahead |
| `field` | 51.4 | 44 | Zun ahead |
| `two_hops` | 50.6 | 44 | Zun ahead |
| `obj_literal` | 104.9 | **52** | Zun 2x ahead |
| `call` | 43.2 | 44 | parity |
| `fib30` | 7.3 | 8 | parity |
| `virtual` | 4.2 | 13 | artefact: .NET folds the loop (measured) |
| `string` | 3,236.4 | 19 | artefact: quadratic concatenation in C# |
| **`array`** | **4.4** | **27** | **real, 6.1x** |
| **`alloc`** | **18.6** | **129** | **real, 6.9x** |

Eight of the twelve are at parity or ahead. The faster the machine, the closer
the arithmetic rows sit to parity rather than ahead, which is worth knowing
before quoting any single ratio: on the slower box the same rows read 50 ms
against .NET's 80.

**The two real gaps have one cause between them**, and it is not a missing
lowering: variable-size data lives outside the GC heap in `Any`-keyed side
tables. `number[]` is a `Vec<Any>`, so an element read is a carrier load plus a
tag test plus an unbox against .NET's raw 8-byte load; and an object's
allocation carries a `Record`, an `AddrIndex` insert and a nursery-list push
beside it against .NET's pointer bump. Both are the structural item in
`docs/analysis/allocation-and-arenas.md`, and neither can be closed with the
kind of guard or thunk that closed `obj_literal` and `gcchurn`.

## Correction (2026-12-21, second pass): `virtual` is a real optimisation we lack

The correction above claimed `virtual` was "an artefact, confirmed" and that
"Zun's virtual dispatch is already faster than .NET's unfolded dispatch
(~5 ns against ~10.5 ns)". **The first half is right and the second is wrong**,
and it is wrong because the probe that produced it was not clean: to defeat the
optimisation it used `all[(int)(i%2)].area()`, which adds an array load, an int
conversion and a modulo to the loop body. The 31.5 ms it measured is that
arithmetic plus a call, not a call.

Re-measured with the loop body left intact and only the receiver made opaque —
it arrives as an argument from a `[MethodImpl(NoInlining)]` producer, so the
JIT cannot see its type — plus a control with the call replaced by the constant
it returns:

| | ms |
|---|---|
| as written (receiver built in the loop's method, override final) | 4.0 |
| **opaque receiver, same loop body** | **12.1** |
| no call at all, `s = s + 2` | 3.9 |

- **The call really is eliminated when the type is known**: "as written" equals
  the no-call control to within noise.
- **A real virtual call costs .NET ~2.7 ns**, not 10.5. Zun's `virtual` row is
  13 ms against that 12.1 ms, so **the dispatch is at parity, not ahead.**

So this row is not "the other compiler deletes the work". .NET devirtualises a
final override and inlines a constant-returning body, which is an ordinary
optimisation Zun does not do — and per CLAUDE.md, Cranelift does no inlining,
so it would have to live in the IL/MIR layer. Treat `virtual` as a real item
with a known cause, not as an artefact to discount.

The lesson, and the reason both corrections are kept: **a probe written to
defeat an optimisation has to change one thing.** Mine changed four, and the
figure it produced survived into this file as a claim about Zun being faster.

## The refusal pass, end to end (2026-12-21)

Five refusals examined, four narrowed or removed, one reverted. Cumulative
effect against the tree before the pass, same box, interleaved:

| workload | before | after |
|---|---|---|
| `gcchurn` | 8,776 ms | **7,404** (-15.6%) |
| `dynprops` | 1,912 | 1,900 |
| `instanceofb` | 130 | 129 |
| `compute_fn` | 226 | 224 |
| `methods` | 165 | 168 |
| `errors` | 414 | 431 (+4%) |
| `alloc_obj` | 660 | 696 (+5.5%) |

And the metric the pass was actually aimed at, over the 324 fixtures in
`tests/`: **loops reaching native code went 45 -> 96.** Most of that is
coverage rather than time in this table, because fixture loops are cold; it
shows up as time only where a loop is hot, which is `gcchurn` here and the
early-return probe (1,000 ms -> 81) elsewhere.

The two small regressions are the same cost measured twice: eligibility and the
translator now do more work per instruction, paid once per compile, which shows
on the short benchmarks. A per-hunk bisect put it at ~3% and
`docs/analysis/allocation-and-arenas.md` records why the 11% first reported was
a degraded machine.

What this pass did **not** touch is the two real gaps against .NET, `array` and
`alloc`. Both are the storage representation, both are in the backlog, and no
amount of refusal-narrowing reaches them.

## OSR region shape: three refusals removed (2026-12-21)

The region analysis refused three shapes that are ordinary code. All three are
gone, and the measurements are on probes whose method is **not** whole-method
eligible, so OSR is the only route in; each is paired with the same loop in the
shape the analysis already accepted (83 ms).

| shape | before | after |
|---|---|---|
| `return` inside the loop | (see below) | |
| loop wholly inside a `try` | 847 ms | **85** |
| `break` to an outer loop (two exit targets) | 2,007 ms | **131** |
| a function with an early `return`, called 14 times | 5,239 ms | **569** |

The last row is the one worth reading twice. `702109c4` made a `ret` in a
region leave through the deopt exit, which is right, and measured 12x on a
**single** call. It also made every such exit count as a ping-pong deopt, so
the loop was demoted on its eighth call: 37 ms per call for calls 0-7 and
810 ms from call 8 on. A single-call probe cannot see that, and mine did not.
`650d7c97` marks the exit as leaving the loop, and
`a_loop_that_returns_is_not_demoted_as_a_ping_pong` pins the counting.

Over the 324 fixtures, loops reaching native code: **45 -> 99** across the
whole pass.

The ordinary benchmarks barely move, because none of them has these shapes:
`methods` 192 -> 185, `dynprops` 2,071 -> 1,951, `errors` 445 -> 427,
`alloc_obj` 704 -> 689, `gcchurn` 7,961 -> 8,155 (+2.4%, the translation-time
cost documented in `docs/analysis/allocation-and-arenas.md`, measured over six
alternating pairs because this row varies by 20% between runs).

### What is still refused, and why

- **A handler inside the loop body** — 40 trace lines over the fixtures, the
  largest remaining bucket. A pc inside the region would then have a different
  enclosing-handler set from the header, so the pc the interpreter rethrows at
  would route differently. Lifting it needs in-region handler blocks.
- **A `throw` in the region**, which has no deopt form: routing one would have
  to agree with the handler search Tier 0 performs.
- **A loop header inside a handler body**, where `finally` and rethrow state
  were not examined.

## `alloc`: the object's size moves into its header (2026-12-21)

`docs/analysis/allocation-and-arenas.md` §6 named this row's cause as
per-object bookkeeping written *beside* the object, and the fix as
"bookkeeping that lives in the object's own header instead of a `Record`
beside it". This is the first slice of that: the header word's unused high
half now carries the field count and the inline payload length, and `Record`
is `{addr, alive, marked, generation}` — half of what it was.

### The measurement that nearly sent this the wrong way

A microprobe calling `Heap::alloc` in a loop said 15.86 ns -> 13.77 ns per
object, −13%. End to end the same change was **+5.7% on `alloc_obj`**. Two
separate mistakes, both worth keeping:

1. **The first version of the probe did not collect.** Allocating two million
   objects with no collection made `records` and `nursery_records` grow, so
   the two `Vec::push`es paid for reallocation and first-touch page faults and
   measured 10.2 ns and 5.7 ns. With the collector running — every object dead
   immediately, as in the real workload — `records.push` is ~1.2 ns, because
   `free_records.pop` recycles. The analysis doc had already found this from
   the other direction (disabling collection made the workload *slower*); the
   probe reproduced the error anyway.
2. **`object_header` asserted its bounds with `assert!`.** That is a compare, a
   branch and a panic landing pad on every allocation, and it was the entire
   regression. As `debug_assert!` — the allocator's "an object fits in one
   chunk" assertion already refuses anything that could truncate — the same
   change becomes a win.

### Result

Interleaved A/B, best of 12, alternating every repetition:

| workload | before | after | |
|---|---|---|---|
| `alloc_obj` | 1,002 ms | 989 | −1.3% |
| `gcchurn` | 9,705 | 9,551 | −1.6% |
| `methods` | 243 | 242 | −0.4% |
| `bench/dotnet` `alloc` row | 194–197 | 186–192 | **≈−3.5%** |

Modest, and much less than the probe promised, for a reason worth stating:
**a size is read far more often than it is written.** Allocation writes it
once; marking, sweeping, free-list bucketing and relocation all read it. Moving
it from a dense `Record` array into the objects themselves trades a cheaper
write for scattered reads, and most of the saving goes back. What survives is
the halved `Record`.

The value of the slice is therefore as much structural as it is the 3.5%: an
object is now self-describing, which is what a linear walk over a bump-allocated
region needs. That walk is how `nursery_records` could stop being a per-object
push, which is the next candidate.

One API changed: `CompactionPlan::reclaimable_slots` is gone. A dead record's
storage has been swept — released, poisoned, or handed to a new object — so its
header is no longer its own to read. Both production callers read `live_slots`
only; a test asserted the removed field.

### Side note: the `array` row, after the inline element read

Same suite, same box: `array` reads **15–16 ms** against the 27 ms recorded in
the table above (a slower box: its `local` row is 51 ms against 43.4). Against
.NET's 4.4 ms the gap is no longer 6.1x. The row was never re-measured after
the inline load landed; this is that measurement.

### Correction (same day, second box): the 3.5% does not replicate

The table above is wrong, and the way it is wrong is the point.

Re-measured on a second 8-vCPU box (a faster one: the suite's `local` row reads
44 ms here against 51 there), with the `alloc` and `string` rows lifted out of
the suite into standalone programs scaled up 5x and 20x so that a 1 ms timer
granularity is not the measurement, and with the two binaries **strictly
alternating** — base, new, base, new — over 13 repetitions:

| workload | base (min) | new (min) | |
|---|---|---|---|
| `alloc`, 15,000,000 objects | 679 ms | 673 | −0.9% |
| `string`, 4,000,000 appends | 501 | 510 | +1.8% |

Both are inside the run-to-run spread (the 13 samples of each span ~12%).
**The change is performance-neutral.** What it buys is a `Record` at half the
size and an object that can state its own size; it does not buy 3.5%.

Three methodology faults produced the number that was published, each of which
would have been caught by one more check:

1. **The suite's own rows are integers in milliseconds**, and the small ones sit
   at 8–20 ms, so one tick is 5–12%. Running the suite with the *same binary
   under two names* produced `array` −8.3% and `string` +11.1%. Any row under
   ~100 ms in that suite is below this harness's resolution; the earlier
   "`string` 32 → 42" scare was the same artefact.
2. **The 3.5% came from the `alloc` row measured inside the suite**, where it
   runs tenth, on a heap that nine other benchmarks have grown — the state
   `docs/analysis/allocation-and-arenas.md` §6 explicitly warns not to compare
   across. Standalone and alternating, the difference disappears.
3. **A second machine was never consulted** before publishing. One box is a
   sample of one.

The rule this adds to the two already in this file: **alternate the binaries
within every repetition, scale the workload until a timer tick is noise, and
reproduce on a second machine before writing a percentage down.**

## Current state of the pair (2026-12-21, after the inline element read)

.NET 10 and Zun measured on the **same** 8-vCPU box in the same session, .NET
best of 3, Zun min of 7. Compare within this table only.

| case | .NET 10 | Zun | reading |
|---|---|---|---|
| `local` | 43.1 ms | 44 | parity |
| `mod_static` | 51.2 | 45 | Zun ahead |
| `class_static` | 51.1 | 45 | Zun ahead |
| `field` | 51.3 | 43 | Zun ahead |
| `two_hops` | 50.3 | 43 | Zun ahead |
| `obj_literal` | 105.2 | 53 | Zun 2x ahead |
| `call` | 43.1 | 44 | parity |
| `fib30` | 6.7 | 8 | parity |
| `virtual` | 4.2 | 12 | artefact: .NET folds the loop; its real dispatch is 12.1 (measured), so parity |
| `string` | 3,272.8 | 18 | artefact: quadratic concatenation in C# |
| **`array`** | **4.3** | **11** | **2.6x — was 6.1x before the inline element read** |
| **`alloc`** | **17.7** | **126** | **7.1x — the gap** |

Ten of twelve are at parity or ahead. Two remain, and they are the two the
earlier table named, but their sizes have changed:

- **`array`, 2.6x.** The element read is 1.19 ns and the loop body is 3.7 ns
  against .NET's 1.4. What is left is not a call or a lookup any more: it is
  that `number[]` is a `Vec<Any>`, so every read is a 16-byte carrier load, a
  tag test and an unbox where .NET loads 8 raw bytes, plus the three guards the
  inline path needs. Closing it means a typed array whose storage is `f64`,
  which is the structural-storage item, not another lowering.
- **`alloc`, 7.1x.** Unchanged by the header slice. The remaining per-object
  work beside the bump is `nursery_records.push`, the `AddrIndex` insert, the
  identity-hash counter and store, and the `Record` push itself. Each is small;
  together they are ~10 ns against .NET's pointer bump and one header store.
  Removing them needs the nursery to be walkable so the lists can be rebuilt at
  collection time rather than written per object — which the self-describing
  header now permits.

## `alloc`: the documented cause is wrong, measured (2026-12-21)

`docs/analysis/allocation-and-arenas.md` §6 says: "What costs is the per-object
bookkeeping itself: every `new` writes an identity hash, builds a `Record`,
pushes it, inserts into `AddrIndex`, pushes to `nursery_records`, and updates
the nursery byte count." The header slice above was the first step of removing
it, and it bought nothing. So the bookkeeping was priced directly.

### Pricing it without breaking the collector

The obvious experiment — delete the writes and measure — is worthless here, and
spectacularly so: a binary with `nursery_records.push`, the `AddrIndex` insert
and the identity hash removed from the bump path runs `alloc_probe.ts` in
**1,532 ms against 663**, 2.3x *slower*. Those structures are what lets the
collector find young objects, so without them the nursery is never recycled and
every allocation goes to fresh memory. The same trap caught an earlier probe of
the free-list check. **An ablation that changes the collector's behaviour prices
nothing.**

What does work is the opposite: do the writes **twice**, the second copy into
shadow structures that nothing reads. The collector sees exactly what it saw
before, and the difference is the marginal cost of one set of writes.

| | min of 13, alternating |
|---|---|
| baseline | 663 ms |
| every bookkeeping write done twice | 712 ms |
| **marginal cost of one set** | **+7.4%** |

### What this means

**7.4% is the ceiling on the entire documented plan**, and the gap is 7.1x.
Removing every per-object side-structure write — the walkable nursery, the
record index in the header, a lazy identity hash, all of it — cannot close it,
and would buy less than 7.4% in practice because the walk has its own cost.

Where the time actually goes, per object (`alloc_probe.ts` against its matched
control `alloc_ctl.ts`, 15,000,000 objects):

| | ns/iteration |
|---|---|
| `alloc_probe` | 45.0 |
| `alloc_ctl` (same loop, no object) | 6.3 |
| **one object** | **38.7** |

.NET allocates the same object in about 4.5 ns (its row is 5.9 ns/iteration
including the loop). Of Zun's 38.7:

- **~3.3 ns** is the bookkeeping (the 7.4% above).
- **~14 ns** is the rest of `Heap::alloc` — the bump, the header store, the
  free-list probe, the counters (`alloc_cost_probe_steady`).
- **~7 ns** is the entry point around it: the thread-local heap lookup, the
  collection-cadence check and the second, non-inlined call
  (`alloc_entry_point_probe` measures 28.7 ns against `Heap::alloc`'s 21.6 on
  the same box, a 33% surcharge).
- **the remainder, ~15 ns**, is the `extern "C"` call barrier in the compiled
  loop and the amortised collection.

No single item dominates. It is four layers of 3–15 ns against .NET's one
inlined pointer bump.

### What to do instead

The same move that took the element read from 8.5 ns to 1.2: **inline the
allocation fast path in compiled code.** CoreCLR does exactly this — load the
allocation pointer, add the size, compare against the limit, store it back,
write the header, and call the helper only when the bump overflows or a
collection is due. That removes the call barrier, the thread-local lookup, the
cadence check and the nested call in one change: the three layers that together
are most of the 38.7 ns, and the ones no amount of side-structure work touches.

The bookkeeping removal then becomes what it is — a further ~7% on top, worth
doing after, not before. `docs/analysis/allocation-and-arenas.md` §6 should be
read with this section beside it.

## `alloc`: the collector's side, one item at a time (2026-12-22)

The section above priced the mutator's bookkeeping at 7.4% and said the plan
built on removing it could not close a 7.1x gap. An adversarial review found
why: the measurement covered only the producer. `zz_sweep_probe` -- which was
already in the repo and should have been the first thing run -- reports
**7.1 ns in the mutator against 14.3 ns inside the collector** per object. The
collector is the larger half, and it was never the target.

Two items done since, both on the collector's side:

**The cadence stopped scanning for what it could count.** `generation_counts`
folded over every record and ran twice per collection, so deciding *when* to
collect was O(live records) per collection. Instrumented, `alloc_probe.ts`
holds 283 live records and collects ~58,000 times: 32.8 million record visits,
2.2 per object allocated. Replaced by two counters with a verifying backstop.
Worth ~1-2 ns per object here and not separable from the noise that day, but
the shape is the point: a program holding 100,000 live objects paid 200,000
record visits per collection for a number two counters already knew.

**The evacuating sweep stopped unindexing one object at a time.** Each dead
object paid an `addr_index.remove` -- a range test and a binary search over
the chunk starts -- for a slot that `reset_nursery` was about to clear in one
`fill` moments later.

| | base | new | |
|---|---|---|---|
| `alloc_probe` (15,000,000 objects, all dead) | 1,055 ms | 1,007 | **−4.5%** |
| `alloc_obj` | 1,045 | 1,015 | **−2.9%** |
| `gcchurn` (most objects survive) | 9,677 | 9,678 | +0.0% |

Min of 15, strictly alternating, one quiet box. Two things make this one
trustworthy where the 3.5% above was not: the distributions barely overlap,
and `gcchurn` is a control the mechanism predicts should not move -- it keeps
a 20,000-node list alive, so few objects reach the dead path. The arithmetic
agrees too: 4.5% of 1,055 ms over 15,000,000 dead objects is 3.1 ns each,
which is what a `locate` plus a dense store costs.

The same commit gives the collector its own scratch for the dead-record list,
retained across collections instead of grown from empty. That is
`docs/analysis/allocation-and-arenas.md` §3 item 2 — **the first of its seven
arena items to be applied.** The other six, including the reserved address
range that would make the address barrier sound off Windows, are untouched.

### Still open on this row

- **Skip the two always-probed side tables** (`dynamic_objects`, `any_fields`)
  for an object that never had an entry, with a header bit set on first
  insert. The 21 kind-specific tables are already skipped for typed instances
  and plain objects; these two are not, because any receiver can carry them.
- **Inlining the bump** remains the largest single item and is still blocked:
  on the current collector it would need records materialised after the fact,
  and on Linux an unmaterialised young child makes `write_barrier_by_record`
  skip a remembered-set insert — silent heap corruption. The sound version is
  "no record for a young object until it survives", which is a collector
  redesign, not a lowering.

## The pair, re-run after the collector work (2026-12-22)

.NET 10 and Zun on the same 8-vCPU box, same session, seven alternating rounds
(.NET then Zun each round), min per row.

| case | .NET 10 | Zun | ratio | |
|---|---|---|---|---|
| `local` | 43.1 ms | 44.0 | 1.02x | parity |
| `call` | 43.2 | 44.0 | 1.02x | parity |
| `two_hops` | 50.1 | 43.0 | 0.86x | Zun ahead |
| `field` | 51.2 | 43.0 | 0.84x | Zun ahead |
| `mod_static` | 51.1 | 45.0 | 0.88x | Zun ahead |
| `class_static` | 51.1 | 45.0 | 0.88x | Zun ahead |
| `obj_literal` | 104.3 | 53.0 | 0.51x | Zun 2x ahead |
| `string` | 3,302.4 | 19.0 | 0.01x | artefact: quadratic concatenation in C# |
| `fib30` | 6.4 | 8.0 | 1.25x | parity, at this harness's resolution |
| `virtual` | 4.1 | 12.0 | 2.93x | artefact: .NET folds the loop; its real dispatch is 12.1, so parity |
| **`array`** | **4.2** | **11.0** | **2.62x** | real |
| **`alloc`** | **17.1** | **116.0** | **6.78x** | real |

**Resolution caveat, and it matters for four of these rows.** Zun's `timed()`
reads `performance.now()`, which is whole milliseconds here, so every row
prints as an integer. At 8–12 ms that is ±8–12%, which covers `virtual`,
`array` and `fib30`. Those three ratios are indicative, not measurements. The
`array` figure is corroborated by a resolution-free one: the element read was
measured directly at 1.19 ns against 8.51 before it was inlined.

### Where the session moved the two real rows

| row | before | now |
|---|---|---|
| `array` | 6.1x | **2.62x** |
| `alloc` | 6.9x | **6.78x** |

`array` is the session's result: a dense-prefix cache in the object, then
`ldelem` lowered inline, 8.51 ns -> 1.19 ns per element read. What remains is
representation -- `number[]` is a `Vec<Any>`, so a read is a 16-byte carrier,
a tag test and an unbox against .NET's 8 raw bytes -- and closing it means
typed `f64` storage, the deepest item in the arena backlog.

`alloc` barely moved, and the honest reading is that three of the four things
tried on it were worth nothing or next to it: the self-describing header was
neutral, the mutator's bookkeeping prices at 7.4%, and inlining the bump is
blocked on barrier soundness. Only the collector-side pair landed (-4.5% on
`alloc_probe`). The gap is ~111 ns per iteration over .NET across 3,000,000
objects, and it is spread across four layers rather than sitting in one.

## Correction (2026-12-22): five claims in this file do not survive reading CoreCLR

A review read both implementations side by side — `dotnet/runtime` at
`src/coreclr`, and ours. Five things written above are wrong, and the first
one invalidates the recommendation this file has been carrying.

**1. "CoreCLR inlines the allocation fast path in compiled code" is false.**
RyuJIT emits a *call* to `CORINFO_HELP_NEWSFAST` (`vm/jitinterface.cpp:5625`),
which is the hand-written leaf `RhpNewFast`
(`runtime/amd64/AllocFast.S:10-64`), and on Linux that helper calls
`__tls_get_addr` itself (`AsmMacros_Unix.inc:250-264`). So .NET reaches ~4.5 ns
**with** a call and a thread-local lookup per object — the two things this file
proposed removing. "Inline the bump as CoreCLR does" was a recommendation
founded on something CoreCLR does not do. It is withdrawn.

**2. The "~14 ns the rest of `Heap::alloc`" line was the collector.**
`alloc_cost_probe_steady` reads 21.6 ns and `zz_sweep_probe` reads
7.1 mutator + 14.3 in-GC = 21.4. They are the same number seen twice. The
four-layer split above should be read as ~7 ns mutator `Heap::alloc`, ~14
collector per dead object, ~7 entry point, ~10 call barrier plus the fixed
collection cost spread over 256 objects.

**3. `zz_sweep_probe` does not run at production cadence.** It collects on
`nursery_collection_due()` — 32 KiB, at least 1,365 objects — while production
collects on the count budget, `GC_INTERVAL = 256`, reset to 256 after every
productive collection (`alloc_policy.rs:20,69`). The 58,000 collections for
15,000,000 objects recorded above is 258 per collection, which confirms it.

**4. "What remains on `array` is representation" is wrong.** Counting the
emitted code, the `Any` carrier is about 5 of ~33 uops per iteration. The
`numberToIndex` round trip is ~8 and the per-iteration guards ~9 — each larger
than the representation. Worse, **the benchmark is not like-for-like**: the C#
uses `int j`, the TypeScript a `number` counter in a `while`, and
`loop_counters.rs` only promotes `for` loops. Typed `f64` storage is therefore
not the first move on this row; it is the last.

**5. ".NET folds the loop" on `virtual` is imprecise.** It folds the *call*.
The loop still runs 3,000,000 `addsd`. The mechanism is exact-type
devirtualisation of a single-def local followed by an always-inline, not
anything about `sealed`: `lvSingleDef` from the IL prescan
(`jit/fgbasic.cpp:2538`), `lvaUpdateClass` on the store
(`jit/importer.cpp:7100`), `impDevirtualizeCall` reading the exact class
(`jit/importercalls.cpp:10097,10249`), then `Sq.area`'s 10 IL bytes under
`ALWAYS_INLINE_SIZE` (`jit/inline.h:1155`). A real CoreCLR vtable call is
three loads and an indirect call (`jit/lower.cpp:7710`) — the same count Zun
emits.

### The structural difference on `alloc`, named properly

**In CoreCLR a young object exists only as its own bytes. In Zun every object
is also a row in three side structures — `records`, `addr_index`,
`nursery_records` — written at birth and retired individually at death.**

Two consequences, and they are the whole gap:

- Zun's young collection costs **O(allocated)**; CoreCLR's costs
  **O(survivors)**. Its ephemeral sweep sorts the mark list and jumps from one
  marked object to the next (`gc/plan_phase.cpp:3222-3236,3350-3363`): a dead
  object is never read or written, and a region with no survivors is freed
  whole (`:3791`).
- Zun collects every 256 objects; CoreCLR every ≥256 KB
  (`gc/init.cpp:1178`), which for this object is tens of thousands.

What CoreCLR does once per allocation context (8 KB) or per collection that
Zun does per object: budget accounting, zeroing bookkeeping, liveness and
generation bookkeeping, and address-to-object indexing — which CoreCLR never
needs at all, because its roots are exact.

## `virtual`: the call is gone, and the row barely moves (2026-12-22)

Zun now does what RyuJIT does to this program. A `callvirt` whose receiver is
a local bound once to a `new` of a named class, never assigned and never
captured, is rewritten to a direct call on that class's override
(`zun_sema::devirtualize`), and the inliner then takes the body. The IL of
`b_virtual`'s loop is now:

```text
ldloc 1; const.f64 2; add.f64
```

No call at all — the same end state RyuJIT reaches, by the same route
(exact-type devirtualisation of a single-def local, then always-inline).

### And it buys 0.33 ns per call

`bench/virt_split.ts` splits the row into three loops of 30,000,000
iterations: the row as written, the same loop calling a free function, and the
loop with the call replaced by the constant. Built twice, with and without
`ZUN_NO_DEVIRT=1`:

| | devirt off | devirt on |
|---|---|---|
| `virtual` | 123 ms | **113** |
| `direct` | 114 | 113 |
| `none` | 113 | 113 |

The optimisation lands exactly on the floor. But the floor is 113 ms, so a
whole virtual call — three loads, an indirect call, a null check and an
exception-pending test — was costing **10 ms over 30,000,000 iterations, or
0.33 ns**. On the suite's row that is 12 ms to 11, which is one tick of a
millisecond timer.

This was predicted before it was built: the loop is latency-bound on the `s`
accumulator, so the dispatch issues in its shadow. The right lesson is the one
that keeps being relearned here — **measure the part, not the row**. The
earlier "~4 ns per virtual call" was 12 ms over 3,000,000 *iterations*, which
is the loop, and was never a measurement of a call.

### So what is the `virtual` row's remaining 11 ms against .NET's 4.1?

The loop. Both sides count with a `double`, both do one add and one compare,
and .NET runs it at 1.37 ns per iteration against our 3.77. Nothing left in
that row is dispatch, inlining or allocation: it is the arithmetic loop
itself, plus the compiled back-edge poll. That is the same thing the `array`
row's analysis points at, and it is now the most valuable thing to measure
next — with the Cranelift `vcode` of the inner loop, not with another ratio.

### Blast radius

The inliner also stopped type-checking a parameter the callee never reads,
which is what lets a devirtualised member inline: the receiver's slot carries
the exact class while the argument carries the local's declared base type, and
they will not match even though the body ignores both. One test changed as a
result, and the change is an improvement:
`a_passed_literal_stays_an_object` passed `{x: 1}` to `function take(v: any)
{ return 1; }`, which now inlines to `1`, so the literal escapes nowhere, is
scalar-replaced, and the loop reaches Tier 1. The output is unchanged. It is
split in two: the new case asserts the better outcome, and the refusal is
still tested with a callee that actually reads its parameter.

## The back-edge poll was costing 3.8x on a tight loop (2026-12-22)

The `virtual` row's remainder was the loop, so the loop got dumped. A new
`ZUN_JIT_ASM=1` prints the machine code Cranelift settled on, and
`bench/loop_floor.ts` is the loop with nothing in it: `while (i < 30000000)
{ s = s + 2; i = i + 1; }`.

Seventeen instructions per iteration, of which the real work is two `vaddsd`,
a `vucomisd` and a branch. The rest:

```text
block3:  movabsq $const; vmovq; movdqu (%rsp)->xmm3 ; vucomisd; branch
block5:  movdqu xmm0->(%rsp) ; load poll flag; movl; testl; branch
block6:  movdqu (%rsp)->xmm3
block8:  vaddsd; movdqu (%rsp)->xmm0 ; vaddsd; movdqu xmm3->(%rsp)
```

**Five 16-byte stack moves per iteration: both locals live on the stack.** The
cause is the poll's cold block, which called `zun_jit_osr_poll`. The managed
convention clobbers all of XMM -- System V has no callee-saved FP registers,
and `CallConv::Tail` inherits its clobber set -- so a live `f64` has nowhere
safe to sit across the branch and is spilled before it and reloaded after, on
*both* paths, because they merge. Marking the block cold does not help: the
spill is required by the merge, not by the branch probability.

Priced with a switch that emits no poll at all (`ZUN_NO_BACKEDGE_POLL=1`):
**113 ms with the call, 29 ms without.** The poll is three instructions and it
was costing 2.8 ns of a 3.77 ns iteration.

### The fix: the slow path is emitted, not called

What the helper did is two atomic operations -- bump a counter, clear the flag
-- so compiled code now does them itself. No call, so nothing is clobbered,
so nothing is spilled:

```text
block3:  movabsq $const; vmovq; vucomisd; branch
block5:  load poll flag; movl; testl; branch
block8:  vaddsd; vaddsd
block7 (cold):  lock addq; xorl; movl; mfence
```

| `bench/loop_floor.ts`, 30,000,000 iterations | ms |
|---|---|
| poll as a call | 113 |
| **poll emitted inline** | **29** |
| no poll at all | 33 |

The inline poll is at the no-poll floor: it now costs nothing measurable.

### What it does to the suite

| row | call | inline | |
|---|---|---|---|
| `virtual` | 11.0 ms | **3.0** | **−72.7%** |
| `compute` | 222 | **81** | **−63.5%** |
| `call` | 44.0 | 35.0 | −20.5% |
| `local` | 44.0 | 36.0 | −18.2% |
| `obj_literal` | 52.0 | 44.0 | −15.4% |
| `mod_static`, `class_static`, `field`, `two_hops` | 43–45 | 43–45 | 0% |
| `array`, `alloc`, `string`, `fib30` | — | — | 0% |

The rows that do not move are the ones whose loop stores to memory every
iteration or is dominated by something else; the rows that move are the tight
ones, where a fixed 2.8 ns per iteration was most of the work. **`virtual` is
now 3.0 ms against .NET's 4.1** — ahead, where it started this session at 12.

### If the poll ever needs to do real work

Frame replacement, tier transfer or a scheduler cannot be emitted inline, and
putting the call back reinstates the whole cost. The shape to use then is
CoreCLR's: a helper with a restricted kill set, which here means
`CallConv::PreserveAll` (Cranelift has it, and its doc comment describes
exactly this use) plus a callee that genuinely preserves the registers — not
a plain `extern "C"` one. That is written down beside the code.

## `array`, read instead of reasoned (2026-12-22)

Same method as the poll: `bench/arr_floor.ts` is the row's inner loop at
30,000,000 element reads, beside three variants that each remove one thing.

| | ms | ns/iteration |
|---|---|---|
| `read` — `while`, `number` counter (the row as written) | 184 | 6.13 |
| `read_int` — `for`, `int` counter | 118 | 3.93 |
| `read_for` — **`for`, `number` counter** | 116 | 3.87 |
| `none` — same loop, no element read | 39 | 1.30 |

Three findings, in order of how much they change the plan.

**1. Two thirds of the row's index cost is the benchmark's own shape.** A
`for` loop with a `number` counter is already promoted to an integer by
`loop_counters`, and `read_for` is as fast as the explicitly-typed
`read_int`. Only a `while`-shaped counter is left out, and that is what the
row uses, because it mirrors the C#. The `numberToIndex` round trip — a
saturating convert, a convert back and an integrality compare — is **2.1 ns**
and it only appears in `while` loops. Real TypeScript does not pay it.

**2. The element read's own slow path costs the hot path 1.7 ns.** The inline
dense read falls back to a call for a sparse or out-of-prefix element, and
that call is in a cold block that merges back — the same defect the poll had.
Priced with `ZUN_NO_ARRAY_SLOWPATH=1`, which answers `undefined` instead of
calling: `read` 182 ms to 130. Unlike the poll's, this slow path genuinely
has to call (it consults the sparse map), so the fix is not to inline it but
to give it CoreCLR's restricted kill set: `CallConv::PreserveAll` and a callee
that truly preserves. On the `for`-shaped loop it is worth much less (117 to
114), because fewer floating-point values are live across it.

**3. What is left of the realistic shape.** `read_for` spends 3.87 ns per
iteration against .NET's whole row at 1.43. Our loop floor is 1.30, so the
loop control is at parity — that is the back-edge poll fix. **The entire
remaining gap is the element read: 2.57 ns against roughly nothing.** .NET
loads eight raw bytes with two predicted compare-branches; we check non-null,
check the header says array, check the index is inside the dense prefix, load
a 16-byte carrier, test its tag and unbox.

So the order for this row is: the guards and the carrier, not the index and
not the storage. `while`-counter promotion is worth doing for its own sake —
`while (i < n)` is ordinary JavaScript — but it is not what stands between
this row and .NET.

## Correction, and the fix it led to: promotion was making indexing slower

The section above says "a `for` loop with a `number` counter is already
promoted to an integer ... real TypeScript does not pay it". **Both halves are
wrong, and the first measurement that said so was invalid.**

**The harness was wrong.** `bench/arr_floor.ts` timed four variants in one
program. Each function is called once and the tiering threshold is 2, so which
loop got compiled, and when, depended on the ones before it: re-run on another
box the order of the rows reversed. Split into one program per variant
(`bench/read.ts`, `read_int.ts`, `read_for.ts`, `none.ts`), the picture is
stable and the opposite of what was published:

| 30,000,000 element reads, own process, min of 7 | before | after |
|---|---|---|
| `read` — `while`, `number` counter | 148 ms | 148 |
| `read_int` — `for`, `int` counter | 114 | 114 |
| **`read_for` — `for`, `number` counter** | **181** | **114** |
| `none` — no element read | 46 | 46 |

**The promoted loop was the slowest of the three.** Reading its IL says why:

```text
ldloc 3; conv 9; call.builtin 784 (numberToIndex); ldelem
```

The checker wraps `a[i]` in `numberToIndex` while `i` is still `f64`. Promotion
then retypes `i` to an integer and wraps every read in a `Convert` back to
`f64` — so the index went integer → `f64` → saturating convert → convert back
→ integrality compare → integer. Promotion was *adding* a round trip to the
very loops it was meant to speed up, and the unpromoted `while` version was
faster than the promoted `for` version by 22%.

**The fix** is six lines in `loop_counters::wrap_expr`: a read that is the sole
argument of `numberToIndex` is replaced by the integer itself, and the call
goes with it. The IL becomes `ldloc 3; ldelem`, and `read_for` lands exactly on
the `int`-counter number.

Guarded by `start >= 0 && step > 0`, proved by the promotion that already ran.
A counter that can go negative keeps the call, because `a[-1]` is a named
property lookup and `numberToIndex` is what says so — tested both ways.

### What this leaves on the row

`read_for` is 114 ms for 30,000,000 reads, 3.80 ns per iteration, against a
1.53 ns floor with no element read. So the element read is 2.27 ns, and .NET's
whole row is 1.43. Still the three guards, the 16-byte carrier and the unbox —
and two cold-block calls that merge back into the hot path (the array
fallback, and `zun_jit_any_to_number` behind the `unbox.any`), each of which
costs the hot path its live floating-point registers, as the back-edge poll
did. Those calls cannot be inlined; the route is Cranelift's
`CallConv::PreserveAll` with a stub the JIT itself compiles.

One tool note: `ZUN_JIT_ASM` dumped only whole-method compiles, and a function
called once runs its loop from an OSR entry, whose code is not the whole
method's. It now dumps those too.

## `a.length` is a load, not a host call (2026-12-22)

`for (j = 0; j < a.length; j++)` is the commonest loop in JavaScript, and no
benchmark covered it. The bound was a call to `zun_jit_array_length`, which
did a thread-local heap lookup and a hash probe of `Heap::arrays` — per
evaluation, so once per iteration.

An array already cached its dense-prefix length and base pointer in two
payload slots. The length it *reports* is a third thing: a sparse array's
`length` is larger than its prefix, and an `arguments` object's is a fixed own
property independent of both. So there is now a third slot, written by
`sync_array_cache` from `ArrayStorage::reported_len` — one definition that
Tier 0's `ArrayLength`, the thunk and compiled code all read.

**The lowering is total: no cold block, no call on any path.** The helper
answers `-1` for anything that is not an array, including a null receiver, and
so does the inline form — two guards (non-null, header says array) and one
load. That matters beyond its own cost, because a call *anywhere* in a loop
nest spills every live floating-point value.

| 30,000,000 element reads, own process, min of 7 | call | inline | |
|---|---|---|---|
| `len_bound` — `a.length` as the loop bound | 305 ms | **192** | **−37.0%** |
| `len_hoist` — `a.length` read once, before the loop | 204 | **158** | **−22.5%** |
| `read_for` — constant bound, for reference | — | 113 | — |

`len_hoist` improving by a fifth is the spill mechanism, not the lookup: the
call ran 30,000 times there against 30,000,000, and removing it still paid,
because its presence was what kept `s` on the stack.

What remains between `len_hoist` and `read_for` is that Cranelift will not
hoist the length load out of the loop (the word is mutable, and only
`readonly + notrap + can_move` loads may move), and we have no IL-level
hoisting. .NET gets that for free: its array length is immutable, so RyuJIT
value-numbers it on the array reference alone and CSEs it.

### A tier divergence closed on the way

`zun_jit_array_length` answered `Heap::array_len`, the backing array's live
length, while Tier 0 answered an `arguments` object's fixed own property. So
`arguments[5] = x` made the two tiers disagree about `arguments.length`. Both
now go through `reported_len`. `verify_array_caches` checks the third word
against the storage and that the dense prefix never exceeds the live length;
`arrays_without_storage` is the new backstop for the other invariant the
inline paths rest on — "labelled `Array`" implying "has storage".

## `alloc`: an evacuating collection stops visiting its dead (2026-12-22)

The structural finding was that Zun's young collection costs O(allocated)
where CoreCLR's costs O(survivors), because young records are *retired one at
a time*. An adversarial review then separated two things the plan had
conflated: "dead young objects cost nothing" is the ~14 ns inside the
collector, and "no side write at birth" is the ≤3.3 ns already priced at 7.4%.
**The first does not require the second.**

So an evacuating collection now does nothing per dead young object. It does
not have to: the collection hands the whole nursery back, so

- the index slot is cleared in bulk by `reset_nursery`,
- the storage is released by address rather than bucketed by size,
- the header is zeroed with the chunk,
- and the side-table rows — for the few objects that own any — come off a
  list those objects put themselves on at allocation.

What is left per dead object is the record's three bits. Gone is a header
read, a binary search over the chunk ranges, and up to 23 hash-table emptiness
tests, for an object nothing will look at again.

`zz_sweep_probe`, with the fast path off and on:

| per object | sweep_dead each | fast path |
|---|---|---|
| total | 44.07 ns | **29.28** |
| mutator | 16.71 | 16.51 |
| **in GC** | **27.36** | **12.76** |

End to end, min of 11, strictly alternating:

| | slow | fast | |
|---|---|---|---|
| `alloc_probe` (15,000,000 objects, all dead) | 1,077 ms | **823** | **−23.6%** |
| `alloc_obj` | 1,083 | **843** | **−22.2%** |
| `gcchurn` (most objects survive) | 9,227 | 9,279 | +0.6% |
| `alloc_ctl` (no allocation) | 82 | 83 | +1.2% |

Both controls are flat and both are flat for the reason the mechanism
predicts: `gcchurn` keeps a 20,000-node list alive, so almost nothing reaches
the dead path, and `alloc_ctl` allocates nothing at all.

### What the tests had to be rewritten twice for

The first version of both tests passed with the new code **sabotaged**, which
is the only reason they got fixed:

1. They drove `collect_and_compact`, a whole-heap compaction that sweeps every
   record the long way. The path they were meant to test is
   `collect_young_evacuating`, the one production actually runs.
2. The end-to-end test then allocated an anchor of a different size in front
   of the doomed objects, so the two runs of allocations interleaved and no
   address was ever reused. It now asserts that one was.
3. And it used arrays, where `alloc_array` inserts its own `arrays` row and
   overwrites a leaked one — so the bug would have been invisible. An `any`
   field is the real shape: a fresh typed instance writes no `any_fields` row,
   so it would read the dead object's.

Both now fail when the bulk side-table pass is removed.

## The nursery reserves an address range on POSIX too (2026-12-22)

`Arena::reserve` returned `None` off Windows, so every Linux run took the
boxed-chunk layout and, with it, the record-based write barrier:
`address_barrier_sound()` was never true there. That is backwards from where
the work happens — **every measurement in this file was taken on Linux, on the
slow barrier, while the Windows development box exercised only the fast one.**
Neither covered what the other ran.

`reserve`/`commit`/`decommit` now have a 64-bit POSIX half:
`mmap(PROT_NONE, MAP_NORESERVE)` to reserve, `mprotect` to commit, and a
`MAP_FIXED` re-map to decommit. The re-map rather than `madvise(MADV_DONTNEED)`
because the bump path writes only the header and needs the next commit to see
zero pages; `MAP_FIXED` guarantees that on Linux and Apple alike, and
`MADV_DONTNEED` does not on Apple.

The barrier's own cost, 300,000,000 reference stores, min of 5:

| | record path | address path |
|---|---|---|
| `barrier_ref` | 5,772 ms | **1,656** |
| `barrier_num` (no reference stores) | 515 | 516 |

Subtracting the control: **17.5 ns per reference store against 3.8 ns**, a
3.5x difference that Linux was paying on every one.

### And it moves almost nothing

| | record | address | |
|---|---|---|---|
| `gcchurn` | 9,641 ms | 9,521 | −1.2% |
| `escape_gc_stress` | 112 | 110 | −1.8% |
| `alloc_probe` | 686 | 688 | +0.3% |

No benchmark stores references densely enough for 13.7 ns each to show.
`gcchurn` builds a 20,000-node linked list per round and still only moves by a
point. So this is worth having for what it fixes — the measurement platform
now runs the barrier the product ships — and not for a number.

`the_nursery_is_one_contiguous_range_when_the_platform_reserves_one` asserted
the reservation only on Windows; it now asserts it on both supported backends,
which is what would have caught this.

## The collection cadence, swept instead of guessed (2026-12-22)

A productive collection reset the allocation budget to 256, so in a workload
whose objects all die that was the cadence, permanently. The number predates
a dead young object being free to collect, and nothing had re-examined it.
`ZUN_GC_INTERVAL` now overrides it, which is how it was chosen.

Min of 5 per cell, each program in its own process:

| | 256 | 512 | 1024 | 2048 | 4096 | 16384 | 65536 |
|---|---|---|---|---|---|---|---|
| `alloc_probe` | 811 ms | 696 | **632** | 613 | 611 | 611 | 615 |
| `alloc_obj` | 838 | 714 | **648** | 647 | 635 | 651 | 639 |
| `methods` | 216 | 181 | **161** | 162 | 165 | — | — |
| `dynprops` | 2,556 | 2,551 | **2,606** | 2,943 | 2,755 | — | — |
| `gcchurn` | 9,706 | — | — | — | 9,551 | — | — |
| `errors` | 592 | — | — | — | 562 | — | — |

**1024 is the default now.** It takes the allocation rows down 20–25% and
leaves `dynprops` where it was; past it the only row still moving is
`dynprops`, and it moves the wrong way (+15% at 2048).

**The heap does not grow.** Peak RSS on `alloc_probe` is 43,680 KB at 256,
43,520 at 1024's neighbourhood and 43,796 at 65536 — flat across a 256x
change in the count trigger, because the nursery's *byte* budget is what
actually binds once the count stops firing first. That flatness is also why
the rows plateau.

Taken with the fast dead path above, the `alloc_probe` figure is 1,077 ms
before either change and 632 after: **−41%**.

## The five stages, end to end (2026-12-22)

Same binary pair, same box, min of 7, before and after the whole run of work
in this session (`19ba9843` against `e504fc4d`):

| case | before | after | |
|---|---|---|---|
| **`alloc`** | 182.0 ms | **116.0** | **−36.3%** |
| `virtual` | 6.0 | 5.0 | −16.7% (one tick) |
| `array` | 22.0 | 23.0 | +4.5% (one tick) |
| `string` | 29.0 | 30.0 | +3.4% (one tick) |
| `local`, `mod_static`, `class_static`, `field`, `two_hops`, `obj_literal`, `call`, `fib30` | — | — | 0.0% |

Everything but `alloc` is inside this harness's one-millisecond granularity.
`array` not moving is expected: the index peel applies to `for` loops and the
row uses a `while`. 324 fixtures byte-identical between the two binaries.

### Against .NET on that box

| case | .NET 10 | Zun | ratio |
|---|---|---|---|
| `local` | 82.5 ms | 45.0 | 0.55x |
| `call` | 82.6 | 45.0 | 0.54x |
| `mod_static` / `class_static` | 87.4 / 87.2 | 51.0 / 51.0 | 0.58x |
| `field` / `two_hops` | 87.9 / 88.2 | 54.0 / 55.0 | 0.61x |
| `obj_literal` | 206.1 | 52.0 | **0.25x** |
| `virtual` | 5.7 | 5.0 | **0.88x** |
| `string` | 7,760.3 | 64.0 | 0.01x (C# artefact) |
| `fib30` | 7.5 | 11.0 | 1.47x |
| **`array`** | **6.2** | **22.0** | **3.55x** |
| **`alloc`** | **30.4** | **116.0** | **3.85x** |

This box is about 1.9x slower than the ones in the tables above (.NET's `local`
reads 82.5 against 43.1), and it penalises throughput-bound code more than
latency-bound code, so the ratios here are harsher than earlier tables for
reasons that have nothing to do with the code. **Compare within this table
only.** What survives the box change is the direction: `alloc` was 6.78x and
the same measurement now puts it at 3.85x.

Ten of twelve rows are at parity or ahead. The two that are not are the two
that have always been, and both now have a measured cause rather than a
guess:

- **`array`, 3.55x.** The element read is 2.27 ns against roughly nothing:
  three guards, a 16-byte `Any` carrier, an unbox, and two cold-block calls
  that merge back into the hot path and so cost it its floating-point
  registers. The route for those is `CallConv::PreserveAll` with a stub
  Cranelift compiles itself — no hand-written assembly, verified to work on
  all three backends.
- **`alloc`, 3.85x.** What is left is the entry point (~7 ns), the compiled
  call barrier (~10 ns) and the fixed per-collection cost. The record-less
  nursery — the design this session's work was originally aimed at — has a
  measured ceiling of 7.4% and is no longer the next thing to do.
