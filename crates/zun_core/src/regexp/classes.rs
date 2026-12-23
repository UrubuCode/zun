//! Rewrites the character classes of a JavaScript pattern into the syntax both
//! engines read, under the rules of the flag in effect.
//!
//! The `regex` crate reads nested classes, `&&`, `--` and `~~` natively, so a
//! raw JavaScript pattern handed to it silently gains set operations in every
//! mode. This pass copies everything outside a class verbatim and re-emits each
//! class:
//!
//! * [`Mode::Legacy`] / [`Mode::Unicode`]: `[`, `&`, `~` and literal `-` are
//!   escaped, so they stay ordinary members. Unicode mode also rejects a lone
//!   `]`, `{` or `}` outside a class.
//! * [`Mode::UnicodeSets`]: the class is parsed as a ClassSetExpression
//!   (ECMAScript §22.2.1) and emitted as a `regex` class, or as a
//!   non-capturing alternation when it holds strings (§22.2.2.9).
//!
//! Every parsing loop consumes at least one character per iteration or returns,
//! and class nesting is bounded by [`MAX_DEPTH`].

use std::collections::BTreeSet;

use super::{emoji_table, RegexError};

/// How deeply `v` classes may nest.
const MAX_DEPTH: usize = 64;

/// A `regex` class matching nothing.
const NOTHING: &str = "[a&&b]";

/// The members of `\s` in ECMAScript, written as `regex` class items.
const SPACE_ITEMS: &str = "\t-\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

/// Which grammar the pattern's flags select.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// Neither `u` nor `v`.
    Legacy,
    /// The `u` flag.
    Unicode,
    /// The `v` flag.
    UnicodeSets,
}

/// The result of [`rewrite_classes`].
#[derive(Debug)]
pub(super) struct Rewritten {
    /// The pattern to compile.
    pub source: String,
    /// Whether a class uses syntax only the `regex` engine reads (nesting, set
    /// operators, `\p{..}`), so the backtracking engine must not be chosen.
    pub linear_only: bool,
}

/// The evaluated value of a `v` class or class operand.
#[derive(Debug, Default)]
struct Set {
    /// Class items valid for both engines; meaningful only when `!linear_only`.
    flat: String,
    /// Class items in `regex` syntax. Empty means no single characters.
    full: String,
    /// Whether `flat` cannot express this set.
    linear_only: bool,
    /// Members that are not exactly one code point.
    strings: BTreeSet<String>,
    /// The static MayContainStrings of the grammar.
    may_contain_strings: bool,
}

impl Set {
    fn literal(c: char) -> Self {
        let mut item = String::new();
        push_literal(c, &mut item);
        Self::plain(item)
    }

    fn plain(item: String) -> Self {
        Self {
            flat: item.clone(),
            full: item,
            ..Self::default()
        }
    }

    fn union(&mut self, other: Set) {
        self.flat.push_str(&other.flat);
        self.full.push_str(&other.full);
        self.linear_only |= other.linear_only;
        self.strings.extend(other.strings);
        self.may_contain_strings |= other.may_contain_strings;
    }

    /// The set as one bracketed operand of a `regex` set operator.
    fn operand(&self) -> String {
        if self.full.is_empty() {
            NOTHING.to_owned()
        } else {
            format!("[{}]", self.full)
        }
    }

    fn combine(self, other: Set, intersect: bool) -> Set {
        let operator = if intersect { "&&" } else { "--" };
        // The left side of a chain is already an expression of the same
        // operator, which `regex` associates to the left.
        let left = if self.full.contains(operator) && self.linear_only {
            self.full.clone()
        } else {
            self.operand()
        };
        let full = format!("{left}{operator}{}", other.operand());
        let strings = self
            .strings
            .into_iter()
            .filter(|s| other.strings.contains(s) == intersect)
            .collect();
        Set {
            flat: String::new(),
            full,
            linear_only: true,
            strings,
            may_contain_strings: self.may_contain_strings
                && (!intersect || other.may_contain_strings),
        }
    }

    /// Write this set, negated or not, as a pattern atom.
    fn render(&self, negated: bool, out: &mut Rewritten) -> Result<(), RegexError> {
        if negated && self.may_contain_strings {
            return Err(error("negated character class may contain strings"));
        }
        out.linear_only |= self.linear_only;
        let body = if self.linear_only {
            &self.full
        } else {
            &self.flat
        };
        let mut class = String::from(if negated { "[^" } else { "[" });
        if negated && self.linear_only {
            class.push_str(&self.operand());
        } else {
            class.push_str(body);
        }
        class.push(']');
        if self.strings.is_empty() {
            out.source.push_str(&class);
            return Ok(());
        }
        // Longest first, so the longest string wins; the empty one last.
        let mut strings: Vec<&String> = self.strings.iter().filter(|s| !s.is_empty()).collect();
        strings.sort_by_key(|s| std::cmp::Reverse(s.chars().count()));
        let mut alternatives: Vec<String> = strings
            .into_iter()
            .map(|s| {
                let mut text = String::new();
                s.chars().for_each(|c| push_literal(c, &mut text));
                text
            })
            .collect();
        if !body.is_empty() {
            alternatives.push(class);
        }
        if self.strings.iter().any(String::is_empty) {
            alternatives.push(String::new());
        }
        out.source.push_str("(?:");
        out.source.push_str(&alternatives.join("|"));
        out.source.push(')');
        Ok(())
    }
}

fn error(message: &str) -> RegexError {
    RegexError::new(message)
}

/// Append `c` as a literal, in a class or outside one.
fn push_literal(c: char, out: &mut String) {
    if "\\.+*?()|[]{}^$#&-~".contains(c) {
        out.push('\\');
    }
    out.push(c);
}

struct Rewriter {
    chars: Vec<char>,
    at: usize,
    mode: Mode,
    out: Rewritten,
}

/// Rewrite the classes of `source` for `mode`.
pub(super) fn rewrite_classes(source: &str, mode: Mode) -> Result<Rewritten, RegexError> {
    let mut rewriter = Rewriter {
        chars: source.chars().collect(),
        at: 0,
        mode,
        out: Rewritten {
            source: String::with_capacity(source.len()),
            linear_only: false,
        },
    };
    while let Some(c) = rewriter.peek(0) {
        match c {
            '[' if mode == Mode::UnicodeSets => {
                rewriter.at += 1;
                let (set, negated) = rewriter.set_class(0)?;
                set.render(negated, &mut rewriter.out)?;
            }
            '[' => rewriter.plain_class(),
            '\\' => rewriter.outer_escape()?,
            '{' if mode != Mode::Legacy => rewriter.quantifier()?,
            ']' | '}' if mode != Mode::Legacy => return Err(error("lone quantifier bracket")),
            _ => {
                rewriter.out.source.push(c);
                rewriter.at += 1;
            }
        }
    }
    Ok(rewriter.out)
}

impl Rewriter {
    fn peek(&self, offset: usize) -> Option<char> {
        self.chars.get(self.at + offset).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek(0) == Some(c);
        if found {
            self.at += 1;
        }
        found
    }

    /// Whether the next two characters are both `c`.
    fn doubled(&self, c: char) -> bool {
        self.peek(0) == Some(c) && self.peek(1) == Some(c)
    }

    /// The length of the escape starting at the cursor (a backslash), so that
    /// its tail is never read as class or quantifier syntax.
    fn escape_length(&self) -> usize {
        let braced = |from: usize| {
            self.chars[from..]
                .iter()
                .position(|c| *c == '}')
                .map(|close| from + close + 1 - self.at)
        };
        let hex = |count: usize| {
            (0..count).all(|k| self.peek(2 + k).is_some_and(|c| c.is_ascii_hexdigit()))
        };
        let unicode = self.mode != Mode::Legacy;
        let length = match self.peek(1) {
            None => Some(1),
            Some('p' | 'P' | 'u') if unicode && self.peek(2) == Some('{') => braced(self.at + 3),
            Some('u') if hex(4) => Some(6),
            Some('x') if hex(2) => Some(4),
            Some('c') if self.peek(2).is_some_and(|c| c.is_ascii_alphabetic()) => Some(3),
            _ => None,
        };
        length.unwrap_or(2)
    }

    fn copy(&mut self, count: usize) {
        let end = (self.at + count).min(self.chars.len());
        self.out.source.extend(&self.chars[self.at..end]);
        self.at = end;
    }

    /// An escape outside any class.
    fn outer_escape(&mut self) -> Result<(), RegexError> {
        if self.mode == Mode::UnicodeSets
            && matches!(self.peek(1), Some('p' | 'P'))
            && self.peek(2) == Some('{')
        {
            let start = self.at;
            let set = self.property()?;
            if set.may_contain_strings {
                return set.render(false, &mut self.out);
            }
            self.at = start;
        }
        let length = self.escape_length();
        self.copy(length);
        Ok(())
    }

    /// `{n}`, `{n,}` or `{n,m}`: the only use of a bare `{` in unicode mode.
    fn quantifier(&mut self) -> Result<(), RegexError> {
        let digits = |from: usize| {
            self.chars[from..]
                .iter()
                .take_while(|c| c.is_ascii_digit())
                .count()
        };
        let mut end = self.at + 1;
        let min = digits(end);
        end += min;
        if self.chars.get(end) == Some(&',') {
            end += 1;
            end += digits(end);
        }
        if min == 0 || self.chars.get(end) != Some(&'}') {
            return Err(error("incomplete quantifier"));
        }
        let count = end + 1 - self.at;
        self.copy(count);
        Ok(())
    }

    /// A class without `v`. An unterminated one is left for the engine to reject.
    fn plain_class(&mut self) {
        self.copy(1);
        if self.peek(0) == Some('^') {
            self.copy(1);
        }
        // Whether the atom just written can start a range.
        let mut can_start_range = false;
        while let Some(c) = self.peek(0) {
            if c == ']' {
                self.copy(1);
                return;
            }
            if c == '-' && can_start_range && self.peek(1).is_some_and(|c| c != ']') {
                self.copy(1);
                self.plain_atom();
                can_start_range = false;
                continue;
            }
            self.plain_atom();
            can_start_range = true;
        }
    }

    fn plain_atom(&mut self) {
        match self.peek(0) {
            Some('\\') => {
                let length = self.escape_length();
                self.copy(length);
            }
            Some(c @ ('[' | '&' | '~' | '-')) => {
                self.out.source.push('\\');
                self.out.source.push(c);
                self.at += 1;
            }
            _ => self.copy(1),
        }
    }

    /// The body of a `v` class, the cursor just past `[`. Returns the set and
    /// whether the class is negated.
    fn set_class(&mut self, depth: usize) -> Result<(Set, bool), RegexError> {
        if depth > MAX_DEPTH {
            return Err(error("character class nested too deeply"));
        }
        let negated = self.eat('^');
        if self.eat(']') {
            return Ok((Set::default(), negated));
        }
        let (mut set, is_range) = self.term(depth)?;
        let operator = ['&', '-'].into_iter().find(|c| self.doubled(*c));
        if let Some(operator) = operator {
            if is_range {
                return Err(error("a range cannot be an operand of a set operator"));
            }
            while !self.eat(']') {
                if !self.doubled(operator) {
                    return Err(error("invalid set operation in character class"));
                }
                self.at += 2;
                if operator == '&' && self.peek(0) == Some('&') {
                    return Err(error("invalid set operation in character class"));
                }
                let next = self.operand(depth)?.0;
                set = set.combine(next, operator == '&');
            }
        } else {
            while !self.eat(']') {
                if self.doubled('&') || self.doubled('-') {
                    return Err(error("set operators cannot be mixed with a union"));
                }
                let next = self.term(depth)?.0;
                set.union(next);
            }
        }
        if negated && set.may_contain_strings {
            return Err(error("negated character class may contain strings"));
        }
        Ok((set, negated))
    }

    /// An operand or a range of a union; the flag says it was a range.
    fn term(&mut self, depth: usize) -> Result<(Set, bool), RegexError> {
        let (set, low) = self.operand(depth)?;
        if self.peek(0) != Some('-') || self.doubled('-') {
            return Ok((set, false));
        }
        self.at += 1;
        let high = self.operand(depth)?.1;
        let (Some(low), Some(high)) = (low, high) else {
            return Err(error("invalid character class range"));
        };
        if low > high {
            return Err(error("range out of order in character class"));
        }
        let mut item = String::new();
        push_literal(low, &mut item);
        item.push('-');
        push_literal(high, &mut item);
        Ok((Set::plain(item), true))
    }

    /// One ClassSetOperand; a single character is also returned as itself.
    fn operand(&mut self, depth: usize) -> Result<(Set, Option<char>), RegexError> {
        match (self.peek(0), self.peek(1)) {
            (None, _) => Err(error("unterminated character class")),
            (Some('['), _) => {
                self.at += 1;
                let (inner, negated) = self.set_class(depth + 1)?;
                let full = if negated {
                    format!("[^{}]", inner.operand())
                } else {
                    inner.operand()
                };
                let set = Set {
                    flat: String::new(),
                    full,
                    linear_only: true,
                    strings: inner.strings,
                    may_contain_strings: inner.may_contain_strings,
                };
                Ok((set, None))
            }
            (Some('\\'), Some('q')) => Ok((self.string_disjunction()?, None)),
            (Some('\\'), Some('p' | 'P')) => Ok((self.property()?, None)),
            (Some('\\'), Some(escape @ ('d' | 'D' | 'w' | 'W' | 's' | 'S'))) => {
                self.at += 2;
                let items = match escape.to_ascii_lowercase() {
                    'd' => "0-9",
                    'w' => "0-9A-Z_a-z",
                    _ => SPACE_ITEMS,
                };
                let negation = if escape.is_ascii_uppercase() { "^" } else { "" };
                let set = Set {
                    flat: format!("\\{escape}"),
                    full: format!("[{negation}{items}]"),
                    ..Set::default()
                };
                Ok((set, None))
            }
            _ => {
                let c = self.set_character()?;
                Ok((Set::literal(c), Some(c)))
            }
        }
    }

    /// One ClassSetCharacter.
    fn set_character(&mut self) -> Result<char, RegexError> {
        let Some(c) = self.peek(0) else {
            return Err(error("unterminated character class"));
        };
        if c == '\\' {
            return self.set_escape();
        }
        if "()[]{}/-|".contains(c) {
            return Err(error("invalid character in character class"));
        }
        if "&!#$%*+,.:;<=>?@^`~".contains(c) && self.doubled(c) {
            return Err(error("invalid set operation in character class"));
        }
        self.at += 1;
        Ok(c)
    }

    fn hex(&self, from: usize, count: usize) -> Option<u32> {
        (0..count).try_fold(0, |value, k| {
            Some(value * 16 + self.peek(from + k)?.to_digit(16)?)
        })
    }

    /// A character escape inside a `v` class.
    fn set_escape(&mut self) -> Result<char, RegexError> {
        let invalid = || error("invalid escape in unicode mode");
        let next = self.peek(1).ok_or_else(invalid)?;
        let (c, length) = match next {
            'n' => ('\n', 2),
            'r' => ('\r', 2),
            't' => ('\t', 2),
            'f' => ('\u{c}', 2),
            'v' => ('\u{b}', 2),
            'b' => ('\u{8}', 2),
            '0' if !self.peek(2).is_some_and(|c| c.is_ascii_digit()) => ('\0', 2),
            'c' => {
                let letter = self
                    .peek(2)
                    .filter(char::is_ascii_alphabetic)
                    .ok_or_else(invalid)?;
                (char::from((letter as u32 % 32) as u8), 3)
            }
            'x' => {
                let value = self.hex(2, 2).ok_or_else(invalid)?;
                (char::from_u32(value).ok_or_else(invalid)?, 4)
            }
            'u' => return self.unicode_escape(),
            c if "^$\\.*+?()[]{}|/&-!#%,:;<=>@`~".contains(c) => (c, 2),
            _ => return Err(invalid()),
        };
        self.at += length;
        Ok(c)
    }

    /// `\u{..}` or `\uXXXX`, pairing surrogates. A lone surrogate becomes the
    /// stand-in character the string representation uses for it.
    fn unicode_escape(&mut self) -> Result<char, RegexError> {
        let invalid = || error("invalid unicode escape");
        if self.peek(2) == Some('{') {
            let mut value = 0u32;
            let mut k = 3;
            while let Some(digit) = self.peek(k).and_then(|c| c.to_digit(16)) {
                value = value.saturating_mul(16).saturating_add(digit);
                k += 1;
            }
            if k == 3 || self.peek(k) != Some('}') || value > 0x10_FFFF {
                return Err(invalid());
            }
            self.at += k + 1;
            return code_point(value).ok_or_else(invalid);
        }
        let high = self.hex(2, 4).ok_or_else(invalid)?;
        self.at += 6;
        if (0xD800..0xDC00).contains(&high) && self.peek(0) == Some('\\') && self.peek(1) == Some('u')
        {
            if let Some(low) = self.hex(2, 4).filter(|v| (0xDC00..0xE000).contains(v)) {
                self.at += 6;
                let value = 0x1_0000 + ((high - 0xD800) << 10) + (low - 0xDC00);
                return code_point(value).ok_or_else(invalid);
            }
        }
        code_point(high).ok_or_else(invalid)
    }

    /// `\q{abc|d|}` (§22.2.2.9).
    fn string_disjunction(&mut self) -> Result<Set, RegexError> {
        if self.peek(2) != Some('{') {
            return Err(error("invalid escape `\\q`"));
        }
        self.at += 3;
        let mut set = Set::default();
        let mut current = String::new();
        loop {
            match self.peek(0) {
                None => return Err(error("unterminated \\q{")),
                Some(end @ ('|' | '}')) => {
                    self.at += 1;
                    let string = std::mem::take(&mut current);
                    add_string(&mut set, &string);
                    if end == '}' {
                        return Ok(set);
                    }
                }
                Some(_) => current.push(self.set_character()?),
            }
        }
    }

    /// `\p{..}` / `\P{..}` under `v`, the cursor on the backslash.
    fn property(&mut self) -> Result<Set, RegexError> {
        let invalid = || error("invalid property name in unicode mode");
        let negated = self.peek(1) == Some('P');
        if self.peek(2) != Some('{') {
            return Err(invalid());
        }
        let length = self.escape_length();
        if length < 5 || self.peek(length - 1) != Some('}') {
            return Err(invalid());
        }
        let text: String = self.chars[self.at..self.at + length].iter().collect();
        let name = &text[3..text.len() - 1];
        self.at += length;
        if let Some(members) = emoji_table::property_of_strings(name) {
            if negated {
                return Err(invalid());
            }
            let mut set = Set {
                may_contain_strings: true,
                ..Set::default()
            };
            for member in members {
                add_string(&mut set, member);
            }
            return Ok(set);
        }
        Ok(Set {
            flat: String::new(),
            full: text,
            linear_only: true,
            ..Set::default()
        })
    }
}

/// Add one member of a string set: a single code point is a class character.
fn add_string(set: &mut Set, string: &str) {
    let mut chars = string.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => {
            push_literal(c, &mut set.flat);
            push_literal(c, &mut set.full);
        }
        _ => {
            set.may_contain_strings = true;
            set.strings.insert(string.to_owned());
        }
    }
}

/// The character standing for a code point, surrogates included.
fn code_point(value: u32) -> Option<char> {
    match u16::try_from(value) {
        Ok(unit) if (0xD800..0xE000).contains(&unit) => {
            crate::wtf16::from_units(&[unit]).chars().next()
        }
        _ => char::from_u32(value),
    }
}
