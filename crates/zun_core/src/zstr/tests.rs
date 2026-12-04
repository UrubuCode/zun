use super::*;
use std::collections::hash_map::DefaultHasher;

/// Deterministic xorshift sequence; the tests must not depend on a crate.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

fn hash_of(text: &ZStr) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn units_of(text: &str) -> Vec<u16> {
    wtf16::encode(text).collect()
}

/// A random piece of UTF-16 units: ASCII, multi-byte, astral pairs, and lone
/// surrogates of both kinds (so boundaries of every shape occur).
fn random_units(rng: &mut Rng, max_len: u64) -> Vec<u16> {
    let len = rng.below(max_len + 1);
    let mut units = Vec::new();
    for _ in 0..len {
        match rng.below(8) {
            0 => units.push(0xD83D),
            1 => units.push(0xDE00),
            2 => units.extend([0xD83D, 0xDE00]),
            3 => units.push(0x00E9),
            4 => units.push(0x20AC),
            _ => units.push(0x61 + rng.below(26) as u16),
        }
    }
    units
}

/// A string value built out of `units`, as one lone-surrogate-aware flat string.
fn flat_of(units: &[u16]) -> ZStr {
    ZStr::from(wtf16::from_units(units))
}

/// JavaScript concatenation of two unit sequences, then back to storage form.
fn reference(units: &[u16]) -> String {
    wtf16::from_units(units)
}

fn assert_agrees(value: &ZStr, units: &[u16]) {
    let expected = reference(units);
    assert_eq!(value.len(), expected.len(), "byte length");
    assert_eq!(value.len16(), units.len(), "UTF-16 length");
    let flat = ZStr::from(expected.as_str());
    assert_eq!(*value, flat);
    assert_eq!(flat, *value);
    assert_eq!(hash_of(value), hash_of(&flat));
    assert_eq!(value.cmp(&flat), Ordering::Equal);
    assert_eq!(value.as_str(), expected);
    assert_eq!(units_of(value.as_str()), units);
}

#[test]
fn zstr_stays_two_words() {
    assert_eq!(std::mem::size_of::<ZStr>(), 16);
}

#[test]
fn random_concat_trees_agree_with_flat_text() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut nodes = 0;
    for round in 0..400 {
        let mut pool: Vec<(ZStr, Vec<u16>)> = Vec::new();
        for _ in 0..6 {
            let units = random_units(&mut rng, 500);
            pool.push((flat_of(&units), units));
        }
        for _ in 0..40 {
            let a = rng.below(pool.len() as u64) as usize;
            let b = rng.below(pool.len() as u64) as usize;
            let (left, left_units) = &pool[a];
            let (right, right_units) = &pool[b];
            let mut units = left_units.clone();
            units.extend_from_slice(right_units);
            let joined = left.concat(right);
            // Lengths are answered before anything is flattened.
            assert_eq!(joined.len16(), units.len(), "round {round}");
            assert_eq!(joined.len(), reference(&units).len(), "round {round}");
            if round % 2 == 0 {
                assert_agrees(&joined, &units);
            }
            pool.push((joined, units));
        }
        // Whatever was not checked on the way is checked at the end, after all
        // the sharing between the trees has happened.
        for (value, units) in &pool {
            if matches!(value.repr, Repr::Node(_)) {
                nodes += 1;
            }
            assert_agrees(value, units);
        }
    }
    assert!(nodes > 1000, "the trees must really contain rope nodes ({nodes})");
}

#[test]
fn long_pieces_do_become_nodes_and_short_ones_do_not() {
    let a = ZStr::from("a".repeat(ROPE_MIN_BYTES));
    let b = ZStr::from("b");
    assert!(matches!(a.concat(&b).repr, Repr::Node(_)));
    let small = ZStr::from("a").concat(&ZStr::from("b"));
    assert!(matches!(small.repr, Repr::Flat(_)));
    assert_eq!(small, "ab");
}

#[test]
fn empty_operands_return_the_other_side() {
    let big = ZStr::from("a".repeat(ROPE_MIN_BYTES * 2));
    let empty = ZStr::from("");
    assert!(matches!(big.concat(&empty).repr, Repr::Flat(_)));
    assert!(matches!(empty.concat(&big).repr, Repr::Flat(_)));
    assert_eq!(empty.concat(&empty).len(), 0);
}

/// Every shape of the boundary: high+low merges, high+high, low+low, low+high,
/// high+ordinary, ordinary+low, with the surrogates at the edge of flat strings
/// and of nodes, nested at either end.
#[test]
fn surrogate_merge_at_every_boundary_shape() {
    let pad = "p".repeat(ROPE_MIN_BYTES);
    let pad_units = units_of(&pad);
    let ends = [
        ("high", 0xD83Du16),
        ("low", 0xDE00),
        ("ordinary", 0x62),
    ];
    for (left_name, left_unit) in ends {
        for (right_name, right_unit) in ends {
            for left_node in [false, true] {
                for right_node in [false, true] {
                    // Left: `pad` then the edge unit, optionally as a node whose
                    // edge sits in its right child; right: the edge unit then `pad`.
                    let mut left_units = pad_units.clone();
                    left_units.push(left_unit);
                    let mut right_units = vec![right_unit];
                    right_units.extend(&pad_units);
                    let left = if left_node {
                        flat_of(&pad_units).concat(&flat_of(&[left_unit]))
                    } else {
                        flat_of(&left_units)
                    };
                    let right = if right_node {
                        flat_of(&[right_unit]).concat(&flat_of(&pad_units))
                    } else {
                        flat_of(&right_units)
                    };
                    if left_node {
                        assert!(matches!(left.repr, Repr::Node(_)));
                    }
                    let mut units = left_units.clone();
                    units.extend(&right_units);
                    let joined = left.concat(&right);
                    let label = format!("{left_name}+{right_name} nodes={left_node}/{right_node}");
                    assert_eq!(joined.len16(), units.len(), "{label}");
                    assert_eq!(joined.as_str(), reference(&units), "{label}");
                    let merged = left_name == "high" && right_name == "low";
                    assert_eq!(
                        joined.as_str().contains('\u{1F600}'),
                        merged,
                        "{label}: the pair must merge exactly for high+low"
                    );
                }
            }
        }
    }
}

/// The surrogate halves are separated by nodes on both sides, several levels
/// deep, and only meet at the very top.
#[test]
fn surrogate_merge_through_nested_nodes() {
    let pad = ZStr::from("q".repeat(ROPE_MIN_BYTES));
    let mut left = flat_of(&[0xD83D]);
    let mut right = flat_of(&[0xDE00]);
    let mut left_units = vec![0xD83Du16];
    let mut right_units = vec![0xDE00u16];
    // The edge units stay at the outside: pad goes on the inner sides only.
    for _ in 0..5 {
        left = pad.concat(&left);
        let mut next = units_of(&pad);
        next.extend(&left_units);
        left_units = next;
        right = right.concat(&pad);
        right_units.extend(units_of(&pad));
    }
    assert!(matches!(left.repr, Repr::Node(_)));
    assert!(matches!(right.repr, Repr::Node(_)));
    // `left` ends in the high surrogate and `right` starts with the low one,
    // both buried under nodes: they pair when the two meet at the top.
    let mut units = left_units.clone();
    units.extend(&right_units);
    let top = left.concat(&right);
    assert!(top.as_str().contains('\u{1F600}'));
    assert_agrees(&top, &units);
    // The same through nodes built the other way round (the pad on the outside
    // of the edge, the edge unit added last or first).
    let mut high_last = pad.clone();
    let mut high_units = units_of(&pad);
    for _ in 0..4 {
        high_last = high_last.concat(&pad);
        high_units.extend(units_of(&pad));
    }
    high_last = high_last.concat(&flat_of(&[0xD83D]));
    high_units.push(0xD83D);
    let mut low_first = pad.clone();
    low_first = flat_of(&[0xDE00]).concat(&low_first);
    let mut low_units = vec![0xDE00u16];
    low_units.extend(units_of(&pad));
    for _ in 0..3 {
        low_first = low_first.concat(&pad);
        low_units.extend(units_of(&pad));
    }
    assert!(matches!(high_last.repr, Repr::Node(_)));
    assert!(matches!(low_first.repr, Repr::Node(_)));
    let joined = high_last.concat(&low_first);
    let mut units = high_units.clone();
    units.extend(&low_units);
    assert_eq!(joined.len16(), units.len());
    assert_eq!(joined.as_str(), reference(&units));
    assert!(joined.as_str().contains('\u{1F600}'));
    // The merged result is flat (text ready, no operands) and its own edges are
    // the outer ones; non-ASCII flat text is a node born flattened.
    assert!(joined.ready_text().is_some() && joined.footprint() >= joined.len());
}

#[test]
fn equality_hash_and_order_go_by_text() {
    let text = "z".repeat(ROPE_MIN_BYTES * 3);
    let node = ZStr::from("z".repeat(ROPE_MIN_BYTES)).concat(&ZStr::from("z".repeat(ROPE_MIN_BYTES * 2)));
    let flat = ZStr::from(text.as_str());
    assert!(matches!(node.repr, Repr::Node(_)));
    assert_eq!(node, flat);
    assert_eq!(hash_of(&node), hash_of(&flat));
    assert_eq!(node, text.as_str());
    assert_eq!(format!("{node}"), text);
    assert_eq!(format!("{node:?}"), format!("{text:?}"));
    let smaller = ZStr::from("a");
    assert_eq!(node.cmp(&smaller), Ordering::Greater);
    assert_eq!(smaller.cmp(&node), Ordering::Less);
    let longer = node.concat(&ZStr::from("z"));
    assert_eq!(node.cmp(&longer), Ordering::Less);
    assert_ne!(node, longer);
}

#[test]
fn flattening_releases_the_children() {
    let leaf: Rc<str> = Rc::from("l".repeat(ROPE_MIN_BYTES));
    let other: Rc<str> = Rc::from("r".repeat(ROPE_MIN_BYTES));
    let node = ZStr::from(leaf.clone()).concat(&ZStr::from(other.clone()));
    assert_eq!(Rc::strong_count(&leaf), 2, "the node holds the left child");
    assert_eq!(Rc::strong_count(&other), 2, "the node holds the right child");
    let flattened_before = flattened_bytes();
    assert_eq!(node.len(), ROPE_MIN_BYTES * 2);
    assert_eq!(Rc::strong_count(&leaf), 2, "reading the length must not flatten");
    assert_eq!(flattened_bytes(), flattened_before);
    let text = node.as_str();
    assert_eq!(text.len(), ROPE_MIN_BYTES * 2);
    assert_eq!(Rc::strong_count(&leaf), 1, "flattening released the left child");
    assert_eq!(Rc::strong_count(&other), 1, "flattening released the right child");
    assert_eq!(flattened_bytes() - flattened_before, (ROPE_MIN_BYTES * 2) as u64);
    // Flattening happens once: the same buffer answers again.
    assert!(std::ptr::eq(text.as_ptr(), node.as_str().as_ptr()));
    assert_eq!(flattened_bytes() - flattened_before, (ROPE_MIN_BYTES * 2) as u64);
    assert_eq!(node.footprint(), NODE_BYTES + ROPE_MIN_BYTES * 2);
}

#[test]
fn a_shared_node_flattens_once_for_every_clone() {
    let node = ZStr::from("a".repeat(ROPE_MIN_BYTES)).concat(&ZStr::from("b".repeat(ROPE_MIN_BYTES)));
    let twin = node.clone();
    let parent = node.concat(&twin);
    let first = node.as_str();
    // Flattening a parent that contains the node reads its cached text.
    assert_eq!(parent.as_str().len(), ROPE_MIN_BYTES * 4);
    assert!(std::ptr::eq(first.as_ptr(), twin.as_str().as_ptr()));
    assert_eq!(first, twin.as_str());
}

fn deep_chain(left_leaning: bool, depth: usize) -> ZStr {
    let seed = ZStr::from("s".repeat(ROPE_MIN_BYTES));
    let piece = ZStr::from("x");
    let mut chain = seed;
    for _ in 0..depth {
        chain = if left_leaning {
            chain.concat(&piece)
        } else {
            piece.concat(&chain)
        };
    }
    chain
}

fn on_small_stack(work: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(work)
        .expect("spawn")
        .join()
        .expect("the work must not overflow or panic");
}

#[test]
fn a_million_deep_left_leaning_chain_flattens_and_drops() {
    on_small_stack(|| {
        let chain = deep_chain(true, 1_000_000);
        assert_eq!(chain.len16(), ROPE_MIN_BYTES + 1_000_000);
        let text = chain.as_str();
        assert_eq!(text.len(), ROPE_MIN_BYTES + 1_000_000);
        assert!(text.starts_with("sss") && text.ends_with("xxx"));
        drop(chain);
        // An unflattened chain must drop iteratively too.
        drop(deep_chain(true, 1_000_000));
    });
}

#[test]
fn a_million_deep_right_leaning_chain_flattens_and_drops() {
    on_small_stack(|| {
        let chain = deep_chain(false, 1_000_000);
        assert_eq!(chain.len16(), ROPE_MIN_BYTES + 1_000_000);
        let text = chain.as_str();
        assert_eq!(text.len(), ROPE_MIN_BYTES + 1_000_000);
        assert!(text.starts_with("xxx") && text.ends_with("sss"));
        drop(chain);
        drop(deep_chain(false, 1_000_000));
    });
}

#[test]
fn a_chain_with_a_surviving_shared_tail_drops_without_freeing_it() {
    on_small_stack(|| {
        let chain = deep_chain(true, 200_000);
        let mid = chain.clone();
        drop(chain);
        assert_eq!(mid.as_str().len(), ROPE_MIN_BYTES + 200_000);
    });
}

/// The old definitions, kept as the oracle: `len16` was `wtf16::len16` (or the
/// byte length for ASCII) and a unit read was `encode(..).nth(..)`.
fn assert_unit_reads_agree(value: &ZStr) {
    let text = value.as_str().to_string();
    assert_eq!(value.len16(), wtf16::len16(&text), "len16 vs the old definition");
    assert_eq!(value.is_ascii_text(), text.is_ascii());
    let total = wtf16::len16(&text);
    for index in 0..=total + 2 {
        assert_eq!(value.unit_at(index), wtf16::encode(&text).nth(index), "index {index}");
    }
    assert_eq!(value.unit_at(usize::MAX), None);
}

#[test]
fn unit_at_agrees_with_the_walk_on_every_shape() {
    for text in ["", "a", "hello", "h\u{e9}llo", "\u{20ac}x", "a\u{1F600}b", "\u{1F600}"] {
        assert_unit_reads_agree(&ZStr::from(text));
    }
    // Both halves of an astral character are separate code units.
    let astral = ZStr::from("a\u{1F600}b");
    assert_eq!(astral.len16(), 4);
    assert_eq!(astral.unit_at(1), Some(0xD83D));
    assert_eq!(astral.unit_at(2), Some(0xDE00));
    assert_eq!(astral.unit_at(3), Some(u16::from(b'b')));
    // Lone surrogates of both kinds are legal and read as one unit each.
    for units in [&[0xD83Du16][..], &[0xDE00], &[0x61, 0xD83D, 0x62], &[0xDE00, 0xD83D]] {
        let lone = flat_of(units);
        assert_eq!(lone.len16(), units.len());
        for (index, unit) in units.iter().enumerate() {
            assert_eq!(lone.unit_at(index), Some(*unit));
        }
        assert_unit_reads_agree(&lone);
    }
    // Empty string, index == length, index > length.
    let empty = ZStr::from("");
    assert_eq!((empty.len16(), empty.unit_at(0)), (0, None));
    let five = ZStr::from("hello");
    assert_eq!((five.unit_at(4), five.unit_at(5), five.unit_at(6)), (Some(111), None, None));
}

#[test]
fn unit_at_and_len16_agree_on_ropes() {
    // ASCII rope, a wide rope, and a rope with a merging surrogate seam.
    let ascii = ZStr::from("a".repeat(ROPE_MIN_BYTES)).concat(&ZStr::from("tail"));
    assert!(matches!(ascii.repr, Repr::Node(_)));
    assert_eq!(ascii.len16(), ROPE_MIN_BYTES + 4);
    assert_unit_reads_agree(&ascii);
    let wide = ZStr::from("\u{e9}".repeat(ROPE_MIN_BYTES)).concat(&ZStr::from("\u{1F600}x"));
    assert!(matches!(wide.repr, Repr::Node(_)));
    assert_eq!(wide.len16(), ROPE_MIN_BYTES + 3);
    assert_unit_reads_agree(&wide);
    let high = ZStr::from(format!("{}{}", "b".repeat(ROPE_MIN_BYTES), wtf16::from_units(&[0xD83D])));
    let low = ZStr::from(wtf16::from_units(&[0xDE00, 0x63]));
    let merged = high.concat(&low);
    assert_eq!(merged.len16(), ROPE_MIN_BYTES + 3);
    assert_eq!(merged.unit_at(ROPE_MIN_BYTES), Some(0xD83D));
    assert_eq!(merged.unit_at(ROPE_MIN_BYTES + 1), Some(0xDE00));
    assert_unit_reads_agree(&merged);
}

#[test]
fn random_strings_agree_on_len16_and_unit_at() {
    let mut rng = Rng(0xDEAD_BEEF_1234_5678);
    for _ in 0..300 {
        let units = random_units(&mut rng, 40);
        let value = flat_of(&units);
        assert_eq!(value.len16(), units.len());
        for (index, unit) in units.iter().enumerate() {
            assert_eq!(value.unit_at(index), Some(*unit));
        }
        assert_eq!(value.unit_at(units.len()), None);
    }
}

/// STRUCTURAL scaling guard (no clock): the quadratic came from every read
/// walking the code units from the start. Reading every unit of a long ASCII
/// string must never go through the `encode` walk, which is observable as the
/// ASCII fast path being selected for flat text and for a flattened rope.
#[test]
fn reading_every_unit_of_an_ascii_string_takes_the_direct_path() {
    let long = ZStr::from("x".repeat(64_000));
    assert!(matches!(long.repr, Repr::Flat(_)), "ASCII text is a bare flat string");
    assert!(long.is_ascii_text());
    let rope = ZStr::from("y".repeat(40_000)).concat(&ZStr::from("z".repeat(24_000)));
    assert!(matches!(rope.repr, Repr::Node(_)) && rope.is_ascii_text());
    for value in [&long, &rope] {
        let mut sum = 0u64;
        for index in 0..value.len16() {
            sum += u64::from(value.unit_at(index).unwrap());
        }
        assert!(sum > 0);
    }
}

/// TIMING guard, generous on purpose: 64,000 units were ~3 s per scan when the
/// read was O(index) (about 60 s for 20 scans); linear it is well under a
/// millisecond. The 2 s bound is ~1000x above the linear cost, so it cannot
/// flake, yet a quadratic regression still trips it.
#[test]
fn timing_reading_64k_ascii_units_is_not_quadratic() {
    let value = ZStr::from("a".repeat(64_000));
    let start = std::time::Instant::now();
    let mut sum = 0u64;
    for _ in 0..20 {
        for index in 0..value.len16() {
            sum += u64::from(value.unit_at(index).unwrap());
        }
    }
    assert_eq!(sum, 20 * 64_000 * 97);
    assert!(start.elapsed() < std::time::Duration::from_secs(2), "{:?}", start.elapsed());
}
