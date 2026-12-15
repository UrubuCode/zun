//! The per-rid entry record (`Jit::fast_entry`) must never name code that does not
//! exist.
//!
//! `ensure_compiled` can fail part-way: the callees of a method are defined first
//! and finalized, then the method itself refuses to translate and the failure is
//! cached. A record that said "compiled" for the refused method would be a jump to
//! nothing; a record missing for a callee that *did* finalize would only cost speed.
//! These tests pin both halves, and that the refused method keeps being answered
//! correctly by the interpreter afterwards, repeatedly.

mod common;
use common::*;
use zun_codegen::{FastResult, Jit};

/// `add` translates and finalizes; `main` (which calls it with its default argument
/// omitted) is refused. The same shape `equivalence_nullable_references` uses for a
/// refused body.
const PARTLY_FAILING: &str = "function add(value: number = 2.0): number { return value; }\n\
     function main(): number { return add(); }";

fn rid_of(module: &zun_module::Module, name: &str) -> u32 {
    module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == name)
        .unwrap_or_else(|| panic!("no method named {name}")) as u32
        + 1
}

#[test]
fn a_method_that_failed_translation_has_no_entry_record_however_often_it_is_retried() {
    let module = compile(PARTLY_FAILING);
    let main = rid_of(&module, "main");
    let add = rid_of(&module, "add");
    let mut jit = Jit::new(&module).expect("jit builds");

    assert!(jit.fast_entry(main).is_none(), "nothing is defined yet");
    for attempt in 0..5 {
        let outcome = jit.ensure_compiled(&module, main);
        assert!(
            outcome.is_err() || matches!(outcome, Ok(false)),
            "attempt {attempt}: the refused body must not report compiled, got {outcome:?}"
        );
        assert!(jit.is_failed(main), "attempt {attempt}: the failure is cached");
        assert!(
            jit.fast_entry(main).is_none(),
            "attempt {attempt}: a failed method has no entry record"
        );
        assert!(!jit.is_defined(main) && !jit.is_compiled(main));
    }
    assert_eq!(jit.compile_attempts(main), 1, "the failure is not retried");

    // The callee that finalized before the failure is dispatchable, and its record
    // agrees with the lookups it replaces.
    if jit.is_defined(add) {
        let entry = jit.fast_entry(add).expect("a defined callee has a record");
        assert_eq!(Some(&*entry.param_kinds), jit.param_kinds(add));
        assert_eq!(entry.returns, jit.return_kind(add));
    } else {
        assert!(jit.fast_entry(add).is_none(), "an undefined method has no record");
    }

    // And the refused method is still answered correctly, by the interpreter,
    // every time.
    for _ in 0..5 {
        match interp_entry(&module) {
            zun_interp::value::Value::Float(got, _) => assert_eq!(got, 2.0),
            other => panic!("expected a float, got {other:?}"),
        }
    }
}

#[test]
fn a_record_agrees_with_the_slow_lookups_and_enters_the_same_code() {
    let module = compile(
        "function twice(x: number): number { return x + x; }\n\
         function main(): number { return twice(4.0); }",
    );
    let twice = rid_of(&module, "twice");
    let mut jit = Jit::new(&module).expect("jit builds");
    assert!(jit.fast_entry(twice).is_none(), "no record before compilation");
    assert!(matches!(jit.ensure_compiled(&module, twice), Ok(true)));

    let entry = jit.fast_entry(twice).expect("a defined method has a record");
    assert_eq!(Some(&*entry.param_kinds), jit.param_kinds(twice));
    assert_eq!(entry.returns, jit.return_kind(twice));
    assert_eq!(entry.arg_words, 1);

    let mut heap = zun_gc::Heap::new();
    let words = [4.0f64.to_bits()];
    let fast = unsafe { jit.call_fast(entry, &words, &mut heap) }.expect("fast entry");
    let slow = jit
        .call_packed_with_heap(twice, &words, &mut heap)
        .expect("packed entry");
    match fast {
        FastResult::Word(bits) => {
            assert_eq!(bits, slow);
            assert_eq!(f64::from_bits(bits), 8.0);
        }
        other => panic!("a scalar method answers a word, got {other:?}"),
    }
    // A wrong word count is refused before anything runs.
    assert!(unsafe { jit.call_fast(entry, &[], &mut heap) }.is_err());
}
