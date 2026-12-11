mod common;
use common::*;

use zun_interp::value::Value;

#[test]
fn realm_global_binding_remains_on_the_tier0_fallback() {
    let module = compile("function main(): boolean { return globalThis == global; }");
    let entry = module.entry_point.expect("entry point");
    let jit = zun_codegen::Jit::compile(&module).expect("JIT eligibility analysis");
    assert!(
        !jit.is_compiled(entry.rid()),
        "realm object access requires Tier 0"
    );
}

#[test]
fn typed_string_receiver_call_is_jit_equivalent() {
    let module = zun_compiler::compile(
        r#"import { length } from "zun:core";
        class String {
            extern length(): u64;
            isShort(): boolean { return this.length() < 4; }
        }
        function measure(value: string): boolean { return value.isShort(); }
        function main(): boolean { return true; }"#,
    )
    .expect("compile typed string receiver call");
    let measure = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "measure")
        .map(|index| index as u32 + 1)
        .expect("measure method");
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds");
    assert!(jit.is_compiled(measure));
    let mut heap = zun_gc::Heap::new();
    let value = heap.intern_string(std::rc::Rc::from("zun"));
    assert_eq!(
        jit.call_packed_with_heap(measure, &[value as u64], &mut heap)
            .unwrap(),
        1
    );
}

#[test]
fn typed_string_receiver_chain_preserves_managed_result() {
    let module = zun_compiler::compile(
        r#"import { trim, length } from "zun:core";
        class String {
            extern trim(): string;
            extern length(): u64;
            isShort(): boolean { return this.length() < 4; }
        }
        function measure(value: string): boolean { return value.trim().isShort(); }
        function main(): boolean { return true; }"#,
    )
    .expect("compile typed string receiver chain");
    let measure = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "measure")
        .map(|index| index as u32 + 1)
        .expect("measure method");
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds");
    assert!(jit.is_compiled(measure));
    let mut heap = zun_gc::Heap::new();
    let value = heap.intern_string(std::rc::Rc::from(" zun "));
    assert_eq!(
        jit.call_packed_with_heap(measure, &[value as u64], &mut heap)
            .unwrap(),
        1
    );
}

#[test]
fn collection_allocation_ids_only_apply_to_call_builtins() {
    let (map_new, _) = zun_natives::resolve("collections", "mapNew").expect("mapNew intrinsic");
    let source = format!("function main(): i32 {{ return {map_new} as i32; }}");
    let module = compile(&source);
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("constant does not look like allocation");
    assert!(jit.is_compiled(entry));
}

#[test]
fn static_class_method_uses_direct_call_without_receiver() {
    assert_equivalent(
        "class Math { static add(left: number, right: number): number { return left + right; } } function main(): number { return Math.add(19.0, 23.0); }",
    );
}

#[test]
fn array_for_of_preserves_interpreter_fallback_boundary() {
    let module = compile(
        "function main(): number { let values = new Array(2); values[0] = 20.0; values[1] = 22.0; for (let value of values) { print(value); } return 42.0; }",
    );
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::new(&module).expect("jit builds");
    assert!(
        !jit.is_compiled(entry),
        "array iteration requires Tier 0 fallback"
    );
    assert!(matches!(interp_entry(&module), Value::Float(42.0, _)));
}

#[test]
fn generic_set_has_preserves_interpreter_fallback_boundary() {
    let module = compile(
        "import { setHas } from \"zun:core\";\n\
         function contains(set: Set, value: any): boolean { return setHas(set, value); }\n\
         function main(): boolean { let set = new Set(); set.add(7); return contains(set, 7); }",
    );
    let contains = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "contains")
        .expect("contains method") as u32
        + 1;
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with fallback");
    assert!(
        !jit.is_compiled(contains),
        "generic Set.has must remain Tier 0"
    );
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn generic_map_has_preserves_interpreter_fallback_boundary() {
    let module = compile(
        "import { mapHas } from \"zun:core\";\n\
         function contains(map: Map, key: any): boolean { return mapHas(map, key); }\n\
         function main(): boolean { let map = new Map(); map.set(7, 42); return contains(map, 7); }",
    );
    let contains = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "contains")
        .expect("contains method") as u32
        + 1;
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with fallback");
    assert!(
        !jit.is_compiled(contains),
        "generic Map.has must remain Tier 0"
    );
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn checked_string_array_unbox_preserves_tier0_fallback_boundary() {
    let module = compile(
        "function read(values: Array): string { return values[0] as string; } function main(): int { let values = new Array(1); values[0] = \"hello\"; return 1; }",
    );
    let read = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "read")
        .expect("read method") as u32
        + 1;
    let jit = zun_codegen::Jit::new(&module).expect("jit builds");
    assert!(
        !jit.is_compiled(read),
        "checked string unbox must remain Tier 0"
    );
    assert!(matches!(interp_entry(&module), Value::Int(1, _)));
}

#[test]
fn interned_string_length_uses_the_typed_jit_abi() {
    let module = compile(
        "import { length } from \"zun:core\"; function measure(value: string): u64 { return length(value); } function main(): u64 { return 0; }",
    );
    let rid = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "measure")
        .expect("measure method") as u32
        + 1;
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    assert!(
        jit.is_compiled(rid),
        "measure RID {rid}, methods: {:?}",
        module.tables.method_defs
    );

    let mut heap = zun_gc::Heap::new();
    let handle = heap.intern_string(std::rc::Rc::from("hé"));
    assert!(matches!(
        jit.call_packed_with_heap(rid, &[handle as u64], &mut heap),
        Ok(2)
    ));
}

#[test]
fn aliased_intrinsic_import_uses_the_local_binding() {
    let module = compile(
        "import { length as stringLength } from \"zun:core\"; function measure(value: string): u64 { return stringLength(value); } function main(): u64 { return 0; }",
    );
    let rid = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "measure")
        .expect("measure method") as u32
        + 1;
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    assert!(jit.is_compiled(rid));
    let mut heap = zun_gc::Heap::new();
    let handle = heap.intern_string(std::rc::Rc::from("alias"));
    assert!(matches!(
        jit.call_packed_with_heap(rid, &[handle as u64], &mut heap),
        Ok(5)
    ));
}

/// Interpreter-to-JIT calls must not republish every type's layout per call:
/// that rebuild cost ~15000 cycles and was 92% of a bridged call. A layout that
/// a host overwrote after the first call therefore survives the second.
#[test]
fn heap_layouts_are_published_once_per_heap_not_per_call() {
    let module = zun_compiler::compile(
        r#"class Node { next: Node | null = null; }
        function probe(): u64 { return 1; }
        function main(): u64 { return 0; }"#,
    )
    .expect("compile");
    let probe = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "probe")
        .map(|index| index as u32 + 1)
        .expect("probe method");
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds");
    let mut heap = zun_gc::Heap::new();
    jit.call_packed_with_heap(probe, &[], &mut heap).unwrap();
    let rid = (1..64u32)
        .find(|&rid| heap.reference_slots_for(rid).is_some_and(|s| !s.is_empty()))
        .expect("the class with a reference field was published");
    heap.register_reference_slots(rid, vec![]);
    jit.call_packed_with_heap(probe, &[], &mut heap).unwrap();
    assert!(
        heap.reference_slots_for(rid).unwrap().is_empty(),
        "a second call republished the layouts"
    );
}

/// An integer-element typed-array read has one lowered form: the element as a
/// `number`, `NaN` outside the view, consumed by the `conv f64` the checker emits
/// after it. A reader that keeps the integer element type has no `conv`, and
/// nothing in the element type can stand for Tier 0's `undefined` — the sentinel
/// that used to try (`255` for a `u8`) is an ordinary element value, and a valid
/// index. So the integer-returning reader stays on Tier 0 while the
/// `number`-returning one compiles.
#[test]
fn an_integer_element_read_without_its_conv_is_refused() {
    let module = zun_compiler::compile(
        r#"import { u8ArrayGet } from "zun:core";
        function asElement(view: Uint8Array, index: u64): u8 { return u8ArrayGet(view, index); }
        function asNumber(view: Uint8Array, index: u64): number { return u8ArrayGet(view, index); }
        function main(): u64 { return 0; }"#,
    )
    .expect("compile");
    let rid = |name: &str| {
        module
            .tables
            .method_defs
            .iter()
            .position(|method| module.strings.get(method.name) == name)
            .map(|index| index as u32 + 1)
            .expect("method")
    };
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds");
    assert!(
        jit.is_compiled(rid("asNumber")),
        "the read the checker widens to a number is lowered"
    );
    assert!(
        !jit.is_compiled(rid("asElement")),
        "a read kept at its integer element type cannot report a miss"
    );
}
