//! The builtin-descriptor table: maps a native builtin name to the imported
//! JIT helper that lowers it, its arity, its argument machine type, and its
//! result kind/type. This is pure data lifted verbatim out of the `CallBuiltin`
//! arm of `translate/mod.rs` (each former multi-line tuple arm collapsed to one
//! line, no values changed).
//!
//! It is NOT an opcode table and NOT a second source of opcode knowledge: it
//! reads the `zun_natives::by_id` name the dispatcher already resolved. There is
//! one logical lookup, [`builtin_desc`]; it is split into two category helpers
//! only to keep this file within the line budget.

use super::*;

/// `(symbol, arity, argument machine type, result kind, result machine type)`.
pub(crate) type BuiltinDesc = (&'static str, usize, Type, JitKind, Type);

/// Resolve a builtin name to its descriptor, or `None` for an unsupported one.
pub(crate) fn builtin_desc(name: Option<&str>) -> Option<BuiltinDesc> {
    builtin_desc_scalar(name).or_else(|| builtin_desc_binary(name))
}

/// String, date, math, number, and Map/Set descriptors.
fn builtin_desc_scalar(name: Option<&str>) -> Option<BuiltinDesc> {
    Some(match name {
        Some("length") => (
            "zun_jit_string_length",
            1,
            types::I64,
            JitKind::Num(NumKind::U64),
            types::I64,
        ),
        Some("contains") | Some("includes") => (
            "zun_jit_string_contains",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("charCodeAt") => (
            "zun_jit_string_char_code_at",
            2,
            types::I64,
            JitKind::Num(NumKind::U32),
            types::I32,
        ),
        Some("charCodeAtNum") => (
            "zun_jit_string_char_code_at_num",
            2,
            types::I64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("startsWith") => (
            "zun_jit_string_starts_with",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("endsWith") => (
            "zun_jit_string_ends_with",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("indexOf") => (
            "zun_jit_string_index_of",
            2,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("lastIndexOf") => (
            "zun_jit_string_last_index_of",
            2,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("count") => (
            "zun_jit_string_count",
            2,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("compare") => (
            "zun_jit_string_compare",
            2,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("concat") => (
            "zun_jit_string_concat",
            2,
            types::I64,
            JitKind::String,
            types::I64,
        ),
        Some("substring") => (
            "zun_jit_string_substring",
            3,
            types::I64,
            JitKind::String,
            types::I64,
        ),
        Some("trim") => (
            "zun_jit_string_trim",
            1,
            types::I64,
            JitKind::String,
            types::I64,
        ),
        Some("trimStart") => (
            "zun_jit_string_trim_start",
            1,
            types::I64,
            JitKind::String,
            types::I64,
        ),
        Some("trimEnd") => (
            "zun_jit_string_trim_end",
            1,
            types::I64,
            JitKind::String,
            types::I64,
        ),
        Some("toLowerCase") => (
            "zun_jit_string_to_lower_case",
            1,
            types::I64,
            JitKind::String,
            types::I64,
        ),
        Some("toUpperCase") => (
            "zun_jit_string_to_upper_case",
            1,
            types::I64,
            JitKind::String,
            types::I64,
        ),
        Some("reverse") => (
            "zun_jit_string_reverse",
            1,
            types::I64,
            JitKind::String,
            types::I64,
        ),
        Some("padStart") => (
            "zun_jit_string_pad_start",
            3,
            types::I64,
            JitKind::String,
            types::I64,
        ),
        Some("padEnd") => (
            "zun_jit_string_pad_end",
            3,
            types::I64,
            JitKind::String,
            types::I64,
        ),
        Some("replace") => (
            "zun_jit_string_replace",
            3,
            types::I64,
            JitKind::String,
            types::I64,
        ),
        Some("toInt") => (
            "zun_jit_string_to_int",
            1,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("toFloat") => (
            "zun_jit_string_to_float",
            1,
            types::I64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("toBoolean") => (
            "zun_jit_string_to_boolean",
            1,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("isValid") => (
            "zun_jit_date_is_valid",
            1,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("year") => (
            "zun_jit_date_year",
            1,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("month") => (
            "zun_jit_date_month",
            1,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("day") => (
            "zun_jit_date_day",
            1,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("hour") => (
            "zun_jit_date_hour",
            1,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("minute") => (
            "zun_jit_date_minute",
            1,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("second") => (
            "zun_jit_date_second",
            1,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("millisecond") => (
            "zun_jit_date_millisecond",
            1,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("weekday") => (
            "zun_jit_date_weekday",
            1,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("dayOfYear") => (
            "zun_jit_date_day_of_year",
            1,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("abs") => (
            "zun_jit_math_abs",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("signNumber") => (
            "zun_jit_math_sign",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("sqrt" | "sqrtNumber") => (
            "zun_jit_math_sqrt",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("cbrtNumber") => (
            "zun_jit_math_cbrt",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("floor" | "floorNumber") => (
            "zun_jit_math_floor",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("ceil" | "ceilNumber") => (
            "zun_jit_math_ceil",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("round" | "roundNumber") => (
            "zun_jit_math_round",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("truncNumber") => (
            "zun_jit_math_trunc",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("sinNumber") => (
            "zun_jit_math_sin",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("cosNumber") => (
            "zun_jit_math_cos",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("expNumber") => (
            "zun_jit_math_exp",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("logNumber") => (
            "zun_jit_math_log",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("log10Number") => (
            "zun_jit_math_log10",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("log2Number") => (
            "zun_jit_math_log2",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("expm1Number") => (
            "zun_jit_math_expm1",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("log1pNumber") => (
            "zun_jit_math_log1p",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("sinhNumber") => (
            "zun_jit_math_sinh",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("coshNumber") => (
            "zun_jit_math_cosh",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("tanhNumber") => (
            "zun_jit_math_tanh",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("asinhNumber") => (
            "zun_jit_math_asinh",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("acoshNumber") => (
            "zun_jit_math_acosh",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("atanhNumber") => (
            "zun_jit_math_atanh",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("tanNumber") => (
            "zun_jit_math_tan",
            1,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("min" | "minNumber") => (
            "zun_jit_math_min",
            2,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("max" | "maxNumber") => (
            "zun_jit_math_max",
            2,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("powNumber") => (
            "zun_jit_math_pow",
            2,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("atan2Number") => (
            "zun_jit_math_atan2",
            2,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("hypotNumber") => (
            "zun_jit_math_hypot",
            2,
            types::F64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("isFinite") => (
            "zun_jit_number_is_finite",
            1,
            types::F64,
            JitKind::Bool,
            types::I32,
        ),
        Some("isNaN") => (
            "zun_jit_number_is_nan",
            1,
            types::F64,
            JitKind::Bool,
            types::I32,
        ),
        Some("isNegativeZero") => (
            "zun_jit_number_is_negative_zero",
            1,
            types::F64,
            JitKind::Bool,
            types::I32,
        ),
        Some("isSafeInteger") => (
            "zun_jit_number_is_safe_integer",
            1,
            types::F64,
            JitKind::Bool,
            types::I32,
        ),
        Some("mapSize") => (
            "zun_jit_map_size",
            1,
            types::I64,
            JitKind::Num(NumKind::U64),
            types::I64,
        ),
        Some("mapNew") => (
            "zun_jit_map_new",
            0,
            types::I64,
            JitKind::Object,
            types::I64,
        ),
        Some("mapValues") => (
            "zun_jit_map_values",
            1,
            types::I64,
            JitKind::Array,
            types::I64,
        ),
        Some("mapKeys") => (
            "zun_jit_map_keys",
            1,
            types::I64,
            JitKind::Array,
            types::I64,
        ),
        Some("mapEntries") => (
            "zun_jit_map_entries",
            1,
            types::I64,
            JitKind::Array,
            types::I64,
        ),
        Some("setValues") => (
            "zun_jit_set_values",
            1,
            types::I64,
            JitKind::Array,
            types::I64,
        ),
        Some("setEntries") => (
            "zun_jit_set_entries",
            1,
            types::I64,
            JitKind::Array,
            types::I64,
        ),
        Some("setSize") => (
            "zun_jit_set_size",
            1,
            types::I64,
            JitKind::Num(NumKind::U64),
            types::I64,
        ),
        Some("setNew") => (
            "zun_jit_set_new",
            0,
            types::I64,
            JitKind::Object,
            types::I64,
        ),
        Some("mapHasF64") => (
            "zun_jit_map_has_f64",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("setHasF64") => (
            "zun_jit_set_has_f64",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("setAddF64") => (
            "zun_jit_set_add_f64",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("mapDeleteF64") => (
            "zun_jit_map_delete_f64",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("setDeleteF64") => (
            "zun_jit_set_delete_f64",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("mapSetF64") => (
            "zun_jit_map_set_f64",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("mapGetF64Or") => (
            "zun_jit_map_get_f64_or",
            3,
            types::I64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("mapHasI64") => (
            "zun_jit_map_has_i64",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("setHasI64") => (
            "zun_jit_set_has_i64",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("mapHasI32") => (
            "zun_jit_map_has_i32",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("setHasI32") => (
            "zun_jit_set_has_i32",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("setAddI64") => (
            "zun_jit_set_add_i64",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("setAddI32") => (
            "zun_jit_set_add_i32",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("mapDeleteI32") => (
            "zun_jit_map_delete_i32",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("setDeleteI32") => (
            "zun_jit_set_delete_i32",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("mapDeleteI64") => (
            "zun_jit_map_delete_i64",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("setDeleteI64") => (
            "zun_jit_set_delete_i64",
            2,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("mapSetI64") => (
            "zun_jit_map_set_i64",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("mapSetI32") => (
            "zun_jit_map_set_i32",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("mapGetI64Or") => (
            "zun_jit_map_get_i64_or",
            3,
            types::I64,
            JitKind::Num(NumKind::I64),
            types::I64,
        ),
        Some("mapGetI32Or") => (
            "zun_jit_map_get_i32_or",
            3,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        _ => return None,
    })
}

/// Buffer, DataView, and typed-array descriptors.
fn builtin_desc_binary(name: Option<&str>) -> Option<BuiltinDesc> {
    Some(match name {
        Some("bufferLength") => (
            "zun_jit_buffer_length",
            1,
            types::I64,
            JitKind::Num(NumKind::U64),
            types::I64,
        ),
        Some("dataViewLength") => (
            "zun_jit_data_view_length",
            1,
            types::I64,
            JitKind::Num(NumKind::U64),
            types::I64,
        ),
        Some("dataViewByteLength") => (
            "zun_jit_data_view_byte_length",
            1,
            types::I64,
            JitKind::Num(NumKind::U64),
            types::I64,
        ),
        Some("u8ArrayLength")
        | Some("u16ArrayLength")
        | Some("u32ArrayLength")
        | Some("f64ArrayLength") => (
            "zun_jit_typed_array_length",
            1,
            types::I64,
            JitKind::Num(NumKind::U64),
            types::I64,
        ),
        Some("u8ArrayByteLength")
        | Some("u16ArrayByteLength")
        | Some("u32ArrayByteLength")
        | Some("f64ArrayByteLength") => (
            "zun_jit_typed_array_byte_length",
            1,
            types::I64,
            JitKind::Num(NumKind::U64),
            types::I64,
        ),
        Some("bufferGetU8") => (
            "zun_jit_buffer_get_u8",
            2,
            types::I64,
            JitKind::Num(NumKind::U8),
            types::I8,
        ),
        Some("bufferReadU32") => (
            "zun_jit_buffer_read_u32",
            2,
            types::I64,
            JitKind::Num(NumKind::U32),
            types::I32,
        ),
        Some("bufferReadF64") => (
            "zun_jit_buffer_read_f64",
            2,
            types::I64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("bufferSetU8") => (
            "zun_jit_buffer_set_u8",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("bufferWriteU32") => (
            "zun_jit_buffer_write_u32",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("bufferWriteF64") => (
            "zun_jit_buffer_write_f64",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("dataViewGetU32") => (
            "zun_jit_data_view_get_u32",
            3,
            types::I64,
            JitKind::Num(NumKind::U32),
            types::I32,
        ),
        Some("dataViewGetU16") => (
            "zun_jit_data_view_get_u16",
            3,
            types::I64,
            JitKind::Num(NumKind::U16),
            types::I16,
        ),
        Some("dataViewGetF64") => (
            "zun_jit_data_view_get_f64",
            3,
            types::I64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("dataViewSetU32") => (
            "zun_jit_data_view_set_u32",
            4,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("dataViewSetU16") => (
            "zun_jit_data_view_set_u16",
            4,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("dataViewSetF64") => (
            "zun_jit_data_view_set_f64",
            4,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("dataViewGetInt8") => (
            "zun_jit_data_view_get_i8",
            2,
            types::I64,
            JitKind::Num(NumKind::I8),
            types::I8,
        ),
        Some("dataViewGetUint8") => (
            "zun_jit_data_view_get_u8",
            2,
            types::I64,
            JitKind::Num(NumKind::U8),
            types::I8,
        ),
        Some("dataViewGetInt16") => (
            "zun_jit_data_view_get_i16",
            3,
            types::I64,
            JitKind::Num(NumKind::I16),
            types::I16,
        ),
        Some("dataViewGetInt32") => (
            "zun_jit_data_view_get_i32",
            3,
            types::I64,
            JitKind::Num(NumKind::I32),
            types::I32,
        ),
        Some("dataViewGetFloat32") => (
            "zun_jit_data_view_get_f32",
            3,
            types::I64,
            JitKind::Num(NumKind::F32),
            types::F32,
        ),
        Some("dataViewSetInt8") => (
            "zun_jit_data_view_set_i8",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("dataViewSetUint8") => (
            "zun_jit_data_view_set_u8",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("dataViewSetInt16") => (
            "zun_jit_data_view_set_i16",
            4,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("dataViewSetInt32") => (
            "zun_jit_data_view_set_i32",
            4,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("dataViewSetFloat32") => (
            "zun_jit_data_view_set_f32",
            4,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("u8ArrayGet") => (
            "zun_jit_u8_array_get",
            2,
            types::I64,
            JitKind::Num(NumKind::U8),
            types::I8,
        ),
        Some("u8ArraySet") => (
            "zun_jit_u8_array_set",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("u16ArrayGet") => (
            "zun_jit_u16_array_get",
            2,
            types::I64,
            JitKind::Num(NumKind::U16),
            types::I16,
        ),
        Some("u16ArraySet") => (
            "zun_jit_u16_array_set",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("u32ArrayGet") => (
            "zun_jit_u32_array_get",
            2,
            types::I64,
            JitKind::Num(NumKind::U32),
            types::I32,
        ),
        Some("u32ArraySet") => (
            "zun_jit_u32_array_set",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        Some("f64ArrayGet") => (
            "zun_jit_f64_array_get",
            2,
            types::I64,
            JitKind::Num(NumKind::F64),
            types::F64,
        ),
        Some("f64ArraySet") => (
            "zun_jit_f64_array_set",
            3,
            types::I64,
            JitKind::Bool,
            types::I32,
        ),
        _ => return None,
    })
}

/// The builtins `op_call_builtin` lowers by hand rather than through a
/// [`builtin_desc`] row.
pub(crate) const HAND_LOWERED_BUILTINS: &[&str] = &[
    "mapClear",
    "setClear",
    "mapGet",
    "arrayIteratorNew",
    "arrayIteratorDone",
    "arrayIteratorNext",
];

/// Generates [`TYPED_ARRAY_GET_ANY`] from the typed-element master table, so a
/// kind cannot have a `<kind>ArrayGetAny` native without a lowering here.
macro_rules! typed_array_get_any_names {
    ($({
        variant: $variant:ident, repr: $repr:ty, arg: $arg:ty, width: $width:expr,
        js: $js:literal, native: $native:literal,
        elem_ty: $elem_ty:literal, arg_ty: $arg_ty:literal,
        view_ty: $view_ty:ident, elem_native: $elem_native:ident,
        arg_native: $arg_native:ident,
        encode: $encode:path,
        read: $read:ident, write: $write:ident,
        get: $get:ident, set: $set:ident
    }),+ $(,)?) => {
        /// The typed-array element reads that answer an `any` (`undefined`
        /// outside the view). `op_call_builtin` lowers them by hand through the
        /// carrier thunk `zun_jit_typed_array_get_any`.
        pub(crate) const TYPED_ARRAY_GET_ANY: &[&str] = &[$(concat!($native, "GetAny")),+];
    };
}

zun_core::typed_element_table!(typed_array_get_any_names);

/// `numberToIndex(x)`: a `number` as an element index, `NaN` being out of range. Lowered
/// inline by `op_call_builtin` as `select(x is NaN, u64::MAX, fcvt_to_sint_sat(x))`, the
/// same function as `zun_core::number_to_index`.
pub(crate) const NUMBER_TO_INDEX: &str = "numberToIndex";

/// Whether `op_call_builtin` lowers `name` by hand rather than through a
/// [`builtin_desc`] row or the generic bridge.
pub(crate) fn is_hand_lowered(name: &str) -> bool {
    HAND_LOWERED_BUILTINS.contains(&name)
        || TYPED_ARRAY_GET_ANY.contains(&name)
        || name == NUMBER_TO_INDEX
}

/// Whether `name` has a specialised lowering: a typed helper call with a typed
/// result. Every other builtin goes through the generic bridge
/// (`translate::builtin_bridge`), whose result is an `any`.
///
/// The one definition eligibility and the translator share: a builtin is
/// specialised exactly when `op_call_builtin` finds it before the fallback.
pub(crate) fn has_specialised_lowering(name: &str) -> bool {
    builtin_desc(Some(name)).is_some() || is_hand_lowered(name)
}

/// Whether the generic bridge can carry the builtin `id`. A native that takes a
/// callback cannot be bridged: `box.any` refuses a function value (it has no
/// `Any` representation), and the callback is usually built in the loop by
/// `MakeClosure`, which is not lowered, so such a call stays on Tier 0. A native
/// declares a callback parameter as `NativeTy::Function`; the `dynamicCallN`
/// family declares its arguments `Opaque` but forwards them to a member that may
/// be a callable, so it is named here.
pub(crate) fn is_bridgeable_builtin(id: u32) -> bool {
    let Some(native) = zun_natives::by_id(id) else {
        return false;
    };
    !native.name.starts_with("dynamicCall")
        && !native.params.contains(&zun_natives::NativeTy::Function)
}
