//! A `CallBuiltin` with no specialised helper compiles through the generic bridge
//! (`zun_jit_call_builtin`) and gives the interpreter's value.
//!
//! The runtime half of the bridge lives in `zun_vm`, which this crate cannot link, so
//! the host below is the test's own: it answers the bridge call with the interpreter's
//! builtin entry (`zun_interp::builtin_call`), as the VM's does, and parks a thrown
//! object in the pending-exception slot the compiled frame polls. Every case asserts
//! `is_compiled`, never skips: if eligibility refuses the program the test fails
//! instead of silently dropping its Tier 1 half.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use zun_codegen::{
    builtin_arg_word, builtin_buf_words, builtin_result_word, BridgeConfig, JitAnyAbi, JitKind,
    BUILTIN_ARG_KIND_WORD, BUILTIN_ARG_PAYLOAD_WORD, BUILTIN_ARG_TAG_WORD,
};
use zun_interp::value::Value;
use zun_interp::{CaptureOutput, RunError};

/// The pending-exception slot the compiled frame loads after a bridged call.
static PENDING: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static MODULE: Cell<*const zun_module::Module> = const { Cell::new(std::ptr::null()) };
}

extern "C" fn host_unused() {}

/// The host's `zun_jit_route_pending`: the thrown object when one is pending (every
/// handler in these programs is a catch-all), clearing the slot.
extern "C" fn host_route_pending(_catch_type_rid: i64) -> i64 {
    PENDING.swap(0, Ordering::SeqCst) as i64
}

/// The host's `zun_jit_call_builtin`: rebuild the operands, run the builtin on the
/// interpreter, box the result by what it actually is, park a throw.
extern "C" fn host_call_builtin(site: i64, buffer: *mut u64, _sp: usize, _fp: usize) {
    let id = site as u32;
    let argc = zun_natives::param_count(id);
    let words = unsafe { std::slice::from_raw_parts_mut(buffer, builtin_buf_words(argc)) };
    let result = builtin_result_word(argc);
    words[result] = 0;
    words[result + 1] = 0;
    let heap_ptr = zun_gc::current_heap_ptr().expect("a heap is installed");
    let args: Vec<Value> = (0..argc)
        .map(|index| {
            let base = builtin_arg_word(index);
            let kind = JitKind::from_byte(words[base + BUILTIN_ARG_KIND_WORD] as u8);
            let tag = words[base + BUILTIN_ARG_TAG_WORD];
            let payload = words[base + BUILTIN_ARG_PAYLOAD_WORD];
            let heap = unsafe { &*heap_ptr };
            match kind {
                JitKind::Other => JitAnyAbi::from_raw_words(tag, payload)
                    .into_any()
                    .map_or(Value::Void, Value::Any),
                JitKind::String => heap
                    .try_string(payload as u32)
                    .cloned()
                    .map(Value::Str)
                    .expect("a live string handle"),
                JitKind::Bool => Value::Bool(payload != 0),
                JitKind::Object | JitKind::Array if payload == 0 => Value::Null,
                JitKind::Object | JitKind::Array => {
                    Value::Object(unsafe { zun_gc::Obj::from_addr(payload as *mut u64) })
                }
                JitKind::Num(zun_codegen::NumKind::F64) => {
                    Value::Float(f64::from_bits(payload), zun_codegen::NumKind::F64)
                }
                JitKind::Num(kind) => Value::Int(payload as i64, kind),
                JitKind::Function => panic!("a function operand is never bridged"),
            }
        })
        .collect();
    let module = unsafe { &*MODULE.with(Cell::get) };
    let mut output = CaptureOutput::default();
    match zun_interp::builtin_call(module, None, &mut output, id, args) {
        Ok(value) => {
            let heap = unsafe { &mut *heap_ptr };
            let (tag, payload) = match &value {
                Value::Str(text) => JitAnyAbi::from_any(zun_core::Any::string(
                    heap.intern_string_for_compiled(text.clone()),
                ))
                .raw_words(),
                other => JitAnyAbi::from_any(other.box_any_cell(heap).expect("boxable")).raw_words(),
            };
            words[result] = tag;
            words[result + 1] = payload;
        }
        Err(RunError::Thrown(Value::Object(object))) => {
            PENDING.store(object.addr() as u64, Ordering::SeqCst);
        }
        Err(other) => panic!("the builtin failed: {other}"),
    }
}

fn bridge() -> BridgeConfig {
    BridgeConfig {
        call_interp: host_unused as *const u8,
        call_indirect: host_unused as *const u8,
        call_virtual: host_unused as *const u8,
        route_pending: host_route_pending as *const u8,
        null_deref: host_unused as *const u8,
        dyn_access: host_unused as *const u8,
        cast_class: host_unused as *const u8,
        call_builtin: host_call_builtin as *const u8,
        foreign_access: host_unused as *const u8,
        pending_slot_addr: PENDING.as_ptr() as u64,
    }
}

/// Run `main(): number` through both tiers and return `(interpreter, compiled)`.
fn both_tiers(body: &str) -> (f64, f64) {
    let src = format!("function main(): number {{ {body} }}");
    let module = zun_compiler::compile_with_oxc(&src, true).expect("compiles");
    let entry = module.entry_point.expect("entry point").rid();

    let mut out = CaptureOutput::default();
    let interpreted = match zun_interp::run(&module, &mut out).expect("interpreter runs") {
        Value::Float(n, _) => n,
        Value::Int(n, _) => n as f64,
        other => panic!("unexpected interpreter result {other:?} for {src}"),
    };

    let jit = unsafe { zun_codegen::Jit::compile_with_bridge(&module, bridge()) }
        .expect("jit compiles");
    assert!(
        jit.is_compiled(entry),
        "the program must compile through the generic bridge: {:?}\n{src}",
        zun_codegen::method_rejections(&module, true, true).get(&entry)
    );
    MODULE.with(|cell| cell.set(&module));
    PENDING.store(0, Ordering::SeqCst);
    let mut heap = zun_gc::Heap::new();
    let bits = jit
        .call_packed_with_heap(entry, &[], &mut heap)
        .expect("jit call");
    MODULE.with(|cell| cell.set(std::ptr::null()));
    assert_eq!(PENDING.load(Ordering::SeqCst), 0, "no throw left pending");
    (interpreted, f64::from_bits(bits))
}

fn assert_same(body: &str, expected: f64) {
    let (interpreted, compiled) = both_tiers(body);
    assert_eq!(interpreted, expected, "interpreter: {body}");
    assert_eq!(compiled, expected, "compiled: {body}");
}

/// `a + b` over `any` operands is the `addAny` builtin: a numeric result.
#[test]
fn a_bridged_builtin_returns_a_number() {
    assert_same(
        "const a: any = 1.5; const b: any = 2; return (a + b) as number;",
        3.5,
    );
}

/// A string result goes through the sweep-aware intern. The loop builds one with a
/// bridged `+` per step (so a loop of these would flood the intern table if the
/// result were interned without the sweep); only its truthiness is read back here,
/// because a string has no lowered `unbox.any` consumer. The empty string is falsy
/// and a non-empty one truthy, so the result's content matters.
#[test]
fn a_bridged_builtin_returns_a_string() {
    assert_same(
        "let s: any = 'a'; for (let k = 0; k < 40; k++) { s = s + 'bc'; } if (s) { return 1; } return 0;",
        1.0,
    );
    assert_same(
        "let s: any = ''; for (let k = 0; k < 40; k++) { s = s + ''; } if (s) { return 1; } return 0;",
        0.0,
    );
}

/// `undefined` coming back from a native declared `string` (`at` out of range) and
/// `NaN` from `undefined + 1` keep their runtime type.
#[test]
fn a_bridged_builtin_returns_undefined_and_nan() {
    assert_same(
        "const s = 'abc'; const r: any = s.at(10); return r === undefined ? 1 : 0;",
        1.0,
    );
    assert_same(
        "const u: any = undefined; const r: any = u + 1; const n = r as number; return n !== n ? 1 : 0;",
        1.0,
    );
}

/// `addAny` over two BigInts returns a raw `Object`, which must reach the consumer as
/// an object and not as `undefined`.
#[test]
fn a_bridged_builtin_returns_a_bigint_object() {
    assert_same(
        "const a: any = 1n; const b: any = 2n; const r: any = a + b; return r === undefined ? 1 : 0;",
        0.0,
    );
}

/// A builtin that throws is caught by the handler in the same compiled function: a
/// bridged builtin signals through the pending channel, so a `try` around one no
/// longer keeps the method on Tier 0.
#[test]
fn a_throw_from_a_bridged_builtin_is_caught_in_the_same_function() {
    assert_same(
        "const a: any = 1n; const b: any = 1; try { return (a + b) as number; } catch (e) { return -1; }",
        -1.0,
    );
    assert_same(
        "const a: any = 2; const b: any = 1; try { return (a + b) as number; } catch (e) { return -1; }",
        3.0,
    );
}
