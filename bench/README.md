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
