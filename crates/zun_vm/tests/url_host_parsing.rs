//! WHATWG URL host parsing: the IPv4 and IPv6 parsers and serializers, and
//! the `file:` Windows drive-letter rule.
//!
//! The prelude used to keep a special-scheme host verbatim after checking it
//! for forbidden code points, so `https://2130706433/` and
//! `https://[:::1]/` were both accepted as written.

mod common;

use common::run_oxc;

fn host_of(inputs: &[&str]) -> Vec<String> {
    let body: String = inputs
        .iter()
        .map(|u| {
            format!(
                "try {{ console.log(new URL({u:?}).hostname); }}\n\
                 catch (e: any) {{ console.log(e.constructor.name); }}\n"
            )
        })
        .collect();
    run_oxc(&body)
}

#[test]
fn an_ipv4_host_is_canonicalised() {
    let out = host_of(&[
        "https://192.168.000.001/",
        "https://0x7f.1/",
        "https://0177.0.0.1/",
        "https://2130706433/",
        "https://1.1/",
        "http://1.2.3.4./",
    ]);
    assert_eq!(
        out,
        [
            "192.168.0.1",
            "127.0.0.1",
            "127.0.0.1",
            "127.0.0.1",
            "1.0.0.1",
            "1.2.3.4"
        ]
    );
}

#[test]
fn an_out_of_range_ipv4_host_is_refused() {
    let out = host_of(&[
        "https://999.1.1.1/",
        "https://1.2.3.4.5/",
        "http://1.2.3.256/",
    ]);
    assert_eq!(out, ["TypeError"; 3]);
}

#[test]
fn a_domain_that_merely_contains_digits_stays_a_domain() {
    // "ends in a number" is about the LAST label only.
    let out = host_of(&["http://1.example/", "http://a.b.c/"]);
    assert_eq!(out, ["1.example", "a.b.c"]);
}

#[test]
fn an_ipv6_host_is_compressed() {
    let out = host_of(&[
        "https://[2001:DB8:0:0:0:0:0:1]/",
        "https://[::ffff:1.2.3.4]/",
        "https://[0:0:0:0:0:0:0:0]/",
        "https://[1:0:0:2:0:0:0:3]/",
    ]);
    // The first longest run of two or more zero pieces becomes `::`.
    assert_eq!(
        out,
        [
            "[2001:db8::1]",
            "[::ffff:102:304]",
            "[::]",
            "[1:0:0:2::3]"
        ]
    );
}

#[test]
fn a_malformed_ipv6_host_is_refused() {
    let out = host_of(&[
        "https://[:::1]/",
        "https://[1::2::3]/",
        "https://[1:2:3:4:5:6:7]/",
        "https://[::01.2.3.4]/",
    ]);
    assert_eq!(out, ["TypeError"; 4]);
}

#[test]
fn a_file_url_normalises_a_windows_drive_letter() {
    let out = run_oxc(
        "console.log(new URL('file:///C|/x').pathname);\n\
         console.log(new URL('file:///C|/x').href);\n\
         console.log(new URL('file:///C:/a/../..').href);\n\
         console.log(new URL('http://h/C|/x').pathname);",
    );
    // "Shorten a url's path" never removes a normalised drive letter, and the
    // rule is `file:`-only.
    assert_eq!(
        out,
        [
            "/C:/x",
            "file:///C:/x",
            "file:///C:/",
            // `|` is not in the path percent-encode set, so it survives; what
            // matters is that it is not turned into `:` outside `file:`.
            "/C|/x"
        ]
    );
}
