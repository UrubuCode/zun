//! ECMAScript ToNumber applied to a string, shared by Tier 0 and the Tier 1
//! host thunks so both tiers parse numeric text with one implementation.

/// ECMAScript ToNumber applied to a string: trim leading/trailing whitespace,
/// an empty result is `0`, `0x`/`0o`/`0b` prefixes parse in their radix, and
/// everything else (decimal, scientific, `Infinity`) goes through Rust's `f64`
/// parser; a failed parse is `NaN`.
pub fn js_string_to_number(text: &str) -> f64 {
    // ECMAScript StrWhiteSpace: includes U+FEFF, excludes U+0085.
    let trimmed = text.trim_matches(|c: char| matches!(c, '﻿') || (c.is_whitespace() && c != ''));
    if trimmed.is_empty() {
        return 0.0;
    }
    let radix = |prefix: &str, base: u32| -> Option<f64> {
        trimmed
            .strip_prefix(prefix)
            .filter(|rest| !rest.is_empty())
            .and_then(|rest| i64::from_str_radix(rest, base).ok())
            .map(|value| value as f64)
    };
    if let Some(value) = radix("0x", 16).or_else(|| radix("0X", 16)) {
        return value;
    }
    if let Some(value) = radix("0o", 8).or_else(|| radix("0O", 8)) {
        return value;
    }
    if let Some(value) = radix("0b", 2).or_else(|| radix("0B", 2)) {
        return value;
    }
    match trimmed {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        // Rust accepts `inf`/`infinity`/`nan` in any case; JS does not.
        _ if trimmed
            .chars()
            .any(|c| c.is_alphabetic() && c != 'e' && c != 'E') =>
        {
            f64::NAN
        }
        _ => trimmed.parse::<f64>().unwrap_or(f64::NAN),
    }
}

#[cfg(test)]
mod tests {
    use super::js_string_to_number as parse;

    #[test]
    fn parses_like_ecmascript_tonumber() {
        assert_eq!(parse("8"), 8.0);
        assert_eq!(parse("  12.5\n"), 12.5);
        assert_eq!(parse(""), 0.0);
        assert_eq!(parse("0x10"), 16.0);
        assert_eq!(parse("0b11"), 3.0);
        assert_eq!(parse("1e3"), 1000.0);
        assert_eq!(parse("-Infinity"), f64::NEG_INFINITY);
        assert!(parse("abc").is_nan());
        assert!(parse("inf").is_nan());
        assert!(parse("0x").is_nan());
    }
}
