//! `DOMException` as a WebIDL interface rather than an ECMAScript error
//! subclass: accessor attributes, legacy constants, and the interface object's
//! own prototype link.

mod common;

use common::run_oxc;

#[test]
fn name_message_and_code_are_prototype_accessors() {
    let out = run_oxc(
        "console.log(['name', 'message', 'code'].map((k: string) => {\n\
           const d: any = Object.getOwnPropertyDescriptor(DOMException.prototype, k);\n\
           return k + ':' + (d ? (d.get ? 'getter' : 'data') : 'absent');\n\
         }).join(','));\n\
         const a: any = Object.getOwnPropertyDescriptor(DOMException.prototype, 'name');\n\
         console.log(['set:' + typeof a.set, 'e:' + a.enumerable, 'c:' + a.configurable].join(' '));",
    );
    // WebIDL §3.7.6: enumerable and configurable, no setter.
    assert_eq!(
        out,
        [
            "name:getter,message:getter,code:getter",
            "set:undefined e:true c:true"
        ]
    );
}

#[test]
fn an_instance_owns_no_properties_at_all() {
    let out = run_oxc(
        "const d = new DOMException('m', 'AbortError');\n\
         console.log(JSON.stringify(Object.keys(d)));\n\
         console.log(Object.prototype.hasOwnProperty.call(d, 'name')\n\
           + '/' + Object.prototype.hasOwnProperty.call(d, 'message'));\n\
         console.log([d.name, d.message, d.code, String(d)].join('|'));",
    );
    assert_eq!(out, ["[]", "false/false", "AbortError|m|20|AbortError: m"]);
}

#[test]
fn an_ordinary_error_still_owns_its_message() {
    // The suppression above must not generalise: `Error`'s constructor defines
    // an own `message`, and so does an ECMAScript subclass with a getter.
    let out = run_oxc(
        "const e = new Error('e');\n\
         console.log(e.message + '/' + Object.prototype.hasOwnProperty.call(e, 'message'));",
    );
    assert_eq!(out, ["e/true"]);
}

#[test]
fn the_legacy_constants_are_on_both_objects_and_are_read_only() {
    let out = run_oxc(
        "console.log([(DOMException as any).ABORT_ERR, (DOMException.prototype as any).ABORT_ERR,\n\
           (DOMException as any).INDEX_SIZE_ERR, (DOMException as any).DATA_CLONE_ERR].join(','));\n\
         const d: any = Object.getOwnPropertyDescriptor(DOMException, 'ABORT_ERR');\n\
         console.log(['w:' + d.writable, 'e:' + d.enumerable, 'c:' + d.configurable].join(' '));\n\
         console.log(String(new DOMException('x', 'AbortError').code === (DOMException as any).ABORT_ERR));",
    );
    // WebIDL §3.7.5.
    assert_eq!(out, ["20,20,1,25", "w:false e:true c:false", "true"]);
}

#[test]
fn the_interface_object_inherits_function_prototype() {
    let out = run_oxc(
        "console.log(String(Object.getPrototypeOf(DOMException.prototype) === Error.prototype));\n\
         console.log(String(Object.getPrototypeOf(DOMException) === (Error as any)));\n\
         console.log(Object.prototype.toString.call(new DOMException()));",
    );
    // §3.7.1: only the prototype object inherits the inherited interface's
    // prototype; the interface object inherits %Function.prototype%.
    assert_eq!(out, ["true", "false", "[object DOMException]"]);
}
