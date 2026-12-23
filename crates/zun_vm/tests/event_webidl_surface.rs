//! `Event` as a WebIDL interface: prototype accessors, brands, and the
//! in-flight dispatch flag.

mod common;

use common::run_oxc;

#[test]
fn an_interface_attribute_is_an_enumerable_prototype_accessor() {
    let out = run_oxc(
        "const d: any = Object.getOwnPropertyDescriptor(Event.prototype, 'type');\n\
         console.log([typeof d.get, typeof d.set, d.enumerable, d.configurable].join('|'));\n\
         console.log(String(new Event('x').type));\n\
         console.log(String(Object.hasOwn(new Event('x'), 'type')));",
    );
    // WebIDL §3.7.6: enumerable and configurable, with no setter when readonly,
    // and never an own property of the instance.
    assert_eq!(out, ["function|undefined|true|true", "x", "false"]);
}

#[test]
fn url_also_reports_its_attributes_as_accessors() {
    let out = run_oxc(
        "const d: any = Object.getOwnPropertyDescriptor(URL.prototype, 'href');\n\
         console.log([typeof d.get, d.enumerable, d.configurable].join('|'));",
    );
    assert_eq!(out, ["function|true|true"]);
}

#[test]
fn the_brand_comes_from_the_nearest_interface_in_the_chain() {
    let out = run_oxc(
        "const show = (v: any) => Object.prototype.toString.call(v);\n\
         console.log(show(new Event('a')));\n\
         console.log(show(new CustomEvent('b')));\n\
         console.log(show(new EventTarget()));\n\
         console.log(show(new URL('https://a.b/')));\n\
         console.log(show(new AbortController()));",
    );
    // A CustomEvent must not brand itself `[object Event]` just because its
    // chain also reaches Event.
    assert_eq!(
        out,
        [
            "[object Event]",
            "[object CustomEvent]",
            "[object EventTarget]",
            "[object URL]",
            "[object AbortController]"
        ]
    );
}

#[test]
fn an_event_in_flight_cannot_be_re_dispatched() {
    let out = run_oxc(
        "const t = new EventTarget();\n\
         const ev = new Event('z');\n\
         t.addEventListener('z', () => {\n\
           try { t.dispatchEvent(ev); console.log('recursed'); }\n\
           catch (e: any) { console.log(e.constructor.name + ':' + e.message); }\n\
         });\n\
         console.log(String(t.dispatchEvent(ev)));\n\
         console.log(String(t.dispatchEvent(ev)));",
    );
    // DOM §2.9 step 1, and the flag is cleared so the second dispatch works.
    assert_eq!(
        out,
        [
            "Error:The event \"z\" is already being dispatched",
            "true",
            "Error:The event \"z\" is already being dispatched",
            "true"
        ]
    );
}

#[test]
fn a_listener_that_throws_still_clears_the_in_flight_flag() {
    let out = run_oxc(
        "const t = new EventTarget();\n\
         const ev = new Event('boom');\n\
         t.addEventListener('boom', () => { throw new RangeError('x'); });\n\
         try { t.dispatchEvent(ev); } catch (e: any) { console.log(e.constructor.name); }\n\
         const u = new EventTarget();\n\
         u.addEventListener('boom', () => console.log('ran'));\n\
         console.log(String(u.dispatchEvent(ev)));",
    );
    assert_eq!(out, ["RangeError", "ran", "true"]);
}
