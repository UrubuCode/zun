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

## Headline finding (2026-11-10), superseded -- see the 2026-12-01 numbers below

The finding below was true when written and is **no longer true**. It is kept
because its reasoning still holds and only its magnitude collapsed: the
top-level loop is still interpreted, but being interpreted no longer costs 297x.

> The JIT compiles **functions/methods**, not the module top-level entry, and
> eligibility is per-method all-or-nothing. The module body almost always
> contains a dynamic op (`console.log`, a module `let` binding mirrored to the
> realm store, etc.), so the **entire top-level -- including any hot loop in it
> -- runs in the Tier-0 interpreter.**
>
> Measured: `compute.ts` (top level) **~39,300 ms** against `compute_fn.ts` (in
> a function) **~132 ms**, i.e. **~297x faster** once it is inside a function.

The real fix (JIT the module entry / OSR hot loops out of any frame, as .NET
does for `Main`) is a large deferred foundation, not a front-end heuristic -- a
heuristic that drops the realm-store mirror for "unread" top-level bindings was
prototyped and reverted because it silently breaks self-reassigning top-level
functions, nested function expressions, exports and `eval` (the soundness
analysis is whole-program, not local).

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

**The top-level penalty is ~2.4x, not ~297x.** The guidance "put hot work in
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
