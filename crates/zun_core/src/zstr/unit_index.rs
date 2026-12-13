//! Where the code units of a non-ASCII string are in its UTF-8 text.
//!
//! One mark for every [`STRIDE`] units, made by the first positional read of a
//! string longer than that. A read then walks less than a stride, where it used
//! to walk from the start of the text.

use crate::wtf16;

const STRIDE: usize = 64;

/// The place of a code unit: the byte its character starts at, and whether the
/// unit is the second one of that character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) byte: usize,
    pub(crate) second: bool,
}

#[derive(Debug)]
pub(super) struct UnitIndex {
    marks: Box<[Place]>,
}

fn units_of(c: char) -> usize {
    if wtf16::lone_unit(c).is_some() { 1 } else { c.len_utf16() }
}

impl UnitIndex {
    pub(super) fn worth_it(len16: usize) -> bool {
        len16 > STRIDE
    }

    pub(super) fn of(text: &str, len16: usize) -> UnitIndex {
        let mut marks = Vec::with_capacity(len16 / STRIDE + 1);
        let mut unit = 0;
        for (byte, c) in text.char_indices() {
            let next = unit + units_of(c);
            if marks.len() * STRIDE < next {
                marks.push(Place { byte, second: marks.len() * STRIDE > unit });
            }
            unit = next;
        }
        UnitIndex { marks: marks.into_boxed_slice() }
    }

    /// The place of `unit`, which is within the string.
    pub(super) fn place(&self, text: &str, unit: usize) -> Place {
        let mark = self.marks[unit / STRIDE];
        walk(text, mark.byte, unit % STRIDE + usize::from(mark.second))
    }

    /// The code unit the character at `byte` starts at.
    pub(super) fn unit_of(&self, text: &str, byte: usize) -> usize {
        let after = self.marks.partition_point(|mark| mark.byte <= byte);
        let Some(mark) = after.checked_sub(1) else {
            return 0;
        };
        let place = self.marks[mark];
        mark * STRIDE - usize::from(place.second) + wtf16::len16(&text[place.byte..byte])
    }
}

/// The place of the unit that is `skip` units after the character at `byte`.
pub(super) fn walk(text: &str, byte: usize, mut skip: usize) -> Place {
    for (at, c) in text[byte..].char_indices() {
        let units = units_of(c);
        if skip < units {
            return Place { byte: byte + at, second: skip == 1 };
        }
        skip -= units;
    }
    Place { byte: text.len(), second: false }
}
