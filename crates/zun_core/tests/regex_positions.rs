//! A long text, whose decoding is kept between matches, answers as a short one.

use zun_core::RegexValue;

fn spans(regex: &RegexValue, text: &str) -> Vec<(usize, usize, usize, usize)> {
    let found = regex.match_all_full(text, true).expect("matches");
    found.into_iter().map(|m| (m.start_byte, m.end_byte, m.start16, m.end16)).collect()
}

#[test]
fn matches_of_a_long_text_repeat_those_of_its_part() {
    for part in ["ol\u{e1}, mundo 12; ", "a\u{1F600}b mundo \u{1F601}7 ", "plain mundo 42 "] {
        let units = zun_core::wtf16::len16(part);
        for (source, flags) in [("mundo", "g"), (r"\d+", "g"), (r"(?=m)\w+", "g"), (r"(\w)(?<=u)n", "g"), ("\u{1F600}", "gu"), (r"(?=.)\u{1F601}", "gu"), (r"\w+", "gu")] {
            let regex = RegexValue::with_flags(source, flags).expect("compiles");
            let one = spans(&regex, part);
            let long = part.repeat(60);
            let expected: Vec<_> = (0..60)
                .flat_map(|at| {
                    let shift = move |m: &(usize, usize, usize, usize)| {
                        (m.0 + at * part.len(), m.1 + at * part.len(), m.2 + at * units, m.3 + at * units)
                    };
                    one.iter().map(shift).collect::<Vec<_>>()
                })
                .collect();
            assert_eq!(spans(&regex, &long), expected, "{source} in {part}");
            // Another text of the same length is not taken for the last one.
            let other = long.replace("mundo", "murro");
            assert_eq!(spans(&regex, &other).len(), spans(&regex, &part.replace("mundo", "murro")).len() * 60);
        }
    }
}

#[test]
fn a_match_may_start_inside_a_character_or_past_the_end() {
    let long = "x\u{1F600}y".repeat(100);
    for flags in ["", "u"] {
        let regex = RegexValue::with_flags("y", flags).expect("compiles");
        let found = regex.match_full(&long, 2, false).expect("runs").expect("found");
        assert_eq!((found.start16, found.start_byte), (3, 5));
        assert!(regex.match_full(&long, 401, false).expect("runs").is_none());
        assert!(regex.match_full(&long, 400, false).expect("runs").is_none());
    }
}
