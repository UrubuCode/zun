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
        // `Math.random()`: the one descriptor row of arity 0. Without it the call
        // reached Tier 1 only through the generic bridge, whose result is an `any`
        // whatever the native declares, so `a += Math.random()` refused its loop.
        // The declared argument type is unused at arity 0.
        Some("randomNumber") => (
            "zun_jit_math_random",
            0,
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
            // The element as a `number`, not as a `u8`: the thunk answers an
            // out-of-range read with `NaN`, the only value in range of the
            // result that Tier 0's `undefined` also becomes. See
            // `thunks::buffers::zun_jit_u8_array_get`.
            JitKind::Num(NumKind::F64),
            types::F64,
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
            JitKind::Num(NumKind::F64),
            types::F64,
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
            JitKind::Num(NumKind::F64),
            types::F64,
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

/// Declares the hand-written lowerings: the builtins `op_call_builtin` emits
/// itself rather than through a [`builtin_desc`] row or the generic bridge.
///
/// One row per builtin, and the name is written once. From it come the
/// [`HandLowering`] shape, the name list the invariant test walks, and the
/// `name -> shape` lookup that both the translator's dispatch and every
/// eligibility check keyed on one of these builtins read. Those checks used to
/// spell the names again, four times over: a renamed native would have stopped
/// matching in one place and gone on matching in another, with no diagnostic.
///
/// The shape is **not** the builtin's effects (those are declared on the native,
/// `zun_natives::Effects`). It answers "which lowering does `op_call_builtin`
/// emit for this builtin", which is what the eligibility checks need to know.
macro_rules! declare_hand_lowerings {
    ($($name:literal => $variant:ident),+ $(,)?) => {
        /// The shape of a builtin's hand-written lowering. Two shapes are not
        /// named per builtin because they cover a whole family generated from
        /// the typed-element master table.
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub(crate) enum HandLowering {
            $($variant,)+
            /// `<kind>ArrayGetAny`: an element as an `any`, `undefined` outside
            /// the view.
            TypedArrayGetAny,
            /// `numberToIndex`, lowered inline.
            NumberToIndex,
        }

        /// The individually-named hand-lowered builtins, for the invariant test
        /// that every one of them is a registered native.
        pub(crate) const HAND_LOWERED_BUILTINS: &[&str] = &[$($name),+];

        /// The lowering shape `op_call_builtin` emits for `name`, or `None` when
        /// it is not hand-lowered.
        pub(crate) fn hand_lowering(name: &str) -> Option<HandLowering> {
            Some(match name {
                $($name => HandLowering::$variant,)+
                NUMBER_TO_INDEX => HandLowering::NumberToIndex,
                _ if TYPED_ARRAY_GET_ANY.contains(&name) => HandLowering::TypedArrayGetAny,
                _ => return None,
            })
        }
    };
}

declare_hand_lowerings! {
    "mapClear" => MapClear,
    "setClear" => SetClear,
    "mapGet" => MapGet,
    "arrayIteratorNew" => ArrayIteratorNew,
    "arrayIteratorDone" => ArrayIteratorDone,
    "arrayIteratorNext" => ArrayIteratorNext,
    "numberCoerceStrict" => NumberCoerceStrict,
    "looseEquals" => LooseEquals,
}

/// The lowering shape of the builtin a `CallBuiltin` names, or `None` when it has
/// none. The one way to ask that question from an id.
pub(crate) fn hand_lowering_of(id: u32) -> Option<HandLowering> {
    hand_lowering(zun_natives::by_id(id)?.name)
}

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

        /// Every typed `<kind>ArrayGet` with the element type the native
        /// declares, generated from the same master table so a new kind cannot
        /// escape [`integer_element_read_as_number`].
        const TYPED_ARRAY_GET: &[(&str, zun_natives::NativeTy)] =
            &[$((concat!($native, "Get"), zun_natives::NativeTy::$elem_native)),+];
    };
}

zun_core::typed_element_table!(typed_array_get_any_names);

/// Whether `name` is a typed-array element read whose specialised lowering
/// yields a `number` where the native declares an **integer** element.
///
/// Those rows answer a read outside the view with `NaN`: no value of the element
/// type can stand for Tier 0's `undefined`, and the sentinel they used to answer
/// with (`-1` reinterpreted as the element type, so `255`/`65535`/`4294967295`)
/// is an ordinary element value and, as an index, a valid one. `NaN` agrees with
/// Tier 0 only once the `conv f64` the checker emits after the read has run, so
/// eligibility admits exactly that shape
/// (`eligible::typed_element_get_rejection`). Derived from the master table and
/// the row's own result kind — there is no name list here.
///
/// `f64ArrayGet` is deliberately *not* one of these. Its element already is a
/// `number`, so the checker emits no `conv`, and the rule would refuse every
/// `Float64Array` read instead of narrowing one. It answers a miss with `NaN`
/// where Tier 0 answers `undefined`, which is a divergence of its own — a
/// visibly wrong value rather than a plausible one, and one that needs a bounds
/// guard with a deopt exit, not this rule.
pub(crate) fn integer_element_read_as_number(name: &str) -> bool {
    use zun_natives::NativeTy;
    let declared_integer = TYPED_ARRAY_GET.iter().any(|&(get, element)| {
        get == name
            && matches!(
                element,
                NativeTy::I8
                    | NativeTy::I16
                    | NativeTy::I32
                    | NativeTy::I64
                    | NativeTy::U8
                    | NativeTy::U16
                    | NativeTy::U32
                    | NativeTy::U64
            )
    });
    declared_integer
        && matches!(
            builtin_desc(Some(name)),
            Some((_, _, _, JitKind::Num(NumKind::F64), _))
        )
}

/// `numberToIndex(x)`: a `number` as an element index, `NaN` being out of range. Lowered
/// inline by `op_call_builtin` as `select(x is NaN, u64::MAX, fcvt_to_sint_sat(x))`, the
/// same function as `zun_core::number_to_index`.
pub(crate) const NUMBER_TO_INDEX: &str = "numberToIndex";

/// Whether `op_call_builtin` lowers `name` by hand rather than through a
/// [`builtin_desc`] row or the generic bridge.
pub(crate) fn is_hand_lowered(name: &str) -> bool {
    hand_lowering(name).is_some()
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
