//! The string table under the interpreter: a loop that interns millions of
//! short-lived strings keeps a bounded table, and what the program still holds
//! survives every sweep.

use super::*;

/// What a run left in the string table.
#[derive(Debug)]
struct TableAfterRun {
    result: Value,
    slots: usize,
    live: usize,
    sweeps: u64,
}

/// Run `main` on a heap this test owns, with sweeps taken at every safepoint
/// opportunity the byte trigger allows, and report the table afterwards.
fn run_and_measure(source: &str, stress: bool) -> TableAfterRun {
    let module = zun_compiler::compile(source).expect("compile the workload");
    let entry = module.entry_point.expect("entry point").rid();
    let mut heap = zun_gc::Heap::new();
    heap.set_stress_strings(stress);
    let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
    let mut output = CaptureOutput::default();
    let result = run_method_on_current_heap_bare(&module, None, entry, Vec::new(), &mut output)
        .expect("run the workload");
    let (slots, live, sweeps) = zun_gc::with_current_heap(|heap| {
        (
            heap.string_table_len(),
            heap.string_live_count(),
            heap.string_sweep_count(),
        )
    });
    TableAfterRun {
        result,
        slots,
        live,
        sweeps,
    }
}

fn iterations() -> u32 {
    if cfg!(debug_assertions) {
        200_000
    } else {
        2_000_000
    }
}

/// Every iteration boxes a fresh string into an `any`, which interns an entry
/// the program never looks at again.
fn churn_source(count: u32) -> String {
    format!(
        "function main(): number {{ \
            let kept: any = \"survivor\"; \
            let total: number = 0; \
            let i: number = 0; \
            while (i < {count}) {{ \
                let temporary: any = \"temporary string number \" + i; \
                total = total + 1; \
                i = i + 1; \
            }} \
            if (kept === \"survivor\") {{ return total; }} \
            return 0 - 1; \
        }}"
    )
}

#[test]
fn a_loop_of_short_lived_strings_keeps_the_table_bounded() {
    if !zun_gc::Heap::string_sweep_supported() {
        return;
    }
    let count = iterations();
    let run = run_and_measure(&churn_source(count), false);
    eprintln!("interpreter churn of {count} strings: {run:?}");
    assert!(
        matches!(run.result, Value::Float(total, _) if total == f64::from(count)),
        "{:?}",
        run.result
    );
    assert!(run.sweeps > 0, "no sweep ran in {count} iterations: {run:?}");
    // The byte trigger (4 MiB of ~60 byte entries) bounds the table far below
    // the number of strings interned; without a sweep it would hold `count`.
    assert!(
        run.slots < (count as usize) / 4,
        "the string table grew to {} slots for {count} strings",
        run.slots
    );
    assert!(run.live < 200_000, "{run:?}");
}

#[test]
fn a_sweep_at_every_safepoint_keeps_what_the_program_holds() {
    if !zun_gc::Heap::string_sweep_supported() {
        return;
    }
    let run = run_and_measure(&churn_source(3000), true);
    assert!(
        matches!(run.result, Value::Float(total, _) if total == 3000.0),
        "{:?}",
        run.result
    );
    assert!(run.sweeps > 100, "{run:?}");
    // Only what the frame still holds plus the pinned zero slot is left.
    assert!(run.live < 64, "{run:?}");
}
