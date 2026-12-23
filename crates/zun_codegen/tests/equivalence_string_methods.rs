mod common;
use common::*;

use zun_interp::value::Value;

#[test]
fn int_recursion() {
    std::thread::Builder::new()
        .name("int-recursion-equivalence".into())
        // An interpreter frame takes some 80 KiB in a debug build.
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            assert_equivalent(
                "function sumTo(n: int): int { if (n == 0) { return 0; } return n + sumTo(n - 1); }\n\
                 function main(): int { return sumTo(100); }",
            );
        })
        .expect("spawn recursion test thread")
        .join()
        .expect("recursion test thread completed");
}

#[test]
fn extern_method_uses_interpreter_fallback_until_native_jit_lowering_exists() {
    let module = zun_compiler::compile(
        "import { receiverValue } from \"zun:core\";\n\
         class Service { extern receiverValue(value: number): number; }\n\
         function main(): number { let service = new Service(); return service.receiverValue(7.5); }",
    )
    .expect("compile extern method");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with fallback methods");
    assert!(
        !jit.is_compiled(entry),
        "native builtin call must remain Tier 0"
    );
    assert!(matches!(interp_entry(&module), Value::Float(value, _) if value == 7.5));
}

#[test]
fn string_primitive_methods_use_static_class_binding() {
    let module = zun_compiler::compile(
        "import { length, contains } from \"zun:core\";\n\
         class String { extern length(): u64; extern contains(needle: string): boolean; }\n\
         function main(): boolean { let value: string = \"zun\"; if (value.length() == 3) { return value.contains(\"u\"); } return false; }",
    )
    .expect("compile String methods");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "native String methods");
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn string_includes_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { includes } from \"zun:core\";\n\
         class String { extern includes(needle: string): boolean; }\n\
         function main(): boolean { let value: string = \"zun runtime\"; return value.includes(\"runtime\"); }",
    )
    .expect("compile String includes");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn string_index_of_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { indexOf } from \"zun:core\";\n\
         class String { extern indexOf(needle: string): int; }\n\
         function main(): int { let value: string = \"😀zun\"; return value.indexOf(\"zun\"); }",
    )
    .expect("compile String indexOf");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(
        interp_entry(&module),
        Value::Int(2, zun_il::NumKind::I32)
    ));
}

#[test]
fn string_last_index_of_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { lastIndexOf } from \"zun:core\";\n\
         class String { extern lastIndexOf(needle: string): int; }\n\
         function main(): int { let value: string = \"zunzun\"; return value.lastIndexOf(\"zun\"); }",
    )
    .expect("compile String lastIndexOf");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(
        interp_entry(&module),
        Value::Int(3, zun_il::NumKind::I32)
    ));
}

#[test]
fn string_replace_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { replace } from \"zun:core\";\n\
         class String { extern replace(needle: string, replacement: string): string; }\n\
         function main(): string { let value: string = \"zun vm\"; return value.replace(\"vm\", \"runtime\"); }",
    )
    .expect("compile String replace");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Str(value) if value.as_ref() == "zun runtime"));
}

#[test]
fn string_substring_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { substring } from \"zun:core\";\n\
         class String { extern substring(start: u64, end: u64): string; }\n\
         function main(): string { let value: string = \"😀zun\"; return value.substring(2, 5); }",
    )
    .expect("compile String substring");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Str(value) if value.as_ref() == "zun"));
}

#[test]
fn string_pad_start_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { padStart } from \"zun:core\";\n\
         class String { extern padStart(targetLength: u64, fill: string): string; }\n\
         function main(): string { let value: string = \"zun\"; return value.padStart(5, \"0\"); }",
    )
    .expect("compile String padStart");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Str(value) if value.as_ref() == "00zun"));
}

#[test]
fn string_pad_end_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { padEnd } from \"zun:core\";\n\
         class String { extern padEnd(targetLength: u64, fill: string): string; }\n\
         function main(): string { let value: string = \"zun\"; return value.padEnd(5, \"0\"); }",
    )
    .expect("compile String padEnd");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Str(value) if value.as_ref() == "zun00"));
}

#[test]
fn string_case_methods_use_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { toLowerCase, toUpperCase } from \"zun:core\";\n\
         class String { extern toLowerCase(): string; extern toUpperCase(): string; }\n\
         function main(): string { let value: string = \"ZuN\"; return value.toLowerCase() + value.toUpperCase(); }",
    )
    .expect("compile String case methods");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Str(value) if value.as_ref() == "zunZUN"));
}

#[test]
fn string_trim_boundary_methods_use_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { trimStart, trimEnd } from \"zun:core\";\n\
         class String { extern trimStart(): string; extern trimEnd(): string; }\n\
         function main(): string { let value: string = \"  zun  \"; return value.trimStart().trimEnd(); }",
    )
    .expect("compile String trim boundary methods");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Str(value) if value.as_ref() == "zun"));
}

#[test]
fn string_is_blank_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { trim, length } from \"zun:core\";\n\
         class String { extern trim(): string; extern length(): u64; isEmpty(): boolean { return this.length() == 0; } isBlank(): boolean { return this.trim().isEmpty(); } }\n\
         function main(): boolean { let value: string = \"   \"; return value.isBlank(); }",
    )
    .expect("compile String isBlank");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn string_is_not_empty_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { length } from \"zun:core\";\n\
         class String { extern length(): u64; isNotEmpty(): boolean { return this.length() != 0; } }\n\
         function main(): boolean { let value: string = \"zun\"; return value.isNotEmpty(); }",
    )
    .expect("compile String isNotEmpty");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn string_reverse_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { reverse } from \"zun:core\";\n\
         class String { extern reverse(): string; }\n\
         function main(): string { let value: string = \"zun\"; return value.reverse(); }",
    )
    .expect("compile String reverse");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Str(value) if value.as_ref() == "nuz"));
}

#[test]
fn string_receiver_loop_method_is_jit_equivalent() {
    let module = zun_compiler::compile(
        "import { length, charCodeAt } from \"zun:core\";\n\
         class String { extern length(): u64; extern charCodeAt(index: u64): u32; isAscii(): boolean { let index: u64 = 0; while (index < this.length()) { if (this.charCodeAt(index) > 127) { return false; } index = index + 1; } return true; } }\n\
         function main(): boolean { let value: string = \"zun\"; return value.isAscii(); }",
    )
    .expect("compile String isAscii");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    let is_ascii = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "isAscii")
        .map(|index| index as u32 + 1)
        .expect("isAscii method");
    assert!(
        jit.is_compiled(is_ascii),
        "string-receiver method should be JIT-eligible"
    );
    let mut heap = zun_gc::Heap::new();
    let value = heap.intern_string(std::rc::Rc::from("zun"));
    assert_eq!(
        jit.call_packed_with_heap(is_ascii, &[value as u64], &mut heap)
            .expect("jit isAscii"),
        1
    );
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn string_includes_with_managed_parameters_is_jit_equivalent() {
    let module = zun_compiler::compile(
        "import { includes } from \"zun:core\";\n\
         class String { extern includes(needle: string): boolean; }\n\
         function contains(value: string, needle: string): boolean { return value.includes(needle); }\n\
         function main(): boolean { return true; }",
    )
    .expect("compile parameterized String includes");
    let contains = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "contains")
        .map(|index| index as u32 + 1)
        .expect("contains method");
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds parameterized String includes");
    assert!(
        jit.is_compiled(contains),
        "managed string parameters should use the direct JIT ABI"
    );

    let mut heap = zun_gc::Heap::new();
    let value = heap.intern_string(std::rc::Rc::from("zun runtime"));
    let needle = heap.intern_string(std::rc::Rc::from("runtime"));
    assert_eq!(
        jit.call_packed_with_heap(contains, &[value as u64, needle as u64], &mut heap)
            .expect("jit includes"),
        1
    );
}

#[test]
fn string_index_of_with_managed_parameters_preserves_utf16_indices() {
    let module = zun_compiler::compile(
        "import { indexOf } from \"zun:core\";\n\
         class String { extern indexOf(needle: string): int; }\n\
         function locate(value: string, needle: string): int { return value.indexOf(needle); }\n\
         function main(): int { return 0; }",
    )
    .expect("compile parameterized String indexOf");
    let locate = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "locate")
        .map(|index| index as u32 + 1)
        .expect("locate method");
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds parameterized String indexOf");
    assert!(jit.is_compiled(locate));

    let mut heap = zun_gc::Heap::new();
    let value = heap.intern_string(std::rc::Rc::from("😀zun"));
    let needle = heap.intern_string(std::rc::Rc::from("zun"));
    assert_eq!(
        jit.call_packed_with_heap(locate, &[value as u64, needle as u64], &mut heap)
            .expect("jit indexOf"),
        2
    );
}

#[test]
fn string_prefix_helpers_with_managed_parameters_are_jit_equivalent() {
    let module = zun_compiler::compile(
        "import { startsWith } from \"zun:core\";\n\
         class String { extern startsWith(needle: string): boolean; }\n\
         function check(value: string, prefix: string): boolean { return value.startsWith(prefix); }\n\
         function main(): boolean { return true; }",
    )
    .expect("compile parameterized String prefix helpers");
    let check = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "check")
        .map(|index| index as u32 + 1)
        .expect("check method");
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds String prefix helpers");
    assert!(jit.is_compiled(check));

    let mut heap = zun_gc::Heap::new();
    let value = heap.intern_string(std::rc::Rc::from("zun runtime"));
    let prefix = heap.intern_string(std::rc::Rc::from("zun"));
    assert_eq!(
        jit.call_packed_with_heap(check, &[value as u64, prefix as u64], &mut heap)
            .expect("jit prefix helpers"),
        1
    );
}

#[test]
fn string_suffix_helper_with_managed_parameters_is_jit_equivalent() {
    let module = zun_compiler::compile(
        "import { endsWith } from \"zun:core\";\n\
         class String { extern endsWith(needle: string): boolean; }\n\
         function check(value: string, suffix: string): boolean { return value.endsWith(suffix); }\n\
         function main(): boolean { return true; }",
    )
    .expect("compile parameterized String suffix helper");
    let check = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "check")
        .map(|index| index as u32 + 1)
        .expect("check method");
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds String suffix helper");
    assert!(jit.is_compiled(check));

    let mut heap = zun_gc::Heap::new();
    let value = heap.intern_string(std::rc::Rc::from("zun runtime"));
    let suffix = heap.intern_string(std::rc::Rc::from("runtime"));
    assert_eq!(
        jit.call_packed_with_heap(check, &[value as u64, suffix as u64], &mut heap)
            .expect("jit suffix helper"),
        1
    );
}

#[test]
fn string_count_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { count } from \"zun:core\";\n\
         class String { extern count(needle: string): int; }\n\
         function main(): int { let value: string = \"aaaa\"; return value.count(\"aa\"); }",
    )
    .expect("compile String count");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Int(value, _) if value == 2));
}

#[test]
fn string_is_numeric_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { length, charCodeAt } from \"zun:core\";\n\
         class String { extern length(): u64; extern charCodeAt(index: u64): u32; isEmpty(): boolean { return this.length() == 0; } isNumeric(): boolean { if (this.isEmpty()) { return false; } let index: u64 = 0; while (index < this.length()) { let code: u32 = this.charCodeAt(index); if (code < 48) { return false; } if (code > 57) { return false; } index = index + 1; } return true; } }\n\
         function main(): boolean { let value: string = \"12345\"; return value.isNumeric(); }",
    )
    .expect("compile String isNumeric");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn string_compare_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { compare } from \"zun:core\";\n\
         class String { extern compare(other: string): int; }\n\
         function main(): int { let value: string = \"abc\"; return value.compare(\"abd\"); }",
    )
    .expect("compile String compare");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Int(value, _) if value == -1));
}

#[test]
fn string_is_whitespace_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { length, trim } from \"zun:core\";\n\
         class String { extern length(): u64; extern trim(): string; isEmpty(): boolean { return this.length() == 0; } isWhitespace(): boolean { if (this.isEmpty()) { return false; } return this.trim().isEmpty(); } }\n\
         function main(): boolean { let value: string = \"   \"; return value.isWhitespace(); }",
    )
    .expect("compile String isWhitespace");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn string_is_alpha_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { length, charCodeAt } from \"zun:core\";\n\
         class String { extern length(): u64; extern charCodeAt(index: u64): u32; isEmpty(): boolean { return this.length() == 0; } isAlpha(): boolean { if (this.isEmpty()) { return false; } let index: u64 = 0; while (index < this.length()) { let code: u32 = this.charCodeAt(index); if (code < 65) { return false; } if (code > 90) { if (code < 97) { return false; } if (code > 122) { return false; } } index = index + 1; } return true; } }\n\
         function main(): boolean { let value: string = \"ZunRuntime\"; return value.isAlpha(); }",
    )
    .expect("compile String isAlpha");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn string_is_alphanumeric_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { length, charCodeAt } from \"zun:core\";\n\
         class String { extern length(): u64; extern charCodeAt(index: u64): u32; isEmpty(): boolean { return this.length() == 0; } isAlphanumeric(): boolean { if (this.isEmpty()) { return false; } let index: u64 = 0; while (index < this.length()) { let code: u32 = this.charCodeAt(index); if (code < 48) { return false; } if (code > 57) { if (code < 65) { return false; } if (code > 90) { if (code < 97) { return false; } if (code > 122) { return false; } } } index = index + 1; } return true; } }\n\
         function main(): boolean { let value: string = \"Zun2026\"; return value.isAlphanumeric(); }",
    )
    .expect("compile String isAlphanumeric");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn string_case_predicates_use_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { length, charCodeAt } from \"zun:core\";\n\
         class String { extern length(): u64; extern charCodeAt(index: u64): u32; isLowerCase(): boolean { if (this.length() == 0) { return false; } let index: u64 = 0; let hasLetter: boolean = false; while (index < this.length()) { let code: u32 = this.charCodeAt(index); if (code >= 65) { if (code <= 90) { return false; } if (code >= 97) { if (code <= 122) { hasLetter = true; } } } index = index + 1; } return hasLetter; } isUpperCase(): boolean { if (this.length() == 0) { return false; } let index: u64 = 0; let hasLetter: boolean = false; while (index < this.length()) { let code: u32 = this.charCodeAt(index); if (code >= 97) { if (code <= 122) { return false; } } if (code >= 65) { if (code <= 90) { hasLetter = true; } } index = index + 1; } return hasLetter; } }\n\
         function main(): boolean { let lower: string = \"hello\"; let upper: string = \"WORLD\"; if (!lower.isLowerCase()) { return false; } return upper.isUpperCase(); }",
    )
    .expect("compile String case predicates");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn string_to_int_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { toInt } from \"zun:core\";\n\
         class String { extern toInt(): int; }\n\
         function main(): int { let value: string = \" -42 \"; return value.toInt(); }",
    )
    .expect("compile String toInt");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Int(value, _) if value == -42));
}

#[test]
fn string_to_float_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { toFloat } from \"zun:core\";\n\
         class String { extern toFloat(): number; }\n\
         function main(): number { let value: string = \" 3.5 \"; return value.toFloat(); }",
    )
    .expect("compile String toFloat");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Float(value, _) if value == 3.5));
}

#[test]
fn string_to_boolean_uses_interpreter_fallback() {
    let module = zun_compiler::compile(
        "import { toBoolean } from \"zun:core\";\n\
         class String { extern toBoolean(): boolean; }\n\
         function main(): boolean { let value: string = \" true \"; return value.toBoolean(); }",
    )
    .expect("compile String toBoolean");
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds with String fallback");
    assert_tier0_or_jit_equivalent(&jit, &module, entry, "String methods must remain Tier 0");
    assert!(matches!(interp_entry(&module), Value::Bool(true)));
}

#[test]
fn typed_string_conversions_use_native_lowering_when_receiver_is_string() {
    let module = zun_compiler::compile(
        "import { toInt, toFloat, toBoolean } from \"zun:core\";\n\
         class String { extern toInt(): int; extern toFloat(): number; extern toBoolean(): boolean; }\n\
         function convertInt(value: string): int { return value.toInt(); }\n\
         function convertFloat(value: string): number { return value.toFloat(); }\n\
         function convertBoolean(value: string): boolean { return value.toBoolean(); }\n\
         function main(): int { return 0; }",
    )
    .expect("compile typed String conversions");
    let jit = zun_codegen::Jit::compile(&module).expect("jit builds String conversions");
    for name in ["convertInt", "convertFloat", "convertBoolean"] {
        let rid = module
            .tables
            .method_defs
            .iter()
            .position(|method| module.strings.get(method.name) == name)
            .map(|index| index as u32 + 1)
            .expect("conversion method");
        assert!(jit.is_compiled(rid), "{name} should use native lowering");
    }
    let convert_int = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "convertInt")
        .map(|index| index as u32 + 1)
        .expect("integer conversion method");
    let mut heap = zun_gc::Heap::new();
    let value = heap.intern_string(std::rc::Rc::from(" -42 "));
    assert_eq!(
        jit.call_packed_with_heap(convert_int, &[value as u64], &mut heap)
            .unwrap(),
        (-42i64) as u64
    );
    let convert_float = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "convertFloat")
        .map(|index| index as u32 + 1)
        .expect("float conversion method");
    assert_eq!(
        f64::from_bits(
            jit.call_packed_with_heap(convert_float, &[value as u64], &mut heap)
                .unwrap()
        ),
        -42.0
    );
    let truth = heap.intern_string(std::rc::Rc::from(" true "));
    let convert_boolean = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "convertBoolean")
        .map(|index| index as u32 + 1)
        .expect("boolean conversion method");
    assert_eq!(
        jit.call_packed_with_heap(convert_boolean, &[truth as u64], &mut heap)
            .unwrap(),
        1
    );
}

// ---------------------------------------------------------------------------
// Tier 0 / Tier 1 equivalence for the string thunks that share their semantics
// with `zun_core::string_ops`. An entry point with string literals is not
// JIT-eligible, so the strings enter as parameters of a `do*` method that is
// compiled natively and compared with the interpreter result.
// ---------------------------------------------------------------------------

const STRING_SRC: &str = "import { replace, padStart, padEnd, indexOf, lastIndexOf, count, substring, repeat, includes, startsWith, endsWith } from \"zun:core\";\n\
     class String {\n\
       extern replace(needle: string, replacement: string): string;\n\
       extern includes(needle: string): boolean;\n\
       extern startsWith(prefix: string): boolean;\n\
       extern endsWith(suffix: string): boolean;\n\
       extern padStart(target: u64, fill: string): string;\n\
       extern padEnd(target: u64, fill: string): string;\n\
       extern indexOf(needle: string): int;\n\
       extern lastIndexOf(needle: string): int;\n\
       extern count(needle: string): int;\n\
       extern substring(start: u64, end: u64): string;\n\
       extern repeat(count: u64): string;\n\
     }\n\
     function doReplace(value: string, needle: string, text: string): string { return value.replace(needle, text); }\n\
     function doHotReplace(value: string, needle: string, text: string): string { let out: string = value; let i: int = 0; while (i < 200) { out = value.replace(needle, text); i = i + 1; } return out; }\n\
     function doHotSearch(value: string, needle: string): int { let total: int = 0; let i: int = 0; while (i < 200) { if (value.includes(needle)) { total = total + 1; } if (value.startsWith(needle)) { total = total + 1000; } if (value.endsWith(needle)) { total = total + 1000000; } i = i + 1; } return total; }\n\
     function doPadStart(value: string, target: u64, fill: string): string { return value.padStart(target, fill); }\n\
     function doPadEnd(value: string, target: u64, fill: string): string { return value.padEnd(target, fill); }\n\
     function doIndexOf(value: string, needle: string): int { return value.indexOf(needle); }\n\
     function doLastIndexOf(value: string, needle: string): int { return value.lastIndexOf(needle); }\n\
     function doCount(value: string, needle: string): int { return value.count(needle); }\n\
     function doSubstring(value: string, start: u64, end: u64): string { return value.substring(start, end); }\n\
     function doRepeat(value: string, count: u64): string { return value.repeat(count); }\n\
     function main(): int { return 0; }";

fn check(method: &str, args: &[CallArg], ret: CallRet) {
    assert_string_call_equivalent(STRING_SRC, method, args, ret);
}

#[test]
fn replace_expands_substitution_patterns() {
    use CallArg::Str;
    // `$&` inserts the match, `$$` is a literal dollar, `` $` `` / `$'` insert context.
    check("doReplace", &[Str("abc"), Str("b"), Str("[$&]")], CallRet::Str);
    check("doReplace", &[Str("abc"), Str("b"), Str("$$")], CallRet::Str);
    check("doReplace", &[Str("abc"), Str("b"), Str("<$`|$'>")], CallRet::Str);
    // No match, empty needle, and a plain replacement.
    check("doReplace", &[Str("abc"), Str("z"), Str("[$&]")], CallRet::Str);
    check("doReplace", &[Str("abc"), Str(""), Str("[$&]")], CallRet::Str);
    check("doReplace", &[Str("zun vm"), Str("vm"), Str("runtime")], CallRet::Str);
}

#[test]
fn pad_empty_fill_returns_receiver_and_truncates_fill() {
    use CallArg::{Str, U64};
    for method in ["doPadStart", "doPadEnd"] {
        check(method, &[Str("abc"), U64(6), Str("")], CallRet::Str);
        check(method, &[Str("abc"), U64(2), Str("")], CallRet::Str);
        check(method, &[Str("abc"), U64(7), Str("xyz12")], CallRet::Str);
        check(method, &[Str("abc"), U64(2), Str("x")], CallRet::Str);
        check(method, &[Str("abc"), U64(3), Str("x")], CallRet::Str);
        check(method, &[Str("abc"), U64(5), Str("0")], CallRet::Str);
        check(method, &[Str("\u{1F600}"), U64(4), Str("ab")], CallRet::Str);
    }
}

#[test]
fn repeat_stays_tier0_because_a_thunk_cannot_throw_range_error() {
    use CallArg::{Str, U64};
    let module = compile(STRING_SRC);
    let rid = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "doRepeat")
        .expect("doRepeat") as u32
        + 1;
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    assert!(
        !jit.is_compiled(rid),
        "`repeat` must stay Tier 0: its RangeError cannot be raised from a thunk"
    );
    // Tier 0 results for count 0, 1 and a count past REPEAT_MAX.
    assert_eq!(
        interp_call(&module, "doRepeat", &[Str("ab"), U64(0)], CallRet::Str),
        Ok(CallOut::Str(String::new()))
    );
    assert_eq!(
        interp_call(&module, "doRepeat", &[Str("ab"), U64(1)], CallRet::Str),
        Ok(CallOut::Str("ab".to_string()))
    );
    let error = interp_call(
        &module,
        "doRepeat",
        &[Str("ab"), U64(1 << 40)],
        CallRet::Str,
    )
    .expect_err("an over-long repeat must throw");
    assert!(error.contains("RangeError"), "{error}");
}

#[test]
fn index_of_last_index_of_and_count_edge_needles() {
    use CallArg::Str;
    for (value, needle) in [
        ("abcabc", "zz"),
        ("abcabc", ""),
        ("abcabc", "bc"),
        ("abc", "abcabc"),
        ("", ""),
        ("", "a"),
        ("aaaaa", "aa"),
        ("\u{1F600}zun", "zun"),
    ] {
        check("doIndexOf", &[Str(value), Str(needle)], CallRet::Int);
        check("doLastIndexOf", &[Str(value), Str(needle)], CallRet::Int);
        check("doCount", &[Str(value), Str(needle)], CallRet::Int);
    }
}

#[test]
fn substring_swapped_and_out_of_range_arguments() {
    use CallArg::{Str, U64};
    check("doSubstring", &[Str("abcdef"), U64(4), U64(1)], CallRet::Str);
    check("doSubstring", &[Str("abcdef"), U64(1), U64(4)], CallRet::Str);
    check("doSubstring", &[Str("abcdef"), U64(4), U64(99)], CallRet::Str);
    check("doSubstring", &[Str("abcdef"), U64(99), U64(2)], CallRet::Str);
    check("doSubstring", &[Str("abcdef"), U64(99), U64(99)], CallRet::Str);
    check("doSubstring", &[Str("abcdef"), U64(3), U64(3)], CallRet::Str);
    check("doSubstring", &[Str("\u{1F600}zun"), U64(2), U64(5)], CallRet::Str);
}

#[test]
fn hot_search_and_replace_see_the_halves_of_a_pair() {
    use CallArg::Str;
    let module = compile(STRING_SRC);
    let paired = "a\u{1F600}b";
    let hi = zun_core::wtf16::from_units(&[0xD83D]);
    let lo = zun_core::wtf16::from_units(&[0xDE00]);
    let head = format!("a{hi}");
    let tail = format!("{lo}b");
    for (value, needle, expected) in [
        (paired, hi.as_str(), 200),
        (paired, lo.as_str(), 200),
        (paired, head.as_str(), 200_200),
        (paired, tail.as_str(), 200_000_200),
        ("\u{1F600}", hi.as_str(), 200_200),
        ("\u{1F600}", lo.as_str(), 200_000_200),
        ("abc", "d", 0),
    ] {
        let args = [Str(value), Str(needle)];
        check("doHotSearch", &args, CallRet::Int);
        assert_eq!(
            interp_call(&module, "doHotSearch", &args, CallRet::Int),
            Ok(CallOut::Int(expected)),
            "{value:?} {needle:?}"
        );
    }
    for needle in [hi.as_str(), lo.as_str()] {
        check(
            "doHotReplace",
            &[Str(paired), Str(needle), Str("[$&]")],
            CallRet::Str,
        );
    }
    assert_eq!(
        interp_call(
            &module,
            "doHotReplace",
            &[Str(paired), Str(&hi), Str("X")],
            CallRet::Str
        ),
        Ok(CallOut::Str(zun_core::wtf16::from_units(&[
            0x61, 0x58, 0xDE00, 0x62
        ])))
    );
}
