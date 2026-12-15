//! A class record carries its class as a metadata token in a nameless slot, not
//! under the string key `__classDesc`.
//!
//! `x.constructor`, `classBox` and the `Iterator` namespace answer a *record*: a
//! dynamic object standing for a class. The class descriptor was stored in it as
//! the string-keyed property `__classDesc`, and every consumer recognised a
//! record by that key. A program object carrying the key (`{ __classDesc: C }`)
//! was therefore taken for the class itself: `typeof` answered `"function"` and
//! `===` compared it to `C` by token. A descriptor is already just a metadata
//! token (`USER_CLASS_FLAG | typedef rid` for a user class), so the fix is the
//! CLR's: identify a type by its token, held in `DynamicObject::class_token`,
//! which no program can write. No IL, no opcode and no `.zm` layout is involved,
//! so `PRELUDE_CACHE_VERSION` does not move.
//!
//! Three things are pinned here:
//! 1. the compiled module's string table no longer contains the key at all;
//! 2. what a program can see of a class instance (`typeof`, `instanceof`,
//!    enumeration, `JSON.stringify`, `constructor`) is unchanged, on **both**
//!    tiers (interpreter only, then with the JIT bridged);
//! 3. the forged record is an ordinary object, as in node.

use zun_interp::{run_with, CaptureOutput};

/// Standard TS through the OXC front end.
const OXC: &str = "//oxc\n";

type Outcome = (Vec<String>, Result<(), String>);

fn run_plain(bytes: &[u8]) -> Outcome {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    let result = run_with(&module, &mut out, None)
        .map(|_| ())
        .map_err(|e| format!("{e:?}"));
    (out.lines, result)
}

fn run_hooked(bytes: &[u8]) -> Outcome {
    let mut out = CaptureOutput::default();
    let result = match zun_vm::execute_with(bytes, &mut out) {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("{e:?}")),
    };
    (out.lines, result)
}

/// Run `src` interpreted and with the JIT bridged; both must agree, succeed and
/// print `want`.
fn agrees(name: &str, src: &str, want: &[&str]) {
    let bytes = zun_compiler::compile_with_oxc(src, true)
        .expect("compiles")
        .write();
    let plain = run_plain(&bytes);
    let hooked = run_hooked(&bytes);
    assert_eq!(plain.0, hooked.0, "{name}: the JIT run printed differently");
    assert_eq!(plain.1, hooked.1, "{name}: the JIT run ended differently");
    assert_eq!(plain.1, Ok(()), "{name}: the program must not fail");
    assert_eq!(plain.0, want, "{name}: unexpected output");
}

const CLASSES: &str = "class Pt { x: number = 1; y: number = 2; }\n\
     class Sub extends Pt { z: number = 3; }\n";

#[test]
fn the_key_is_not_interned_in_a_module_that_declares_classes() {
    // The module reads `x.constructor` and boxes a class, the two producers.
    let module = zun_compiler::compile_with_oxc(
        &format!(
            "{OXC}{CLASSES}\
             const p: any = new Pt();\n\
             console.log(typeof p.constructor);\n\
             console.log(String(p.constructor === Pt));\n\
             console.log(typeof Iterator);\n"
        ),
        true,
    )
    .expect("compiles");
    assert!(
        module.tables.type_defs.len() >= 2,
        "the module must declare classes"
    );
    let needle = b"__classDesc";
    let contains = |bytes: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    assert!(
        !contains(module.strings.as_bytes()),
        "`__classDesc` is still interned in the module's string table"
    );
    // The serialized module too, so a blob or a stray section cannot hold it.
    assert!(
        !contains(&module.write()),
        "`__classDesc` appears in the serialized module"
    );
}

#[test]
fn what_a_class_instance_shows_a_program_is_unchanged_on_both_tiers() {
    // node v25: every line of the first loop is the same text, then the second
    // (derived) line.
    agrees(
        "instance surface",
        &format!(
            "{OXC}{CLASSES}\
             function probe(o: any): string {{\n\
             \x20 return typeof o + '|' + (o instanceof Pt) + '|' + Object.keys(o).join(',') + '|' \
                 + JSON.stringify(o) + '|' + (o.constructor === Pt) + '|' + typeof o.constructor;\n\
             }}\n\
             let last = '';\n\
             for (let i = 0; i < 3000; i++) {{ last = probe(new Pt()); }}\n\
             console.log(last);\n\
             console.log(probe(new Sub()));\n\
             console.log(typeof Pt);\n"
        ),
        &[
            "object|true|x,y|{\"x\":1,\"y\":2}|true|function",
            "object|true|x,y,z|{\"x\":1,\"y\":2,\"z\":3}|false|function",
            "function",
        ],
    );
}

#[test]
fn a_program_object_holding_a_class_under_the_old_key_is_an_ordinary_object() {
    // node v25: `object`, `__classDesc`, `false`, `true`, `false`. Zun answered
    // `function` for the first and compared the object equal to the class.
    agrees(
        "forged record",
        &format!(
            "{OXC}{CLASSES}\
             const forged: any = {{ __classDesc: Pt }};\n\
             console.log(typeof forged);\n\
             console.log(Object.keys(forged).join(','));\n\
             console.log(String(forged instanceof Pt));\n\
             console.log(String(forged.__classDesc === Pt));\n\
             console.log(String(forged === (Pt as any)));\n"
        ),
        &["object", "__classDesc", "false", "true", "false"],
    );
}

#[test]
fn a_real_constructor_record_still_stands_for_its_class() {
    // The regression floor on the other side: the record must still be found.
    agrees(
        "constructor record",
        &format!(
            "{OXC}{CLASSES}\
             const p: any = new Pt();\n\
             const c: any = p.constructor;\n\
             console.log(typeof c);\n\
             console.log(String(c === Pt));\n\
             console.log(String(p instanceof c));\n\
             console.log(String(new c() instanceof Pt));\n"
        ),
        &["function", "true", "true", "true"],
    );
}
