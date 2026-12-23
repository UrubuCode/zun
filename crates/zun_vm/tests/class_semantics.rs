//! Class and object-literal semantics of ECMA-262, on both tiers.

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
    let bytes = zun_compiler::compile_with_oxc(&format!("{OXC}{src}"), true)
        .expect("compiles")
        .write();
    let plain = run_plain(&bytes);
    let hooked = run_hooked(&bytes);
    assert_eq!(plain.0, hooked.0, "{name}: the JIT run printed differently");
    assert_eq!(plain.1, hooked.1, "{name}: the JIT run ended differently");
    assert_eq!(plain.1, Ok(()), "{name}: the program must not fail");
    assert_eq!(plain.0, want, "{name}: unexpected output");
}

#[test]
fn super_in_an_object_literal_starts_at_the_literals_prototype() {
    agrees(
        "object literal super",
        r#"const base: any = {
             hello(): string { return "hello " + (this as any).name; },
             get kind(): string { return "kind " + (this as any).name; },
           };
           const child: any = {
             name: "child",
             hello(): string { return "> " + super.hello(); },
             get kind(): string { return "> " + super.kind; },
             pick(key: string): any { return super[key]; },
             later(): string { const run = () => super.hello(); return run(); },
           };
           Object.setPrototypeOf(child, base);
           console.log(child.hello());
           console.log(child.kind);
           console.log(child.pick("kind"));
           console.log(child.later());
           Object.setPrototypeOf(child, { hello(): string { return "other"; } });
           console.log(child.hello());"#,
        &[
            "> hello child",
            "> kind child",
            "kind child",
            "hello child",
            "> other",
        ],
    );
}

#[test]
fn an_anonymous_class_value_takes_its_property_key_as_name() {
    agrees(
        "class name from key",
        r#"const holder: any = { Member: class {}, "quoted": (class {}) };
           console.log(holder.Member.name);
           console.log(holder.quoted.name);
           console.log("[" + (class {} as any).name + "]");"#,
        &["Member", "quoted", "[]"],
    );
}

#[test]
fn a_class_extending_itself_throws() {
    agrees(
        "self heritage",
        r#"try {
             class Cyclic extends (Cyclic as any) {}
             console.log("no-throw");
           } catch (e: any) {
             console.log(e.constructor.name);
           }"#,
        &["ReferenceError"],
    );
}

#[test]
fn new_does_not_run_static_initializers_again() {
    agrees(
        "static initializers",
        r#"function seed(): number { console.log("field"); return 7; }
           class WithCtor {
             x: number = 1;
             static { console.log("block"); }
             constructor() {}
           }
           class Plain {
             static s: number = seed();
           }
           new WithCtor();
           new WithCtor();
           new Plain();
           new Plain();
           console.log("done " + Plain.s);"#,
        &["block", "field", "done 7"],
    );
}

#[test]
fn a_constructor_return_replaces_the_instance_only_with_an_object() {
    agrees(
        "constructor return",
        r#"class Primitive { tag: string = "kept"; constructor() { return 5 as any; } }
           class Nulled { tag: string = "kept"; constructor() { return null as any; } }
           class Replaced { constructor(value: any) { return value; } }
           class Base { tag: string = "base"; }
           class Derived extends Base {
             constructor(value: any) { super(); return value; }
           }
           console.log((new Primitive() as any).tag);
           console.log((new Nulled() as any).tag);
           console.log((new Replaced({ tag: "object" }) as any).tag);
           console.log((new Derived(undefined) as any).tag);
           console.log((new Derived({ tag: "other" }) as any).tag);
           for (const value of [1, null]) {
             try {
               new Derived(value);
               console.log("no-throw");
             } catch (e: any) {
               console.log(e.constructor.name);
             }
           }"#,
        &["kept", "kept", "object", "base", "other", "TypeError", "TypeError"],
    );
}

#[test]
fn a_declared_field_shadows_an_inherited_method() {
    agrees(
        "field over method",
        r#"class Base { run(): string { return "method"; } }
           class Derived extends Base { run: any = () => "field"; }
           const derived = new Derived();
           const asBase: Base = derived;
           console.log(derived.run());
           console.log(asBase.run());
           console.log(new Base().run());"#,
        &["field", "field", "method"],
    );
}

#[test]
fn super_in_an_arrow_reads_through_the_captured_this() {
    agrees(
        "super in arrow",
        r#"class Base {
             tag: string = "base";
             get label(): string { return "label:" + this.tag; }
             greet(): string { return "greet:" + this.tag; }
           }
           class Derived extends Base {
             read(): string {
               const f = () => super.label + "|" + super.greet();
               return f();
             }
           }
           console.log(new Derived().read());"#,
        &["label:base|greet:base"],
    );
}

#[test]
fn a_super_property_write_stores_on_the_receiver() {
    agrees(
        "super write",
        r#"class Base {
             tag: string = "base";
             set label(v: string) { this.tag = "set(" + v + ")"; }
           }
           (Base.prototype as any).plain = "proto";
           class Derived extends Base {
             write(): string { super.label = "A"; return this.tag; }
             plainWrite(): string {
               super["plain"] = "own";
               return (this as any).plain + "," + (Base.prototype as any).plain;
             }
             refused(): string {
               try { super["plain"] = "x"; return "no-throw"; }
               catch (e: any) { return e.constructor.name; }
             }
           }
           console.log(new Derived().write());
           console.log(new Derived().plainWrite());
           const frozen = new Derived();
           Object.freeze(frozen);
           console.log(frozen.refused());"#,
        &["set(A)", "own,proto", "TypeError"],
    );
}

#[test]
fn super_may_be_called_from_an_arrow_in_the_constructor() {
    agrees(
        "arrow super",
        r#"class Base { tag: string = "base"; constructor() {} }
           class Derived extends Base {
             constructor() {
               const go = () => { super(); };
               go();
               this.tag = "arrow";
             }
           }
           console.log(new Derived().tag);"#,
        &["arrow"],
    );
}

// A test for §10.2.2's "a derived constructor that completes without
// running `super()` throws" belongs here, and was written, but the check
// behind it was reverted: see the comment in
// `zun_sema/src/check/function.rs`. Deciding it needs the run-time
// initialised flag rather than a scan of the constructor's text, which
// cannot tell a synthesized constructor (it does call `super`) from an
// explicit one that does not. Restore this test with that work.

#[test]
fn a_computed_field_name_is_converted_when_the_class_is_defined() {
    agrees(
        "computed field key",
        r#"const log: string[] = [];
           const key = { toString(): string { log.push("toString"); return "coerced"; } };
           class Timed { [key as any]: string = "value"; }
           console.log(log.join());
           const a: any = new Timed();
           const b: any = new Timed();
           console.log(log.join());
           console.log(a.coerced + b.coerced);"#,
        &["toString", "toString", "valuevalue"],
    );
}
