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

`ZUN_JIT_TRACE=1` prints nothing for `compute.ts`, which is the confirmation
rather than a puzzle: the trace reports declines, and there is no decline.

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
`eval` (the soundness analysis is whole-program, not local).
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
