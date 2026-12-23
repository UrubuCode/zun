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

#[test]
fn a_derived_constructor_has_no_this_until_super_returns() {
    agrees(
        "this before super",
        r#"class Base { tag: string = "base"; }
           const kind = (make: () => any) => {
             try { make(); return "no-throw"; } catch (e: any) { return e.constructor.name; }
           };
           class Early extends Base {
             constructor() {
               let seen = "read";
               try { seen += (this as any).tag; } catch (e: any) { seen = e.constructor.name; }
               super();
               this.tag = seen;
             }
           }
           class Twice extends Base { constructor() { super(); super(); } }
           class Never extends Base { constructor() {} }
           class Replaced extends Base { constructor() { return { tag: "r" } as any; } }
           class Fields extends Base { other: string = "f"; }
           console.log(new Early().tag);
           console.log(kind(() => new Twice()));
           console.log(kind(() => new Never()));
           console.log((new Replaced() as any).tag);
           console.log(new Fields().other);"#,
        &["ReferenceError", "ReferenceError", "ReferenceError", "r", "f"],
    );
}

#[test]
fn the_implicit_constructor_has_no_length() {
    agrees(
        "implicit length",
        r#"class Base { constructor(a: any, b: any) {} }
           class Derived extends Base {}
           console.log(Base.length + "," + Derived.length);"#,
        &["2,0"],
    );
}

#[test]
fn a_spread_super_fills_the_declared_parameters() {
    agrees(
        "super spread",
        r#"class Base {
             seen: string;
             constructor(a: any, b: any, ...rest: any[]) { this.seen = [a, b].concat(rest).join(); }
           }
           class Forward extends Base { constructor(...args: any[]) { super(...args); } }
           console.log(new Forward("x", "y", "z").seen);"#,
        &["x,y,z"],
    );
}

#[test]
fn a_field_read_before_its_definition_is_undefined() {
    agrees(
        "later field",
        r#"class Scope {
             early: string = "" + String((this as any).late);
             late: string = "last";
           }
           const scope = new Scope();
           console.log(scope.early + "," + scope.late);"#,
        &["undefined,last"],
    );
}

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

#[test]
fn a_concise_method_has_no_prototype_and_a_generator_method_does() {
    agrees(
        "method prototype",
        r#"class Shape { area(): number { return 1; } *rows() { yield 1; } }
           console.log("prototype" in (Shape.prototype.area as any));
           console.log("prototype" in (Shape.prototype.rows as any));"#,
        &["false", "true"],
    );
}

#[test]
fn a_static_super_write_runs_the_setter_on_the_receiver() {
    agrees(
        "static super write",
        r#"class Base {
             static get slot(): string { return "s-base"; }
             static set slot(v: string) { (this as any).kept = v; }
           }
           class Writer extends Base {
             static write(v: string): string {
               super.slot = v;
               return String((this as any).kept) + "," +
                 Object.prototype.hasOwnProperty.call(Writer, "kept") + "," +
                 Object.prototype.hasOwnProperty.call(Base, "kept");
             }
           }
           console.log(Writer.write("sv"));
           console.log(Writer.slot);"#,
        &["sv,true,false", "s-base"],
    );
}

#[test]
fn a_computed_super_call_evaluates_the_key_then_the_argument() {
    agrees(
        "computed super call",
        r#"const seen: string[] = [];
           class Base { run(value: number): number { seen.push("method"); return value * 2; } }
           class Child extends Base {
             test(): number {
               const key = () => { seen.push("key"); return "run"; };
               const arg = () => { seen.push("arg"); return 4; };
               return super[key()](arg());
             }
           }
           console.log(new Child().test());
           console.log(seen.join());"#,
        &["8", "key,arg,method"],
    );
}

#[test]
fn super_follows_a_relinked_home_object() {
    agrees(
        "relinked super",
        r#"class Base { who(): string { return "Base"; } }
           class Middle extends Base { who(): string { return "Middle(" + super.who() + ")"; } }
           class Replacement { who(): string { return "Replacement"; } }
           const m = new Middle();
           const saved: any = Object.getPrototypeOf(Middle.prototype);
           console.log(m.who());
           Object.setPrototypeOf(Middle.prototype, Replacement.prototype);
           console.log(m.who());
           Object.setPrototypeOf(Middle.prototype, saved);
           console.log(m.who());"#,
        &["Middle(Base)", "Middle(Replacement)", "Middle(Base)"],
    );
}

#[test]
fn computed_keys_run_before_static_elements() {
    agrees(
        "definition order",
        r#"const log: string[] = [];
           function k(name: string): string { log.push("key:" + name); return name; }
           class Root {}
           function heritage(): typeof Root { log.push("heritage"); return Root; }
           class Timed extends heritage() {
             static [k("a")]: string = (log.push("init:a"), "a");
             static { log.push("block"); }
             [k("m")](): string { return "m"; }
             static [k("b")]: string = (log.push("init:b"), "b");
           }
           console.log(log.join("|"));
           console.log((Timed as any).a + (Timed as any).b);"#,
        &["heritage|key:a|key:m|key:b|init:a|block|init:b", "ab"],
    );
}

#[test]
fn an_any_cast_store_does_not_declare_a_field_over_a_descriptor_or_setter() {
    agrees(
        "any cast store",
        r#"const proto: any = {};
           Object.defineProperty(proto, "locked", { value: "proto", writable: false });
           class Locked {
             result: string;
             constructor() {
               try { (this as any).locked = "assigned"; this.result = "no-throw"; }
               catch (e: any) { this.result = e.constructor.name; }
             }
           }
           Object.setPrototypeOf(Locked.prototype, proto);
           const l: any = new Locked();
           console.log(l.result + "," + l.locked);

           class Base {
             constructor() { (this as any).value = "from-base"; }
           }
           class Derived extends Base {
             stored: string = "field-init";
             seen: string;
             set value(v: string) { this.seen = v; this.stored = "setter"; }
             get value(): string { return "getter"; }
           }
           const d: any = new Derived();
           console.log(d.stored + "," + d.value + "," + Object.prototype.hasOwnProperty.call(d, "value"));"#,
        &["TypeError,proto", "field-init,getter,false"],
    );
}

#[test]
fn for_in_visits_what_a_class_instance_inherits() {
    agrees(
        "for-in inherited",
        r#"class Point { x: number = 1; method(): number { return 0; } }
           (Point.prototype as any).inherited = "from-proto";
           const seen: string[] = [];
           const p = new Point();
           for (const key in p) seen.push(key);
           console.log(seen.join());
           console.log(Object.keys(p).join());"#,
        &["x,inherited", "x"],
    );
}

#[test]
fn a_method_redefined_under_a_computed_key_is_seen_by_a_typed_call() {
    agrees(
        "computed defineProperty",
        r#"class Calc {
             add(a: number, b: number): number { return a + b; }
           }
           for (const name of ["add"]) {
             const orig: any = Object.getOwnPropertyDescriptor(Calc.prototype, name)!.value;
             Object.defineProperty(Calc.prototype, name, {
               value: function (this: any, ...args: any[]) {
                 console.log("call:" + name + "(" + args.join(",") + ")");
                 return orig.apply(this, args);
               },
             });
           }
           console.log(new Calc().add(2, 3));"#,
        &["call:add(2,3)", "5"],
    );
}

#[test]
fn a_base_constructor_sees_a_derived_field_as_undefined() {
    agrees(
        "field read before super returns",
        r#"function make(v: string): string { return v; }
           class Base {
             constructor() { console.log(this.describe()); }
             describe(): string { return "base"; }
           }
           class Derived extends Base {
             c: string = make("c");
             describe(): string { return "c=" + String(this.c); }
           }
           console.log(new Derived().describe());"#,
        &["c=undefined", "c=c"],
    );
}

#[test]
fn reflect_construct_takes_the_prototype_of_the_new_target() {
    agrees(
        "Reflect.construct newTarget",
        r#"function Point2(this: any, x: number) { this.x = x; }
           class Other {}
           const a: any = Reflect.construct(Point2, [7], Other);
           console.log(a.x, a instanceof Point2, a instanceof Other);
           class Point {
             x: number;
             target: string;
             constructor(x: number) { this.x = x; this.target = (new.target as any).name; }
           }
           const Bound: any = Point.bind(null, 10);
           const b: any = Reflect.construct(Bound, [], Other);
           console.log(b.x, b.target, Object.getPrototypeOf(b) === Other.prototype);
           const Restored: any = Point.bind(null);
           Object.defineProperty(Restored, "prototype", { value: Point.prototype, writable: false });
           class FromRestored extends Restored {}
           const c: any = new FromRestored(8);
           console.log(c.x, c instanceof FromRestored, c instanceof Point);"#,
        &["7 false true", "10 Other true", "8 true true"],
    );
}

#[test]
fn a_dynamic_to_sorted_uses_its_comparator() {
    agrees(
        "toSorted through any",
        r#"class MyArr extends Array {}
           const a: any = new MyArr();
           a.push(1, 3, 2);
           const s: any = a.toSorted((x: number, y: number) => y - x);
           console.log(s.join(","), a.join(","), s.constructor.name);
           try { a.toSorted(1); } catch (e: any) { console.log(e.constructor.name); }"#,
        &["3,2,1 1,3,2 Array", "TypeError"],
    );
}

#[test]
fn a_map_subclass_field_is_defined_after_the_constructor_adds_entries() {
    agrees(
        "Map subclass fields",
        r#"const calls: string[] = [];
           class Counting extends Map<string, number> {
             writes: number = 0;
             set(key: string, value: number): this {
               this.writes = (this.writes || 0) + 1;
               calls.push(key);
               return super.set(key, value);
             }
           }
           const m = new Counting([["a", 1], ["b", 2]]);
           m.set("c", 3);
           console.log(m.size, m.writes, calls.join("|"));"#,
        &["3 1 a|b|c"],
    );
}

#[test]
fn the_implicit_constructor_of_an_extends_null_class_throws() {
    agrees(
        "extends null",
        r#"class NullProto extends null {}
           try { new (NullProto as any)(); console.log("no-throw"); }
           catch (e: any) { console.log(e instanceof TypeError); }"#,
        &["true"],
    );
}

#[test]
fn a_base_constructor_sees_no_derived_field_but_the_derived_static() {
    agrees(
        "base reads derived",
        r#"const seen: string[] = [];
           class Base {
             constructor() {
               seen.push(String((this as any).later));
               seen.push(String((this.constructor as any).ready));
             }
           }
           class Derived extends Base {
             later: string = "installed";
             static ready: string = "static-ready";
           }
           const d = new Derived();
           console.log(seen.join("|"), d.later);"#,
        &["undefined|static-ready installed"],
    );
}

#[test]
fn a_deleted_field_stored_again_lists_after_the_keys_it_followed() {
    agrees(
        "re-added field order",
        r#"class Keys {
             b: string = "b";
             a: string = "a";
             constructor() { (this as any).z = "z"; (this as any).y = "y"; }
           }
           const k: any = new Keys();
           delete k.a;
           k.a = "again";
           console.log(Object.keys(k).join(","));
           k.w = 1;
           delete k.y;
           const seen: string[] = [];
           for (const name in k) seen.push(name);
           console.log(seen.join(","));
           delete k.a;
           k.a = "third";
           console.log(JSON.stringify(k));"#,
        &[
            "b,z,y,a",
            "b,z,a,w",
            r#"{"b":"b","z":"z","w":1,"a":"third"}"#,
        ],
    );
}
