//! Tier 0 / Tier 1 equivalence for a declared field whose constructor may not
//! store it.
//!
//! `zun_sema::unset_fields::may_be_unset` decides whether a declared field
//! keeps a typed slot or is widened to a dynamic one. It used to answer from
//! whether a store appeared anywhere in the constructor body, which is a
//! presence test rather than a path test:
//!
//! ```text
//! class C { a: number; constructor(a: number) { if (a === 3) return; this.a = a; } }
//! new C(3).a       // Zun: 0        node: undefined
//! ```
//!
//! The analysis now walks paths, so every fixture whose name says the field is
//! absent reads `undefined`, and the rest are shapes where a store is reached
//! on every path -- those exist so that the walk is shown not to have moved
//! their answer.
//!
//! Three shapes are **guaranteed in fact and deliberately left widened**: a
//! store inside a `try`, a `switch` whose every arm including `default`
//! stores, and a store through `const self = this`. Crediting them is a
//! measured speed win, blocked by a separate defect -- the silent `ToNumber` on
//! a store into a typed numeric slot. The widened slot is the only reason those
//! shapes answer node's value for an `any` store, which the
//! `..._stays_widened_for_an_any_store` fixtures pin: they print `x` where a
//! narrowed slot prints `NaN`. Narrow these only after the coercion is fixed;
//! `docs/refactor-findings.md` records the order.
//!
//! **node's answer is named at every fixture and was run on the same program**
//! (type annotations stripped: `node --input-type=module -e '<program>'`). Each
//! program runs on Tier 0 and on the bridged host, and the two outcomes must be
//! identical.
//!
//! The declaration widening happens in the compiler, so these fixtures make no
//! claim about which tier ran; `equivalence_inferred_class_fields.rs` is where
//! the tier claim for a field slot lives. What is pinned here is the value,
//! identically from both entry points.

use zun_interp::{run_with, CaptureOutput};

/// These fixtures use type annotations, `switch` and `try`/`catch`, so they all
/// go through the OXC front end with the std prelude.
const OXC: &str = "//oxc\n";

fn compile(src: &str) -> Vec<u8> {
    zun_compiler::compile_with_oxc(src, true)
        .expect("compiles")
        .write()
}

/// What a run observably did: its printed lines and how it ended.
type Outcome = (Vec<String>, Result<(), String>);

/// A failure reduced to its cause: the two entry points wrap it in different
/// error enums and attribute it to different frames.
fn failure(text: String) -> String {
    let start = text.find("cause: ").map(|at| at + "cause: ".len());
    match (start, text.find(", method:")) {
        (Some(start), Some(end)) if start < end => text[start..end].to_owned(),
        _ => text,
    }
}

fn run_plain(bytes: &[u8]) -> Outcome {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    let result = run_with(&module, &mut out, None)
        .map(|_| ())
        .map_err(|e| failure(format!("{e:?}")));
    (out.lines, result)
}

fn run_hooked(bytes: &[u8]) -> Outcome {
    let mut out = CaptureOutput::default();
    let result = match zun_vm::execute_with_osr_counts(bytes, &mut out, 2) {
        Ok(_) => Ok(()),
        Err(e) => Err(failure(format!("{e:?}"))),
    };
    (out.lines, result)
}

/// Both tiers agree and print `want`.
fn agrees(name: &str, src: &str, want: &[&str]) {
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    let hooked = run_hooked(&bytes);
    assert_eq!(plain, hooked, "{name}: the hooked run differs from Tier 0");
    assert_eq!(plain.1, Ok(()), "{name}: the program must not fail");
    assert_eq!(plain.0, want, "{name}: unexpected output");
}

/// A class whose constructor body is `body`, read back through `String(.a)` for
/// each of `args`.
fn probe(name: &str, body: &str, args: &[&str], want: &[&str]) {
    let reads: String = args
        .iter()
        .map(|arg| format!("console.log(String(new C({arg}).a));\n"))
        .collect();
    agrees(
        name,
        &format!("{OXC}class C {{ a: number; constructor(n: number) {{ {body} }} }}\n{reads}"),
        want,
    );
}

/// **The case the change exists for.** node: `undefined`, `5`.
#[test]
fn an_early_return_leaves_the_field_absent() {
    probe(
        "early return",
        "if (n === 3) return; this.a = n;",
        &["3", "5"],
        &["undefined", "5"],
    );
}

/// The same `return`, one block deeper. node: `undefined`, `5`.
#[test]
fn a_return_nested_in_a_block_leaves_the_field_absent() {
    probe(
        "nested return",
        "{ if (n === 3) { return; } } this.a = n;",
        &["3", "5"],
        &["undefined", "5"],
    );
}

/// A `return` out of a loop body ends a path just as one at the top level
/// does. node: `undefined`, `1`.
#[test]
fn a_return_out_of_a_loop_leaves_the_field_absent() {
    probe(
        "return in a loop",
        "for (let i = 0; i < n; i++) { if (i === 2) return; } this.a = n;",
        &["5", "1"],
        &["undefined", "1"],
    );
}

/// A `break` and a `continue` stay inside the loop, so the store after it is
/// reached on every path. node: `5`.
#[test]
fn a_break_or_continue_inside_a_loop_keeps_the_field_set() {
    probe(
        "break and continue in a loop",
        "for (let i = 0; i < n; i++) { if (i === 2) break; if (i === 1) continue; } this.a = n;",
        &["5"],
        &["5"],
    );
}

/// One arm of a branch is not every arm. node: `undefined`, `4`.
#[test]
fn a_store_in_one_arm_leaves_the_field_absent() {
    probe("one arm", "if (n > 0) { this.a = n; }", &["0", "4"], &["undefined", "4"]);
}

/// Both arms are. node: `-1`, `4`.
#[test]
fn a_store_in_both_arms_keeps_the_field_set() {
    probe(
        "both arms",
        "if (n > 0) { this.a = n; } else { this.a = -1; }",
        &["0", "4"],
        &["-1", "4"],
    );
}

/// A loop body may run zero times. node: `undefined`, `2`.
#[test]
fn a_store_only_inside_a_loop_leaves_the_field_absent() {
    probe(
        "store inside a loop",
        "for (let i = 0; i < n; i++) { this.a = i; }",
        &["0", "3"],
        &["undefined", "2"],
    );
}

/// `cond && (this.a = n)` stores only when `cond` holds. node: `undefined`, `4`.
#[test]
fn a_short_circuited_store_leaves_the_field_absent() {
    probe(
        "short-circuited store",
        "(n > 0) && (this.a = n);",
        &["0", "4"],
        &["undefined", "4"],
    );
}

/// A closure that is never called stores nothing. node: `undefined`, `20`.
#[test]
fn a_store_in_an_uncalled_closure_leaves_the_field_absent() {
    probe(
        "store in a closure",
        "const set = () => { this.a = n; }; if (n > 10) set();",
        &["1", "20"],
        &["undefined", "20"],
    );
}

/// A constructor that throws hands no object back, so a guard ahead of the
/// store does not cost the typed slot. node: `2`, then `RangeError`.
#[test]
fn a_throwing_guard_keeps_the_field_set() {
    agrees(
        "throwing guard",
        &format!(
            "{OXC}class C {{ a: number; constructor(n: number) {{ if (n < 0) throw new RangeError(\"negative\"); this.a = n; }} }}\n\
             console.log(String(new C(2).a));\n\
             try {{ new C(-1); }} catch (e: any) {{ console.log(e.name); }}\n"
        ),
        &["2", "RangeError"],
    );
}

/// A store in a `try` body can be cut short by a throw the `catch` swallows.
/// node: `undefined`, `2`.
#[test]
fn a_store_in_a_caught_try_body_leaves_the_field_absent() {
    probe(
        "store in a caught try body",
        "try { if (n < 0) throw new RangeError(\"negative\"); this.a = n; } catch (e) { }",
        &["-1", "2"],
        &["undefined", "2"],
    );
}

/// Unless the handler stores too, in which case the store is reached on every
/// path -- and the slot still stays widened (see the module header). node: `0`,
/// `2`.
#[test]
fn a_store_in_the_try_body_and_the_catch_keeps_the_field_set() {
    probe(
        "store in the try body and the catch",
        "try { if (n < 0) throw new RangeError(\"negative\"); this.a = n; } catch (e) { this.a = 0; }",
        &["-1", "2"],
        &["0", "2"],
    );
}

/// `finally` runs on every way out of the statement, the early `return`
/// included. node: `3`, `7`.
#[test]
fn a_store_in_finally_survives_an_early_return() {
    probe(
        "store in finally",
        "try { if (n === 3) return; } finally { this.a = n; }",
        &["3", "7"],
        &["3", "7"],
    );
}

/// A `return` inside a `try` is a path out of the constructor and is counted,
/// which is the half that must survive the widening above. node: `undefined`,
/// `7`.
#[test]
fn a_return_inside_a_try_leaves_the_field_absent() {
    probe(
        "return inside a try",
        "try { if (n === 3) return; } finally { } this.a = n;",
        &["3", "7"],
        &["undefined", "7"],
    );
}

/// Every arm stores, `default` included, with an empty arm falling into the
/// next. The slot stays widened all the same. node: `12`, `99`.
#[test]
fn a_switch_whose_every_arm_stores_keeps_the_field_set() {
    probe(
        "switch with a storing default",
        "switch (n) { case 1: case 2: this.a = 12; break; default: this.a = 99; }",
        &["2", "5"],
        &["12", "99"],
    );
}

/// A `return` inside a switch arm is counted too. node: `undefined`, `2`.
#[test]
fn a_return_inside_a_switch_arm_leaves_the_field_absent() {
    probe(
        "return inside a switch arm",
        "switch (n) { case 1: return; } this.a = n;",
        &["1", "2"],
        &["undefined", "2"],
    );
}

/// A `continue` inside a switch belongs to the enclosing loop, not to the
/// switch, so it is not a path out of the constructor and the store after the
/// loop is still reached. node: `3`.
#[test]
fn a_continue_inside_a_switch_in_a_loop_keeps_the_field_set() {
    probe(
        "continue inside a switch in a loop",
        "for (let i = 0; i < n; i++) { switch (i) { case 1: continue; } } this.a = n;",
        &["3"],
        &["3"],
    );
}

/// Without a `default` the discriminant may match nothing. node: `undefined`,
/// `1`.
#[test]
fn a_switch_without_a_default_leaves_the_field_absent() {
    probe(
        "switch without a default",
        "switch (n) { case 1: this.a = 1; break; }",
        &["9", "1"],
        &["undefined", "1"],
    );
}

/// An arm that breaks out before storing leaves the field unset. node:
/// `undefined`, `99`.
#[test]
fn a_switch_arm_that_breaks_before_storing_leaves_the_field_absent() {
    probe(
        "switch arm that breaks first",
        "switch (n) { case 1: break; default: this.a = 99; }",
        &["1", "2"],
        &["undefined", "99"],
    );
}

/// `const self = this` stores the same slot; the alias is deliberately not
/// followed, so the slot stays widened. node: `6`.
#[test]
fn a_store_through_an_alias_of_this_keeps_the_field_set() {
    probe("store through an alias", "const self = this; self.a = n;", &["6"], &["6"]);
}

/// **The counter-example that holds the three widenings in place.** Each of
/// these shapes stores on every path, so crediting it would give the field a
/// typed numeric slot -- and a typed numeric slot silently runs `ToNumber` on
/// the stored value, so each of these would print `NaN`. Widened, they print
/// `x`, which is what node and Bun print. Fix the coercion before narrowing
/// them; see `docs/refactor-findings.md`.
#[test]
fn the_guaranteed_shapes_stay_widened_for_an_any_store() {
    for (name, body) in [
        ("alias", "const self = this; self.a = n;"),
        ("switch", "switch (1) { case 1: this.a = n; break; default: this.a = n; }"),
        ("try and catch", "try { this.a = n; } catch (e) { this.a = 0; }"),
        ("finally", "try { } finally { this.a = n; }"),
    ] {
        agrees(
            name,
            &format!(
                "{OXC}class C {{ a: number; constructor(n: any) {{ {body} }} }}\n\
                 console.log(String(new C(\"x\").a));\n"
            ),
            &["x"],
        );
    }
}

/// An alias that is assigned again may be any other object by then. node:
/// `undefined`.
#[test]
fn a_store_through_a_reassigned_alias_leaves_the_field_absent() {
    agrees(
        "store through a reassigned alias",
        &format!(
            "{OXC}class C {{ a: number; constructor(n: number, other: any) {{ let self: any = this; if (other) self = other; self.a = n; }} }}\n\
             console.log(String(new C(6, {{}}).a));\n"
        ),
        &["undefined"],
    );
}

/// A store through a method the constructor calls is not followed: `init` can
/// be overridden, so the declared body is not the one that runs. node: `8`,
/// `undefined`.
#[test]
fn a_store_in_an_init_method_is_not_followed() {
    agrees(
        "store in an init method",
        &format!(
            "{OXC}class C {{ a: number; constructor(n: number) {{ this.init(n); }} init(n: number) {{ this.a = n; }} }}\n\
             class D extends C {{ init(n: number) {{ }} }}\n\
             console.log(String(new C(8).a));\n\
             console.log(String(new D(8).a));\n"
        ),
        &["8", "undefined"],
    );
}
