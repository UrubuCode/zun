//! `btoa` / `atob` against the HTML base64 utility methods and the Infra
//! forgiving-base64 decoder.
//!
//! Both used to be thin wrappers over the Node Buffer codec, which truncates a
//! code unit to its low byte on encode and silently skips anything it does not
//! recognise on decode, so every malformed input produced a result.

mod common;

use common::run_oxc;

fn probe(body: &str) -> Vec<String> {
    run_oxc(&format!(
        "function t(f: any): string {{\n\
         try {{ return String(f()); }} catch (e: any) {{ return e.name; }}\n\
         }}\n{body}"
    ))
}

#[test]
fn the_declared_arity_is_one() {
    assert_eq!(probe("console.log(btoa.length + ',' + atob.length);"), ["1,1"]);
}

#[test]
fn a_missing_argument_is_a_type_error_but_undefined_is_not() {
    let out = probe(
        "console.log(t(() => (btoa as any)()));\n\
         console.log(t(() => (atob as any)()));\n\
         console.log(btoa(undefined as any));",
    );
    assert_eq!(out, ["TypeError", "TypeError", "dW5kZWZpbmVk"]);
}

#[test]
fn btoa_refuses_a_code_unit_above_latin1() {
    let out = probe(
        "console.log(t(() => btoa('\\u0100')));\n\
         console.log(t(() => btoa('a\\u1f60')));\n\
         console.log(t(() => btoa('\\ud800')));\n\
         console.log(btoa('\\u00ff'));",
    );
    assert_eq!(
        out,
        [
            "InvalidCharacterError",
            "InvalidCharacterError",
            "InvalidCharacterError",
            "/w=="
        ]
    );
}

#[test]
fn the_encode_failure_is_a_domexception_with_the_legacy_code() {
    let out = probe(
        "try { btoa('\\u0100'); console.log('no-throw'); }\n\
         catch (e: any) { console.log([e instanceof DOMException, e.name, e.code].join('|')); }",
    );
    assert_eq!(out, ["true|InvalidCharacterError|5"]);
}

#[test]
fn atob_refuses_malformed_input() {
    let out = probe(
        "console.log(t(() => atob('QQ=')));\n\
         console.log(t(() => atob('====')));\n\
         console.log(t(() => atob('Q')));\n\
         console.log(t(() => atob('-_8=')));\n\
         console.log(t(() => atob('\\u00a0QQ==')));\n\
         console.log(t(() => atob('QQ==QQ==')));",
    );
    assert_eq!(out, ["InvalidCharacterError"; 6]);
}

#[test]
fn atob_strips_ascii_whitespace_and_round_trips() {
    let out = probe(
        "console.log(atob(' Q Q = = '));\n\
         console.log(String(atob('').length));\n\
         console.log(atob(btoa('hello')));",
    );
    assert_eq!(out, ["A", "0", "hello"]);
}
