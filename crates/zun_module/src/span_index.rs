//! A lazily built lookup index over [`Module::sequence_points`].
//!
//! `source_span_at` used to scan the whole table per call. That table is not
//! small: a module for `console.log(1)` carries 21225 sequence points, because
//! the prelude is compiled into every program. Every `new Error` renders a stack
//! trace (`builtin/error.zun` declares `stackFrames = captureStackTrace()`), and
//! each frame of that trace is one such scan, which measured at 30.9 us per
//! `new Error` against 0.21 us for throwing an already-built one.
//!
//! The index maps a method rid to the positions of its own points, so a lookup
//! is a hash probe plus a binary search in that one method's points.

use crate::{SequencePoint, DEFAULTED_PARAMS_PC};
use std::collections::HashMap;

/// Positions in `sequence_points`, grouped by method rid.
/// `Module` is `Clone`, and a clone keeps `sequence_points` verbatim, so an
/// index cloned with it stays valid for the clone.
#[derive(Debug, Clone)]
pub(crate) struct SpanIndex {
    /// How many points the table held when this was built. `sequence_points` is
    /// a public field, so a caller can push to it after a lookup has already
    /// built the index; comparing lengths costs one integer compare per lookup
    /// and turns a silently stale answer into a fall back to the full scan.
    points_len: usize,
    /// For each method rid, positions into `sequence_points`, sorted by
    /// `(pc, position)`.
    by_method: HashMap<u32, Vec<u32>>,
}

impl SpanIndex {
    pub(crate) fn build(points: &[SequencePoint]) -> Self {
        let mut by_method: HashMap<u32, Vec<u32>> = HashMap::new();
        for (position, point) in points.iter().enumerate() {
            // Whole-function spans (`WHOLE_SPAN_PC`) and the defaulted-parameter
            // count share the top of the pc range and are never an answer here,
            // so they are dropped at build time and the search never sees them.
            if point.pc >= DEFAULTED_PARAMS_PC {
                continue;
            }
            by_method.entry(point.method_rid).or_default().push(position as u32);
        }
        for positions in by_method.values_mut() {
            // Lowering emits a method's points in pc order today, but nothing in
            // the format promises it, so sort rather than assume. Ties on `pc`
            // keep table order, which is what makes the tie answer below match
            // `Iterator::max_by_key`.
            positions.sort_unstable_by_key(|&position| {
                (points[position as usize].pc, position)
            });
            positions.shrink_to_fit();
        }
        Self { points_len: points.len(), by_method }
    }

    /// The same point the old full-table `max_by_key` scan returned, or `None`
    /// when the index cannot answer because the table has since grown.
    pub(crate) fn point_at<'a>(
        &self,
        points: &'a [SequencePoint],
        method_rid: u32,
        pc: u32,
    ) -> Option<Option<&'a SequencePoint>> {
        if points.len() != self.points_len {
            return None;
        }
        let positions = match self.by_method.get(&method_rid) {
            Some(positions) => positions,
            // A method with no points of its own: the scan found nothing either.
            None => return Some(None),
        };
        // `max_by_key` returns the *last* element holding the maximum key, so on
        // a tie at the greatest `pc` the answer is the latest in table order —
        // which, with the `(pc, position)` sort above, is the element just before
        // the partition point.
        let upper = positions.partition_point(|&position| points[position as usize].pc <= pc);
        Some(upper
            .checked_sub(1)
            .map(|last| &points[positions[last] as usize]))
    }
}

#[cfg(test)]
mod tests {
    use crate::{Module, SequencePoint, DEFAULTED_PARAMS_PC, WHOLE_SPAN_PC};

    fn module_with(points: &[(u32, u32, u32, u32)]) -> Module {
        let mut module = Module::new();
        module.sequence_points = points
            .iter()
            .map(|&(method_rid, pc, source_start, source_end)| SequencePoint {
                method_rid,
                pc,
                source_start,
                source_end,
            })
            .collect();
        module
    }

    #[test]
    fn a_tie_on_the_greatest_pc_answers_with_the_last_point_in_table_order() {
        // `max_by_key` returns the last maximum, so the (70, 80) point wins.
        // Returning the first tied point would answer (50, 60) here.
        let module = module_with(&[(1, 4, 50, 60), (1, 4, 70, 80)]);
        assert_eq!(module.source_span_at(1, 4), Some((70, 80)));
        assert_eq!(module.source_span_at(1, 9), Some((70, 80)));
    }

    #[test]
    fn a_tie_is_broken_by_table_order_and_not_by_pc_order() {
        // The tied pair is not last in the table, and a later point with a
        // smaller pc must not disturb it.
        let module = module_with(&[(1, 0, 1, 2), (1, 7, 30, 31), (1, 7, 40, 41), (1, 3, 9, 9)]);
        assert_eq!(module.source_span_at(1, 7), Some((40, 41)));
        assert_eq!(module.source_span_at(1, 3), Some((9, 9)));
    }

    #[test]
    fn a_method_with_no_points_has_no_span() {
        let module = module_with(&[(1, 0, 1, 2)]);
        assert_eq!(module.source_span_at(2, 0), None);
        assert_eq!(module.source_span_at(0, 9999), None);
        assert_eq!(Module::new().source_span_at(1, 0), None);
    }

    #[test]
    fn a_pc_before_the_first_point_has_no_span() {
        let module = module_with(&[(1, 10, 1, 2), (1, 20, 3, 4)]);
        assert_eq!(module.source_span_at(1, 9), None);
        assert_eq!(module.source_span_at(1, 10), Some((1, 2)));
    }

    #[test]
    fn a_pc_past_the_last_point_keeps_the_last_span() {
        let module = module_with(&[(1, 10, 1, 2), (1, 20, 3, 4)]);
        assert_eq!(module.source_span_at(1, 20), Some((3, 4)));
        assert_eq!(module.source_span_at(1, u32::MAX), Some((3, 4)));
    }

    #[test]
    fn the_high_pc_markers_are_never_an_answer() {
        let module = module_with(&[
            (1, 5, 1, 2),
            (1, DEFAULTED_PARAMS_PC, 2, 0),
            (1, WHOLE_SPAN_PC, 0, 400),
        ]);
        assert_eq!(module.source_span_at(1, u32::MAX), Some((1, 2)));
        assert_eq!(module.source_span_at(1, DEFAULTED_PARAMS_PC), Some((1, 2)));
        // A method whose only points are markers has no span at all.
        let markers = module_with(&[(2, DEFAULTED_PARAMS_PC, 1, 0), (2, WHOLE_SPAN_PC, 0, 9)]);
        assert_eq!(markers.source_span_at(2, u32::MAX), None);
    }

    #[test]
    fn interleaved_methods_do_not_see_each_others_points() {
        let module = module_with(&[
            (1, 0, 10, 11),
            (2, 0, 20, 21),
            (1, 8, 12, 13),
            (2, 4, 22, 23),
            (1, 16, 14, 15),
        ]);
        assert_eq!(module.source_span_at(1, 8), Some((12, 13)));
        assert_eq!(module.source_span_at(1, 15), Some((12, 13)));
        assert_eq!(module.source_span_at(1, 16), Some((14, 15)));
        assert_eq!(module.source_span_at(2, 3), Some((20, 21)));
        assert_eq!(module.source_span_at(2, 400), Some((22, 23)));
    }

    #[test]
    fn the_index_matches_the_full_scan_on_every_input_of_a_mixed_table() {
        let rows: &[(u32, u32, u32, u32)] = &[
            (1, 0, 1, 2),
            (2, 3, 3, 4),
            (1, 3, 5, 6),
            (1, 3, 7, 8),
            (3, 0, 9, 10),
            (2, 1, 11, 12),
            (1, 9, 13, 14),
            (2, 3, 15, 16),
            (1, DEFAULTED_PARAMS_PC, 2, 0),
            (3, WHOLE_SPAN_PC, 0, 99),
        ];
        let module = module_with(rows);
        for method_rid in 0..5u32 {
            for pc in 0..12u32 {
                let expected = module
                    .scan_source_point(method_rid, pc)
                    .map(|point| (point.source_start, point.source_end));
                assert_eq!(
                    module.source_span_at(method_rid, pc),
                    expected,
                    "method {method_rid} pc {pc}"
                );
            }
        }
    }

    #[test]
    fn a_table_that_grows_after_a_lookup_still_answers_from_the_table() {
        let mut module = module_with(&[(1, 0, 1, 2)]);
        assert_eq!(module.source_span_at(1, 4), Some((1, 2)));
        module.sequence_points.push(SequencePoint {
            method_rid: 1,
            pc: 4,
            source_start: 30,
            source_end: 31,
        });
        assert_eq!(module.source_span_at(1, 4), Some((30, 31)));
    }
}
