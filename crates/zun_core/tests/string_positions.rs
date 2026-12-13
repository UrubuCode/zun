//! Positions in a string agree with its UTF-16 code units, whatever it holds.

use zun_core::string_ops::{find_from, index_of, occurs_at, unit_range};
use zun_core::{wtf16, ZStr};

/// Deterministic xorshift sequence.
struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as usize
    }

    fn units(&mut self, pieces: usize) -> Vec<u16> {
        let mut out = Vec::new();
        for _ in 0..pieces {
            match self.below(7) {
                0 | 1 => out.push(u16::from(b'a') + self.below(3) as u16),
                2 => out.push(0xE9),
                3 => out.push(0x20AC),
                4 => out.extend([0xD83D, 0xDE00 + self.below(2) as u16]),
                5 => out.push(0xD83D),
                _ => out.push(0xDE00),
            }
        }
        out
    }
}

fn text(units: &[u16]) -> ZStr {
    ZStr::from(wtf16::from_units(units))
}

fn units(text: &ZStr) -> Vec<u16> {
    wtf16::encode(text).collect()
}

#[test]
fn positions_agree_with_the_code_units() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    // Around the length from which a string is indexed, and well past it.
    for pieces in [0, 1, 5, 40, 63, 64, 65, 130, 400] {
        for _ in 0..20 {
            let all = rng.units(pieces);
            let value = text(&all);
            assert_eq!(value.len16(), all.len());
            for at in 0..=all.len() {
                assert_eq!(value.unit_at(at), all.get(at).copied(), "unit {at}");
            }
            for _ in 0..30 {
                let (a, b) = (rng.below(all.len() + 1), rng.below(all.len() + 1));
                let (start, end) = (a.min(b), a.max(b));
                assert_eq!(units(&unit_range(&value, start, end)), all[start..end]);
                let pieces = rng.below(3);
                let needle = match rng.below(2) {
                    0 => rng.units(pieces),
                    _ => all[start..end.min(start + 3)].to_vec(),
                };
                let found = text(&needle);
                assert_eq!(index_of(&value, &found, a), find_from(&all, &needle, a), "{needle:x?} from {a}");
                assert_eq!(occurs_at(&value, &found, a), all[a..].starts_with(&needle), "{needle:x?} at {a}");
            }
        }
    }
}

#[test]
fn a_rope_is_indexed_once_it_is_read() {
    let part = text(&[0xE9, 0x61].repeat(400));
    let rope = part.concat(&part).concat(&ZStr::from("\u{1F600}"));
    let all = units(&rope);
    for at in (0..all.len()).step_by(37).chain([all.len() - 2, all.len() - 1]) {
        assert_eq!(rope.unit_at(at), Some(all[at]));
    }
}
