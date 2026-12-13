//! Reproducible scale and correctness baseline for the sequence-point index.
//!
//! `Module::source_span_at` used to scan the whole sequence-point table per
//! call. This test prints how large that table actually is for a one-line
//! program (the prelude is compiled into every program, so it is the whole of
//! it) and checks the index against the scan it replaced over that real table
//! rather than over a hand-built one.

use std::collections::BTreeSet;
use zun_module::{Module, SequencePoint, DEFAULTED_PARAMS_PC};

fn one_line_module() -> Module {
    zun_compiler::compile("console.log(1);\n").expect("a one-line program compiles")
}

/// `source_span_at` exactly as it read before the index, as the test oracle.
fn scan(points: &[SequencePoint], method_rid: u32, pc: u32) -> Option<(u32, u32)> {
    points
        .iter()
        .filter(|point| point.method_rid == method_rid && point.pc <= pc)
        .filter(|point| point.pc < DEFAULTED_PARAMS_PC)
        .max_by_key(|point| point.pc)
        .map(|point| (point.source_start, point.source_end))
}

#[test]
fn sequence_point_table_scale_is_recorded() {
    let module = one_line_module();
    let count = module.sequence_points.len();
    let methods: BTreeSet<u32> = module.sequence_points.iter().map(|p| p.method_rid).collect();
    eprintln!(
        "SEQUENCE-POINT SCALE: points={count} methods={} debug_section_bytes={} \
         module_bytes={}",
        methods.len(),
        count * 16,
        module.write().len(),
    );

    // Measured at 21225 points / 339600 debug bytes for `console.log(1)` (66% of
    // the 511942-byte module). A loose floor, not the exact figure: the prelude
    // grows, and pinning 21225 would make an unrelated std edit fail here. What
    // must stay true is that the table is big enough for a full scan per frame
    // to be the wrong implementation.
    assert!(
        count >= 10_000,
        "expected the prelude to contribute a large sequence-point table, got {count}"
    );
}

#[test]
fn the_index_answers_exactly_as_the_full_scan_over_the_real_prelude_table() {
    let module = one_line_module();
    let points = &module.sequence_points;

    let methods: BTreeSet<u32> = points.iter().map(|point| point.method_rid).collect();

    let mut checked = 0usize;
    for &method_rid in &methods {
        // The method's own pcs, plus a handful of neighbours and the extremes,
        // against the whole-table scan. Probing every method against every pc
        // would be 21225^2 scans and take hours.
        let own: BTreeSet<u32> = points
            .iter()
            .filter(|point| point.method_rid == method_rid && point.pc < DEFAULTED_PARAMS_PC)
            .flat_map(|point| [point.pc, point.pc.saturating_sub(1), point.pc + 1])
            .chain([0, u32::MAX, DEFAULTED_PARAMS_PC])
            .collect();
        for pc in own {
            assert_eq!(
                module.source_span_at(method_rid, pc),
                scan(points, method_rid, pc),
                "method {method_rid} pc {pc}"
            );
            checked += 1;
        }
    }
    // A method rid with no points at all must answer `None` both ways.
    let absent = methods.iter().copied().max().unwrap_or(0) + 1;
    for pc in [0u32, 1, u32::MAX] {
        assert_eq!(module.source_span_at(absent, pc), scan(points, absent, pc));
        assert_eq!(module.source_span_at(absent, pc), None);
    }
    assert!(checked > 10_000, "expected a broad probe, made only {checked}");
    eprintln!("INDEX-vs-SCAN: {checked} probes agreed, over {} points", points.len());
}
