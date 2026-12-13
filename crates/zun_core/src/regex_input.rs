//! What a match needs to know of the text it runs over, kept between matches.
//!
//! A global search asks for one match after another in the same text. Each used
//! to decode the text and count its code units from the start again, so the
//! search cost the square of its length.

use crate::{wtf16, ZStr};
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

/// Shorter texts are cheaper to decode again than to keep.
const KEPT_FROM: usize = 256;

pub(crate) struct RegexInput {
    text: ZStr,
    /// Whether some character takes two code units.
    pub(crate) astral: bool,
    chars: OnceCell<Vec<char>>,
    units: OnceCell<Vec<char>>,
}

thread_local! {
    /// The text of the last match. It is compared, not trusted by its address.
    static LAST: RefCell<Option<Rc<RegexInput>>> = const { RefCell::new(None) };
}

impl RegexInput {
    pub(crate) fn of(text: &str) -> Rc<RegexInput> {
        let keep = text.len() >= KEPT_FROM;
        if keep {
            let last = LAST.with(|last| last.borrow().clone());
            if let Some(last) = last.filter(|last| last.text.as_str() == text) {
                return last;
            }
        }
        let input = Rc::new(RegexInput {
            text: ZStr::from(text),
            astral: !text.is_ascii() && text.chars().any(|c| c.len_utf8() == 4),
            chars: OnceCell::new(),
            units: OnceCell::new(),
        });
        if keep {
            LAST.with(|last| *last.borrow_mut() = Some(input.clone()));
        }
        input
    }

    /// The length in code units.
    pub(crate) fn len16(&self) -> usize {
        self.text.len16()
    }

    /// The characters a pattern with the `u` flag sees.
    pub(crate) fn chars(&self) -> &[char] {
        self.chars.get_or_init(|| self.text.chars().collect())
    }

    /// The code units any other pattern sees, each as a character.
    pub(crate) fn units(&self) -> &[char] {
        if !self.astral {
            return self.chars();
        }
        self.units.get_or_init(|| super::regexp::split_astral(&self.text))
    }

    /// The byte of the code unit `unit`; inside a character, that of the next.
    pub(crate) fn byte_of(&self, unit: usize) -> usize {
        crate::string_ops::whole_character_at(&self.text, unit)
    }

    /// The code unit the character at `byte` starts at.
    pub(crate) fn unit_of(&self, byte: usize) -> usize {
        self.text.unit_of_byte(byte)
    }

    /// How many code units come before the character `index` of [`Self::chars`].
    pub(crate) fn units_before_char(&self, index: usize) -> usize {
        if self.astral {
            self.chars()[..index].iter().map(|c| units_of(*c)).sum()
        } else {
            index
        }
    }

    /// The first character of [`Self::chars`] at the code unit `unit` or after.
    pub(crate) fn char_at_unit(&self, unit: usize) -> Option<usize> {
        if unit > self.len16() {
            return None;
        }
        if !self.astral {
            return Some(unit);
        }
        let mut units = 0;
        for (index, c) in self.chars().iter().enumerate() {
            if units >= unit {
                return Some(index);
            }
            units += units_of(*c);
        }
        Some(self.chars().len())
    }
}

fn units_of(c: char) -> usize {
    if wtf16::lone_unit(c).is_some() { 1 } else { c.len_utf16() }
}
