//! Shared `String.prototype` algorithm core over UTF-16 code units.
//!
//! JS string methods have two surfaces in the runtime: the statically-typed
//! `zun:string` native floor (reached when the receiver is known to be
//! `string`) and the dynamic reimplementation used for `any`-typed receivers.
//! Both must behave bit-for-bit alike. To keep a single source of truth, the
//! post-coercion algorithm of each method lives here, over `&[u16]` code units
//! (or `&str`), with no heap, no `Intl`/ICU, and no argument coercion — the two
//! surfaces each marshal their receiver and arguments, then call in here.
//!
//! Code units are obtained from [`crate::wtf16::encode`]; the plane-15
//! lone-surrogate stand-in is untouched and lives entirely in `wtf16`.

use crate::wtf16;

/// ECMAScript ToIntegerOrInfinity on an already-numeric value (`-0` folds to `+0`).
pub fn integer_or_infinity(number: f64) -> f64 {
    if number.is_nan() {
        0.0
    } else if number.is_infinite() {
        number
    } else {
        number.trunc() + 0.0
    }
}

/// ToIntegerOrInfinity applied to a JS `number` index, as a usable position:
/// `None` when the index is negative or non-finite (`NaN` folds to `0`).
fn position_from_number(index: f64) -> Option<usize> {
    let i = integer_or_infinity(index);
    (i.is_finite() && i >= 0.0).then_some(i as usize)
}

/// The UTF-16 code unit of `value` at a JS `number` index under `charCodeAt` /
/// `charAt` semantics: ToIntegerOrInfinity is applied (`NaN` folds to `0`,
/// `±Infinity` stays out of range) and the unit is read through
/// [`crate::ZStr::unit_at`], the single owner of that read. `None` when the
/// index is negative, non-finite, or past the end. Shared by the interpreter
/// natives and the JIT thunk.
pub fn unit_at_number(value: &crate::ZStr, index: f64) -> Option<u16> {
    value.unit_at(position_from_number(index)?)
}

/// [`unit_at_number`] for a caller that only holds a `&str` and so has no cached
/// metadata (the `zun_natives` dispatch table, which marshals strings as
/// `&str`): the slow path, an O(index) walk of the code units.
pub fn unit_at_number_str(value: &str, index: f64) -> Option<u16> {
    wtf16::encode(value).nth(position_from_number(index)?)
}

/// Where `needle` first occurs in `value` at or after the code unit `from`.
/// Searches the bytes of an ASCII string, whose units they are, so a match near
/// the start does not cost the length of the string.
pub fn index_of(value: &crate::ZStr, needle: &crate::ZStr, from: usize) -> Option<usize> {
    if value.is_ascii_text() {
        let rest = value.as_str().get(from..)?;
        return rest.find(needle.as_str()).map(|at| at + from);
    }
    let units: Vec<u16> = wtf16::encode(value).collect();
    let needle: Vec<u16> = wtf16::encode(needle).collect();
    find_from(&units, &needle, from)
}

/// The code units `start..end` of `value`, both already within it. Costs the
/// length of the result for an ASCII string.
pub fn unit_range(value: &crate::ZStr, start: usize, end: usize) -> crate::ZStr {
    if start >= end {
        return crate::ZStr::from("");
    }
    if value.is_ascii_text() {
        return crate::ZStr::from(&value.as_str()[start..end]);
    }
    let units: Vec<u16> = wtf16::encode(value).skip(start).take(end - start).collect();
    crate::ZStr::from(wtf16::from_units(&units))
}

/// Clamp an integer-or-infinity into `[0, len]`.
pub fn clamp_index(number: f64, len: usize) -> usize {
    if number <= 0.0 {
        0
    } else if number >= len as f64 {
        len
    } else {
        number as usize
    }
}

/// Resolve a relative index (negative counts from the end) into `[0, len]`.
pub fn relative_index(number: f64, len: usize) -> usize {
    if number < 0.0 {
        let resolved = len as f64 + number;
        if resolved <= 0.0 {
            0
        } else {
            resolved as usize
        }
    } else {
        clamp_index(number, len)
    }
}

/// First index at or after `from` where `needle` occurs in `haystack`.
pub fn find_from(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    let last = haystack.len() - needle.len();
    (from..=last).find(|&start| haystack[start..start + needle.len()] == *needle)
}

/// Last index at or before `from` where `needle` occurs in `haystack`.
///
/// `from` is clamped so the match can still fit; an empty needle matches at
/// `from.min(len)`.
pub fn last_index_from(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    let start = from.min(haystack.len() - needle.len());
    (0..=start)
        .rev()
        .find(|&at| haystack[at..at + needle.len()] == *needle)
}

/// Number of non-overlapping occurrences of `needle` in `haystack`, scanning
/// left to right. An empty needle counts zero.
pub fn count_units(haystack: &[u16], needle: &[u16]) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let mut total = 0;
    let mut start = 0;
    while start + needle.len() <= haystack.len() {
        if haystack[start..start + needle.len()] == *needle {
            total += 1;
            start += needle.len();
        } else {
            start += 1;
        }
    }
    total
}

fn units_of(text: &str) -> Vec<u16> {
    wtf16::encode(text).collect()
}

/// Whether a match of `needle` can start or end inside a stored surrogate pair:
/// it begins with a lone low surrogate or ends with a lone high one. Any other
/// needle is found exactly by a byte search of the storage form.
pub fn needle_tears_pairs(needle: &str) -> bool {
    let unit = |c: Option<char>| c.and_then(wtf16::lone_unit);
    unit(needle.chars().next()).is_some_and(|u| (0xDC00..0xE000).contains(&u))
        || unit(needle.chars().next_back()).is_some_and(|u| (0xD800..0xDC00).contains(&u))
}

/// `includes`: whether the code units of `needle` occur in those of `value`.
pub fn contains(value: &str, needle: &str) -> bool {
    if !needle_tears_pairs(needle) {
        return value.contains(needle);
    }
    find_from(&units_of(value), &units_of(needle), 0).is_some()
}

/// `startsWith` over code units.
pub fn starts_with(value: &str, prefix: &str) -> bool {
    if !needle_tears_pairs(prefix) {
        return value.starts_with(prefix);
    }
    let mut units = wtf16::encode(value);
    wtf16::encode(prefix).all(|unit| units.next() == Some(unit))
}

/// `endsWith` over code units.
pub fn ends_with(value: &str, suffix: &str) -> bool {
    if !needle_tears_pairs(suffix) {
        return value.ends_with(suffix);
    }
    units_of(value).ends_with(&units_of(suffix))
}

/// `replace` with a string pattern: the first occurrence of `needle` in
/// `value` is replaced by `replacement` with `$`-pattern expansion (`$&`,
/// `$$`, `` $` ``, `$'`). No match returns `value` unchanged.
pub fn replace_first(value: &str, needle: &str, replacement: &str) -> String {
    if needle_tears_pairs(needle) {
        return replace_units(value, needle, replacement, false);
    }
    let Some(start) = value.find(needle) else {
        return value.to_string();
    };
    let end = start + needle.len();
    let mut out = String::from(&value[..start]);
    crate::expand_substitution(
        replacement,
        &[Some(needle)],
        &[None],
        &value[..start],
        &value[end..],
        &mut out,
    );
    out.push_str(&value[end..]);
    out
}

/// `replaceAll` with a string pattern: every non-overlapping occurrence of
/// `search`, expanded as [`replace_first`] does. An empty `search` inserts the
/// replacement between every UTF-16 code unit (and at both ends), tearing
/// astral pairs.
pub fn replace_all(value: &str, search: &str, replacement: &str) -> String {
    if search.is_empty() {
        let units = units_of(value);
        let needs_context = replacement.contains("$`") || replacement.contains("$'");
        let mut out_units: Vec<u16> = Vec::with_capacity(units.len() * 2 + 1);
        for at in 0..=units.len() {
            let (before, after) = if needs_context {
                (
                    wtf16::from_units(&units[..at]),
                    wtf16::from_units(&units[at..]),
                )
            } else {
                (String::new(), String::new())
            };
            let mut piece = String::new();
            crate::expand_substitution(
                replacement,
                &[Some(search)],
                &[None],
                &before,
                &after,
                &mut piece,
            );
            out_units.extend(wtf16::encode(&piece));
            if let Some(&unit) = units.get(at) {
                out_units.push(unit);
            }
        }
        return wtf16::from_units(&out_units);
    }
    if needle_tears_pairs(search) {
        return replace_units(value, search, replacement, true);
    }
    let mut out = String::new();
    let mut last = 0;
    while let Some(at) = value[last..].find(search) {
        let start = last + at;
        let end = start + search.len();
        out.push_str(&value[last..start]);
        crate::expand_substitution(
            replacement,
            &[Some(search)],
            &[None],
            &value[..start],
            &value[end..],
            &mut out,
        );
        last = end;
    }
    out.push_str(&value[last..]);
    out
}

/// The code-unit form of [`replace_first`] / [`replace_all`], for a non-empty
/// `needle` that can match inside a surrogate pair.
fn replace_units(value: &str, needle: &str, replacement: &str, every: bool) -> String {
    let units = units_of(value);
    let sought = units_of(needle);
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let mut last = 0;
    while let Some(at) = find_from(&units, &sought, last) {
        let end = at + sought.len();
        out.extend_from_slice(&units[last..at]);
        let mut piece = String::new();
        crate::expand_substitution(
            replacement,
            &[Some(needle)],
            &[None],
            &wtf16::from_units(&units[..at]),
            &wtf16::from_units(&units[end..]),
            &mut piece,
        );
        out.extend(wtf16::encode(&piece));
        last = end;
        if !every {
            break;
        }
    }
    out.extend_from_slice(&units[last..]);
    wtf16::from_units(&out)
}

/// `substring`: both ends already clamped-or-not into range here, then ordered.
pub fn substring_units(units: &[u16], start: usize, end: usize) -> &[u16] {
    let start = start.min(units.len());
    let end = end.min(units.len());
    &units[start.min(end)..start.max(end)]
}

/// `slice`: `begin`/`end` are the already-resolved relative indices; an empty
/// range yields an empty slice.
pub fn slice_units(units: &[u16], begin: usize, end: usize) -> &[u16] {
    if begin >= end {
        &[]
    } else {
        &units[begin..end]
    }
}

/// `at`: resolve a relative (possibly negative) index to an in-range unit
/// position, or `None` when out of range.
pub fn at_index(len: usize, relative: f64) -> Option<usize> {
    let resolved = if relative < 0.0 {
        len as f64 + relative
    } else {
        relative
    };
    if resolved >= 0.0 && resolved < len as f64 {
        Some(resolved as usize)
    } else {
        None
    }
}

/// `codePointAt`: the code point at an in-range unit index (surrogate pairs
/// combine), or `None` when the index is out of range.
pub fn code_point_at(units: &[u16], index: usize) -> Option<u32> {
    let first = u32::from(*units.get(index)?);
    if (0xD800..0xDC00).contains(&first) {
        if let Some(&next) = units.get(index + 1) {
            let second = u32::from(next);
            if (0xDC00..0xE000).contains(&second) {
                return Some(0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00));
            }
        }
    }
    Some(first)
}

/// Build the padding/padded units for `padStart`/`padEnd`. The caller has
/// already decided padding is needed (`target > units.len()` and `fill`
/// non-empty); `fill` is cycled to fill the gap.
pub fn pad_units(units: &[u16], target: usize, fill: &[u16], at_start: bool) -> Vec<u16> {
    let missing = target - units.len();
    let padding: Vec<u16> = fill.iter().cycle().take(missing).copied().collect();
    let mut out = Vec::with_capacity(target);
    if at_start {
        out.extend_from_slice(&padding);
        out.extend_from_slice(units);
    } else {
        out.extend_from_slice(units);
        out.extend_from_slice(&padding);
    }
    out
}

/// Maximum string length (in code units) `repeat` will produce before a
/// RangeError; matches V8's `String::kMaxLength`.
pub const REPEAT_MAX: u128 = 536_870_888;

/// `repeat`: `recv` repeated `count` times, then WTF-16-normalized. `None`
/// signals the length overflow the caller turns into a RangeError; an empty
/// receiver never overflows.
pub fn repeat(recv: &str, count: usize) -> Option<String> {
    if recv.is_empty() {
        return Some(String::new());
    }
    if (recv.len() as u128) * (count as u128) > REPEAT_MAX {
        return None;
    }
    Some(wtf16::normalize(recv.repeat(count)))
}

/// Split `text` on a string `separator` into UTF-16-faithful pieces. An empty
/// separator yields one piece per code unit; the caller applies any limit.
pub fn split_on(text: &str, separator: &str) -> Vec<String> {
    if !separator.is_empty() && !needle_tears_pairs(separator) {
        return text.split(separator).map(str::to_string).collect();
    }
    let units: Vec<u16> = wtf16::encode(text).collect();
    let sep: Vec<u16> = wtf16::encode(separator).collect();
    if sep.is_empty() {
        return units
            .iter()
            .map(|unit| wtf16::from_units(&[*unit]))
            .collect();
    }
    let mut parts = Vec::new();
    let mut from = 0;
    while let Some(at) = find_from(&units, &sep, from) {
        parts.push(wtf16::from_units(&units[from..at]));
        from = at + sep.len();
    }
    parts.push(wtf16::from_units(&units[from..]));
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAIRED: &str = "a\u{1F600}b";

    fn hi() -> String {
        wtf16::from_units(&[0xD83D])
    }

    fn lo() -> String {
        wtf16::from_units(&[0xDE00])
    }

    #[test]
    fn only_a_needle_with_an_outward_half_tears_pairs() {
        assert!(needle_tears_pairs(&hi()));
        assert!(needle_tears_pairs(&lo()));
        assert!(needle_tears_pairs(&format!("a{}", hi())));
        assert!(needle_tears_pairs(&format!("{}b", lo())));
        // A half facing inwards can only match a half that is already lone.
        assert!(!needle_tears_pairs(&format!("{}b", hi())));
        assert!(!needle_tears_pairs(&format!("a{}", lo())));
        assert!(!needle_tears_pairs("ab"));
        assert!(!needle_tears_pairs("\u{1F600}"));
        assert!(!needle_tears_pairs(""));
    }

    #[test]
    fn contains_sees_both_halves_of_a_pair() {
        assert!(contains(PAIRED, &hi()));
        assert!(contains(PAIRED, &lo()));
        assert!(contains(PAIRED, &format!("a{}", hi())));
        assert!(!contains(PAIRED, &format!("b{}", hi())));
        assert!(contains("abc", "bc"));
        assert!(!contains("abc", "d"));
    }

    #[test]
    fn starts_with_may_end_inside_a_pair() {
        assert!(starts_with(PAIRED, &format!("a{}", hi())));
        assert!(!starts_with(PAIRED, &hi()));
        assert!(!starts_with("a", &format!("a{}", hi())));
        assert!(starts_with("abc", "ab"));
        assert!(!starts_with("abc", "bc"));
    }

    #[test]
    fn ends_with_may_start_inside_a_pair() {
        assert!(ends_with(PAIRED, &format!("{}b", lo())));
        assert!(!ends_with(PAIRED, &lo()));
        assert!(!ends_with("b", &format!("{}b", lo())));
        assert!(ends_with("abc", "bc"));
        assert!(!ends_with("abc", "ab"));
    }

    #[test]
    fn replace_first_tears_the_matched_pair() {
        assert_eq!(
            replace_first(PAIRED, &hi(), "X"),
            wtf16::from_units(&[0x61, 0x58, 0xDE00, 0x62])
        );
        assert_eq!(
            replace_first(PAIRED, &lo(), "[$&]"),
            wtf16::from_units(&[0x61, 0xD83D, 0x5B, 0xDE00, 0x5D, 0x62])
        );
        // Putting the half back makes the pair one scalar again.
        assert_eq!(replace_first(PAIRED, &hi(), "$&"), PAIRED);
        assert_eq!(replace_first("abc", "b", "[$&]"), "a[b]c");
    }

    #[test]
    fn replace_all_replaces_every_half() {
        let twice = format!("{PAIRED}{PAIRED}");
        assert_eq!(
            replace_all(&twice, &lo(), "Y"),
            wtf16::from_units(&[0x61, 0xD83D, 0x59, 0x62, 0x61, 0xD83D, 0x59, 0x62])
        );
        assert_eq!(replace_all("abab", "b", "$&$&"), "abbabb");
        assert_eq!(replace_all("ab", "", "-"), "-a-b-");
    }

    #[test]
    fn split_on_splits_inside_a_pair() {
        assert_eq!(
            split_on(PAIRED, &hi()),
            vec!["a".to_string(), format!("{}b", lo())]
        );
        assert_eq!(split_on("a,b,", ","), vec!["a", "b", ""]);
        assert_eq!(split_on("", ","), vec![""]);
    }
}
