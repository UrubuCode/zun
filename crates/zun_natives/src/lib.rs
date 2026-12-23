//! Native modules — the runtime-implemented part of the standard library
//! (the `io`, `time`, … namespaces of `zun:core`), the analogue of .NET
//! InternalCall bodies and Rust's `std::sys`. Distinct from FFI/P-Invoke, which
//! calls *external* native libraries (PLAN.md §3.4).
//!
//! Each module lives in its own directory and is **self-contained**: its
//! signatures *and* implementations sit together, as a list of [`NativeFn`]s.
//! Modules speak in **neutral value types** ([`NativeArg`]/[`NativeValue`]) so
//! this crate depends on no other Zun crate — the compiler can read signatures
//! without pulling in the heap or the interpreter.
//!
//! **Dispatch ids are positions, not hand-written numbers.** A function's id is
//! its index in the flattened registry ([`MODULES`] in order). Appending a
//! function keeps every existing id stable; nothing is numbered by hand, so ids
//! can never collide. Extension modules such as `zun_node` will be organized
//! the same way.

/// Defines a stub [`Imp`] named `$name` that always fails with `$message`.
///
/// Used by modules whose intrinsics are serviced by the interpreter on the
/// managed floor (they need its heap, scheduler or re-entry), so the native-table
/// entry only fixes the signature and dispatch id. A macro rather than a function
/// because [`Imp`] is a plain `fn` pointer: a function returning a closure would
/// need a capture for the message, and a capture-free `fn` item cannot carry a
/// per-subsystem message. The macro stamps out one `fn` item per call site.
/// Defined before the `mod` declarations so it is in textual scope for them.
macro_rules! unavailable_stub {
    ($name:ident, $message:expr) => {
        fn $name(
            _: &[$crate::NativeArg],
            _: &mut dyn $crate::Sink,
        ) -> Result<$crate::NativeValue, $crate::NativeError> {
            Err($crate::NativeError($message.into()))
        }
    };
}

mod array_ext;
pub use array_ext::array_null_receiver_message;
mod compression;
mod array_methods;
pub use array_methods::{array_method, ArrayHandling, ArrayMethod};
mod boolean;
mod buffer;
mod collection_methods;
pub use collection_methods::{
    map_method, set_method, set_operation, CollectionHandling, CollectionMethod, SetOp,
    SET_OP_BOOL_HELPER, SET_OP_SET_HELPER,
};
mod brand;
mod host_hooks;
mod class_shape;
mod shared_buffer;
mod typed_array_any;
mod codegen;
mod collections;
mod managed_methods;
pub use managed_methods::{managed_method, ManagedMethod, ManagedTy};
mod node_buffer;
pub use collections::USER_CLASS_FLAG;

/// Built-ins whose subclasses are *native-backed*: `class X extends <Name>`
/// derives from the prelude carrier root `__Builtin<Name>`, and an instance of
/// `X` is the native value itself (a real array, buffer, typed array or RegExp)
/// carrying `X.prototype`, not a forwarding wrapper. One list, shared by the
/// checker (which makes `this` dynamic in such a class) and the interpreter
/// (which must not treat these roots as wrappers).
pub const NATIVE_CARRIER_BASES: &[&str] = &[
    "Array",
    "ArrayBuffer",
    "Int8Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "Int16Array",
    "Uint16Array",
    "Int32Array",
    "Uint32Array",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "BigInt64Array",
    "BigUint64Array",
    "RegExp",
];
mod date;
mod date_f64;
mod error;
mod host;
mod io;
mod math;
pub use string::{collate, locale_case};
pub use math::to_int32;
pub use math::{apply_math, js_max, js_min, js_random, js_round};
mod net;
mod new_target;
mod number;
pub use number::{js_to_exponential, js_to_fixed, js_to_precision, js_to_radix_string};
mod string;
pub use string::normalize_form as string_normalize_form;
mod string_html;
pub use string_html::{create_html, string_html_method, STRING_HTML_METHODS};
mod promise;
mod math_late;
mod object_ext;
mod realm_define;
pub use realm_define::{namespace_class_tag, NAMESPACE_CLASSES};
mod view_members;
pub use node_buffer::buffer_encoding_alias;
pub use view_members::{node_buffer_accessor_native, view_member, ViewArg, ViewMember, LENGTH_SENTINEL};
mod serde;
mod time;
mod timers;
mod typeinfo;

use std::collections::HashMap;
use std::sync::OnceLock;

/// A parameter or return type in a native signature.
///
/// Native modules are machine-facing (not JS-flavored), so signatures use the
/// exact fixed-width numeric types — `u8` for bytes, `u64` for sizes/counts,
/// `i64` for timestamps — rather than the JS `number`/f64. The compiler maps
/// each onto its own `Ty`; the full lattice matches `zun_sema`'s `Ty::Int`/
/// `Ty::Float`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeTy {
    /// Signed 8-bit.
    I8,
    /// Signed 16-bit.
    I16,
    /// Signed 32-bit (`int`).
    I32,
    /// Signed 64-bit.
    I64,
    /// Unsigned 8-bit (a byte).
    U8,
    /// Unsigned 16-bit.
    U16,
    /// Unsigned 32-bit.
    U32,
    /// Unsigned 64-bit (sizes, counts, handles).
    U64,
    /// 32-bit float.
    F32,
    /// 64-bit float (`number`/`float`).
    F64,
    /// `boolean`.
    Bool,
    /// `string`.
    Str,
    /// `void` (return only).
    Void,
    /// An opaque managed reference, used for an extern method receiver.
    Opaque,
    /// A managed Array reference.
    Array,
    /// A managed ArrayBuffer reference.
    Buffer,
    /// A managed DataView reference.
    DataView,
    // One variant per row of the typed-element master table in `zun_core`.
    // The declarations in `buffer.rs` are generated from that table and name
    // these, so a missing one is a build error rather than a kind that
    // quietly has no intrinsics.
    /// A managed Int8Array view.
    I8Array,
    /// A managed Uint8Array view.
    U8Array,
    /// A managed Uint8ClampedArray view.
    U8ClampedArray,
    /// A managed Int16Array view.
    I16Array,
    /// A managed Uint16Array view.
    U16Array,
    /// A managed Int32Array view.
    I32Array,
    /// A managed Uint32Array view.
    U32Array,
    /// A managed Float16Array view.
    F16Array,
    /// A managed Float32Array view.
    F32Array,
    /// A managed Float64Array view.
    F64Array,
    /// A managed BigInt64Array view.
    I64Array,
    /// A managed BigUint64Array view.
    U64Array,
    /// A managed Map reference.
    Map,
    /// A managed Set reference.
    Set,
    /// A managed WeakMap reference.
    WeakMap,
    /// A managed WeakSet reference.
    WeakSet,
    /// A managed WeakRef reference.
    WeakRef,
    /// A managed Promise object.
    Promise,
    /// A managed compiled regular expression.
    RegExp,
    /// A managed arbitrary-precision integer.
    BigInt,
    /// A managed finalization callback registry.
    FinalizationRegistry,
    /// A dictionary-backed dynamic object.
    DynamicObject,
    /// A managed target/handler proxy pair.
    Proxy,
    /// A callable Zun function, including its closure environment.
    Function,
}

/// A neutral argument value passed to a native function.
#[derive(Debug, Clone, Copy)]
pub enum NativeArg<'a> {
    /// An integer (any width, in an i64).
    Int(i64),
    /// A float.
    Float(f64),
    /// A boolean.
    Bool(bool),
    /// A string.
    Str(&'a str),
    /// An opaque reference (e.g. an object) — only its presence is known.
    Opaque,
    /// A managed value preserved across an intrinsic boundary.
    Any(zun_core::Any),
    /// A callable value preserved across an intrinsic boundary.
    Function(zun_core::FunctionHandle),
    /// No value.
    Void,
}

impl NativeArg<'_> {
    /// Interpret as a string, or `""` if it is not one.
    pub fn as_str(&self) -> &str {
        match self {
            NativeArg::Str(s) => s,
            _ => "",
        }
    }

    /// Render for `print`/`println`, JS-style (integral floats without `.0`).
    pub fn display(&self) -> String {
        match self {
            NativeArg::Int(n) => n.to_string(),
            NativeArg::Float(n) => format_float(*n),
            NativeArg::Bool(b) => b.to_string(),
            NativeArg::Str(s) => s.to_string(),
            NativeArg::Opaque => "[object]".to_string(),
            NativeArg::Any(value) => format!("[any:{:?}]", value.tag()),
            NativeArg::Function(function) => {
                format!("[function:{}]", function.method_rid())
            }
            NativeArg::Void => "undefined".to_string(),
        }
    }
}

/// A neutral result value returned by a native function.
#[derive(Debug, Clone)]
pub enum NativeValue {
    /// An integer result.
    Int(i64),
    /// A float result.
    Float(f64),
    /// A boolean result.
    Bool(bool),
    /// A string result.
    Str(String),
    /// A managed value returned by a collection intrinsic.
    Any(zun_core::Any),
    /// No value.
    Void,
}

/// A native-call failure (e.g. a filesystem error).
#[derive(Debug, Clone)]
pub struct NativeError(pub String);

/// The host interface the native `zun:core` surface talks to: program output
/// (`print`/`println`), and the terminal/process capabilities behind the host
/// group (`stdin`, raw `stdout`/`stderr` writes, process exit). Every method
/// beyond [`println`](Self::println) has a safe default (no output / no input /
/// no-op), so existing sinks keep compiling and tests get an inert host unless
/// they opt in.
///
/// Ambient, read-only process state (`env`, `cwd`, args, tty) is read directly
/// from the OS inside the natives (like the clock), so it is not on this trait.
pub trait Sink {
    /// Write one already-formatted line to the standard output stream.
    fn println(&mut self, line: &str);

    /// Write one already-formatted line to the error output stream (`stderr`),
    /// used by `console.error`/`console.warn`. Defaults to [`println`](Self::println)
    /// so existing sinks that do not distinguish the streams keep working.
    fn eprintln(&mut self, line: &str) {
        self.println(line);
    }

    /// Read one line from standard input, without its trailing newline.
    /// `None` signals end-of-input. Defaults to no input.
    fn read_line(&mut self) -> Option<String> {
        None
    }

    /// Write to standard output with no trailing newline. Defaults to no output.
    fn write_out(&mut self, _text: &str) {}

    /// Write to the error stream with no trailing newline. Defaults to no output.
    fn write_err(&mut self, _text: &str) {}

    /// Terminate the process with an exit code. Defaults to a no-op so a host
    /// that captures output (tests) is not torn down; a real host exits.
    fn exit(&mut self, _code: i32) {}

    /// Whether the event loop waits for a timer's delay to pass. A capturing
    /// sink answers no, and the loop jumps its clock to the next due time, so a
    /// timed test is fast and deterministic; a program running for real waits.
    fn waits_for_timers(&self) -> bool {
        false
    }
}

/// The implementation of a native function: neutral args in, neutral value out.
pub type Imp = fn(&[NativeArg], &mut dyn Sink) -> Result<NativeValue, NativeError>;

/// What calling a native can do besides returning its value.
///
/// This is a *declared property of the native*, read by consumers such as JIT
/// eligibility. Before it existed, the same knowledge lived in hand-written
/// name lists in `zun_codegen`, which is the drift it closes: the table that
/// owns the native owns the answer.
///
/// The two flags are conservative in opposite directions, so each says which
/// way its own default errs:
///
/// - `can_raise` defaults to `true`. A caller that trusts a wrong `false` emits
///   code that cannot signal a throw the interpreter would have raised, so the
///   unsafe direction is "claims it cannot raise". The default therefore claims
///   nothing.
/// - `allocates` defaults to `false`, and is a positive declaration rather than
///   a conservative one. Its only consumer rejects compilation when it is set,
///   so a missing mark costs nothing but a wrong one costs lost compilation.
///   The exact set is pinned by a test rather than by a default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Effects {
    /// Whether a call can raise a JS error. Compiled code may not be able to
    /// signal one through the pending-exception channel, so a native inside a
    /// protected region with this set stays on Tier 0.
    pub can_raise: bool,
    /// Whether a call allocates a managed object as its result.
    pub allocates: bool,
}

impl Effects {
    /// Says nothing: assume a call can raise, and do not claim it allocates.
    /// Every native carries this unless its row states otherwise.
    pub const DEFAULT: Self = Self {
        can_raise: true,
        allocates: false,
    };

    /// A total numeric intrinsic: it returns a value for every input in its
    /// declared signature and raises nothing.
    pub const CANNOT_RAISE: Self = Self {
        can_raise: false,
        allocates: false,
    };

    /// Allocates a managed object as its result.
    pub const ALLOCATES: Self = Self {
        can_raise: true,
        allocates: true,
    };
}

/// One native function: its name, signature, effects, and implementation,
/// together. Its dispatch id is assigned by position in the registry, not
/// stored here.
pub struct NativeFn {
    /// The name as imported in Zun.
    pub name: &'static str,
    /// Parameter types, in order.
    pub params: &'static [NativeTy],
    /// Return type.
    pub ret: NativeTy,
    /// What a call can do besides return its value; see [`Effects`].
    pub effects: Effects,
    /// The runtime implementation.
    pub imp: Imp,
}

impl core::fmt::Debug for NativeFn {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("NativeFn")
            .field("name", &self.name)
            .finish()
    }
}

/// A group of built-in natives. There is a single importable native module,
/// [`CORE_MODULE`] (`"zun:core"`); each `Module` here is just the historical
/// grouping that fixes dispatch ids, tagged with the `zun:core` namespace its
/// functions belong to.
#[derive(Debug)]
pub struct Module {
    /// The `zun:core` namespace tag for this group, e.g. `"io"`, `"string"`.
    /// The `collections` group splits further per type (see
    /// [`collections_namespace`]).
    pub name: &'static str,
    /// The functions the module exports (ids are their registry positions).
    pub functions: &'static [NativeFn],
}

/// Every built-in native module, in id order. A function's id is its global
/// index across this list; `print` is the very first entry, so its id is 0.
pub static MODULES: &[Module] = &[
    io::MODULE,
    time::MODULE,
    math::MODULE,
    number::MODULE,
    string::MODULE,
    date::MODULE,
    collections::MODULE,
    buffer::MODULE,
    promise::MODULE,
    // Appended last so every existing dispatch id stays stable.
    boolean::MODULE,
    typeinfo::MODULE,
    error::MODULE,
    // The Node `Buffer` surface. Appended last so every existing dispatch id
    // stays stable (Buffer builds on the existing Uint8Array byte-view floor).
    node_buffer::MODULE,
    // The `timers` macrotask surface (ASYNC slice 4). Appended last so every
    // existing dispatch id stays stable.
    timers::MODULE,
    // Extended Array surface (NUCLEUS #7). Appended last so every existing
    // dispatch id stays stable.
    array_ext::MODULE,
    // The binary ser/de PRIMITIVE (NUCLEUS #27). Appended last so every
    // existing dispatch id stays stable.
    serde::MODULE,
    // The host group (stdin/stdout/stderr/exit + ambient env/cwd/argv/tty).
    // Appended last so every existing dispatch id stays stable.
    host::MODULE,
    // Blocking HTTP (`httpFetch`). Appended last so every existing dispatch
    // id stays stable.
    net::MODULE,
    // Realm-global built-in definitions. Appended last so every existing
    // dispatch id stays stable.
    realm_define::MODULE,
    // `Math` intrinsics that postdate the frozen `math` group. Appended last so
    // every existing dispatch id stays stable.
    math_late::MODULE,
    // Object intrinsics that postdate the frozen `collections` group. Appended
    // last so every existing dispatch id stays stable.
    object_ext::MODULE,
    // Runtime code generation from strings (`indirectEval`). Appended last so
    // every existing dispatch id stays stable.
    codegen::MODULE,
    // The private-name brand check (`#x in obj`). Appended last so every
    // existing dispatch id stays stable.
    brand::MODULE,
    // The `SharedArrayBuffer` brand. Appended last so every existing dispatch
    // id stays stable.
    shared_buffer::MODULE,
    // `class C extends null {}`. Appended last so every existing dispatch id
    // stays stable.
    class_shape::MODULE,
    // Typed-array element reads that keep `undefined` (`<kind>ArrayGetAny`).
    // Appended last so every existing dispatch id stays stable.
    typed_array_any::MODULE,
    // Callbacks for failures no script catches. Appended last so every existing
    // dispatch id stays stable.
    host_hooks::MODULE,
    // `new.target` inside a class constructor, read off the receiver's header
    // rid instead of `this.constructor.__classDesc`. Appended last so every
    // existing dispatch id stays stable.
    new_target::MODULE,
    // The DEFLATE codecs of the compression streams. Appended at the very end:
    // dispatch ids are positions, so inserting a group anywhere else would
    // silently renumber every later native.
    compression::MODULE,
];

/// `print(value)` — the implicit builtin (no import). Id 0 by construction.
pub const PRINT: u32 = 0;

/// Convert a registry position to the stable core-library identifier used by
/// runtime call sites.
pub const fn intrinsic_id(id: u32) -> zun_core::IntrinsicId {
    zun_core::IntrinsicId::new(id)
}

/// The global id of module index `m`'s local function `i`.
fn global_id(m: usize, i: usize) -> u32 {
    let base: usize = MODULES[..m].iter().map(|md| md.functions.len()).sum();
    (base + i) as u32
}

/// Flattened dispatch registry, built once and then indexed directly by id.
/// The order is exactly the historical module/function order, so ids remain
/// stable when functions are appended.
fn registry() -> &'static [&'static NativeFn] {
    static REGISTRY: OnceLock<Vec<&'static NativeFn>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        MODULES
            .iter()
            .flat_map(|module| module.functions.iter())
            .collect()
    })
}

/// Name indexes for module and intrinsic resolution. They are built once from
/// the positional tables, so adding an export cannot accidentally change an
/// existing dispatch id.
fn name_index() -> &'static HashMap<(&'static str, &'static str), u32> {
    static INDEX: OnceLock<HashMap<(&'static str, &'static str), u32>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut index = HashMap::new();
        for (module_index, module) in MODULES.iter().enumerate() {
            for (function_index, function) in module.functions.iter().enumerate() {
                index.insert(
                    (module.name, function.name),
                    global_id(module_index, function_index),
                );
            }
        }
        index
    })
}

fn module_index() -> &'static HashMap<&'static str, &'static Module> {
    static INDEX: OnceLock<HashMap<&'static str, &'static Module>> = OnceLock::new();
    INDEX.get_or_init(|| MODULES.iter().map(|module| (module.name, module)).collect())
}

/// Look up a function by dispatch id (its registry position).
pub fn by_id(id: u32) -> Option<&'static NativeFn> {
    registry().get(id as usize).copied()
}

/// Resolve a `(namespace-tag, name)` pair to its id and signature. The tag is
/// a group tag ([`Module::name`], e.g. `"string"`, `"collections"`), never a
/// `zun:`-prefixed module name — there is only one importable native module,
/// [`CORE_MODULE`]. Call sites that address by `zun:core` namespace use
/// [`resolve_core`]; those that address by unique name use [`resolve_name`].
pub fn resolve(module: &str, name: &str) -> Option<(u32, &'static NativeFn)> {
    let id = *name_index().get(&(module, name))?;
    Some((id, by_id(id)?))
}

/// The single consolidated native module. All intrinsics are exposed here as
/// per-type namespaces (PLAN.md §3.4); it is the only `zun:`-prefixed module
/// name a program can import from.
pub const CORE_MODULE: &str = "zun:core";

/// Classify a `collections`-group function into its per-type `zun:core`
/// namespace by name prefix. Every collections function carries an
/// unambiguous type prefix, so this is a total, order-independent mapping.
fn collections_namespace(name: &str) -> &'static str {
    const PREFIXES: &[(&str, &str)] = &[
        ("weakMap", "weakMap"),
        ("weakSet", "weakSet"),
        ("weakRef", "weakRef"),
        ("array", "array"),
        ("map", "map"),
        ("set", "set"),
        ("regexp", "regexp"),
        ("finalization", "finalizationRegistry"),
        ("reflect", "reflect"),
        ("proxy", "proxy"),
        ("dynamic", "dynamic"),
        ("bigInt", "bigint"),
        ("object", "object"),
        ("global", "global"),
    ];
    for (prefix, namespace) in PREFIXES {
        if name.starts_with(prefix) {
            return namespace;
        }
    }
    "collections"
}

/// The `zun:core` namespace a module's function belongs to. Each module's tag
/// ([`Module::name`]) *is* its namespace, except the `collections` grouping,
/// which splits per type by function-name prefix.
fn module_namespace(tag: &'static str, fn_name: &str) -> &'static str {
    match tag {
        "collections" => collections_namespace(fn_name),
        namespace => namespace,
    }
}

/// `(namespace, name) -> id` index for the consolidated `zun:core` surface.
fn core_namespace_index() -> &'static HashMap<(&'static str, &'static str), u32> {
    static INDEX: OnceLock<HashMap<(&'static str, &'static str), u32>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut index = HashMap::new();
        for (module_index, module) in MODULES.iter().enumerate() {
            for (function_index, function) in module.functions.iter().enumerate() {
                index.insert(
                    (module_namespace(module.name, function.name), function.name),
                    global_id(module_index, function_index),
                );
            }
        }
        index
    })
}

/// `name -> id` index. Native function names are globally unique across every
/// module, so an intrinsic can be resolved by name alone.
fn flat_name_index() -> &'static HashMap<&'static str, u32> {
    static INDEX: OnceLock<HashMap<&'static str, u32>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut index = HashMap::new();
        for (module_index, module) in MODULES.iter().enumerate() {
            for (function_index, function) in module.functions.iter().enumerate() {
                index.insert(function.name, global_id(module_index, function_index));
            }
        }
        index
    })
}

fn namespace_set() -> &'static HashMap<&'static str, ()> {
    static SET: OnceLock<HashMap<&'static str, ()>> = OnceLock::new();
    SET.get_or_init(|| {
        core_namespace_index()
            .keys()
            .map(|(namespace, _)| (*namespace, ()))
            .collect()
    })
}

/// The redundant type-prefix carried by every native name inside a given
/// `zun:core` namespace, or `None` for namespaces whose natives are already
/// bare (`string`, `number`, `math`, `date`, `buffer`, …). A member's
/// JS-idiomatic SHORT name is the native name with this prefix stripped and its
/// first remaining character lowercased (`weakMapSet` → `set`, `objectKeys` →
/// `keys`, `finalizationRegister` → `register`).
///
/// Namespaces that are already idiomatic (no shared prefix) return `None`, so
/// `math.sqrt`, `date.year`, `number.isNaN` resolve directly through the
/// existing full-name surface — no alias is synthesized and no collision with
/// the typed `*Number` scaffolding (`sqrtNumber`, …) can arise.
fn namespace_prefix(namespace: &str) -> Option<&'static str> {
    Some(match namespace {
        "weakMap" => "weakMap",
        "weakSet" => "weakSet",
        "weakRef" => "weakRef",
        "map" => "map",
        "set" => "set",
        "regexp" => "regexp",
        "finalizationRegistry" => "finalization",
        "reflect" => "reflect",
        "proxy" => "proxy",
        "dynamic" => "dynamic",
        "bigint" => "bigInt",
        "object" => "object",
        "global" => "global",
        "promise" => "promise",
        _ => return None,
    })
}

/// The JS-idiomatic short member name for `name` within a namespace whose
/// redundant `prefix` is given, or `None` if `name` does not carry the prefix
/// (nothing to strip) or is exactly the prefix.
fn short_member(prefix: &str, name: &str) -> Option<String> {
    let rest = name.strip_prefix(prefix)?;
    let mut chars = rest.chars();
    let first = chars.next()?;
    Some(
        core::iter::once(first.to_ascii_lowercase())
            .chain(chars)
            .collect(),
    )
}

/// `namespace -> (short member name -> id)` index. The public member surface of
/// each namespace is the JS-idiomatic short name (`weakMap.set`, `map.get`,
/// `object.keys`), addressed as (namespace, short) because short names are only
/// unique *within* a namespace (`map.get` and `weakMap.get` both exist). The
/// underlying native's unique name/id is unchanged; this is purely the public
/// alias layer. Built from the positional tables, so ids never drift.
fn core_short_index() -> &'static HashMap<&'static str, HashMap<String, u32>> {
    static INDEX: OnceLock<HashMap<&'static str, HashMap<String, u32>>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut index: HashMap<&'static str, HashMap<String, u32>> = HashMap::new();
        for (module_index, module) in MODULES.iter().enumerate() {
            for (function_index, function) in module.functions.iter().enumerate() {
                let namespace = module_namespace(module.name, function.name);
                let Some(prefix) = namespace_prefix(namespace) else {
                    continue;
                };
                let Some(short) = short_member(prefix, function.name) else {
                    continue;
                };
                let id = global_id(module_index, function_index);
                if let Some(previous) = index
                    .entry(namespace)
                    .or_default()
                    .insert(short.clone(), id)
                {
                    // Two distinct natives collapsing onto one (namespace, short)
                    // name would silently shadow one another; refuse to build.
                    assert_eq!(
                        previous, id,
                        "short-member collision in `{namespace}`: `{short}` maps to both id \
                         {previous} and id {id}",
                    );
                }
            }
        }
        index
    })
}

/// Resolve a `zun:core` namespaced export `namespace.member` to its id and
/// signature. `member` is matched first against the native's full unique name
/// (the historical surface) and then against the JS-idiomatic SHORT member
/// alias (`weakMap.set` → `weakMapSet`), so both spellings resolve to the same
/// id. Ids are identical to those returned by [`resolve`] for the historical
/// module that owned the function.
pub fn resolve_core(namespace: &str, name: &str) -> Option<(u32, &'static NativeFn)> {
    let id = core_namespace_index()
        .get(&(namespace, name))
        .copied()
        .or_else(|| core_short_index().get(namespace)?.get(name).copied())?;
    Some((id, by_id(id)?))
}

/// Resolve an intrinsic by its (globally unique) name, ignoring the namespace.
pub fn resolve_name(name: &str) -> Option<(u32, &'static NativeFn)> {
    let id = *flat_name_index().get(name)?;
    Some((id, by_id(id)?))
}

/// Return the interned name of a `zun:core` namespace, or `None` if `name` is
/// not a namespace exported by `zun:core`.
pub fn namespace(name: &str) -> Option<&'static str> {
    namespace_set().get_key_value(name).map(|(key, _)| *key)
}

/// Whether `name` is a namespace exported by `zun:core`.
pub fn is_namespace(name: &str) -> bool {
    namespace_set().contains_key(name)
}

/// Whether `name` is a valid `zun:core` export: a namespace, or (for direct
/// intrinsic imports such as `extern`-method bindings) a function name.
pub fn is_core_export(name: &str) -> bool {
    is_namespace(name) || flat_name_index().contains_key(name)
}

/// Look up a module by its `zun:`-prefixed name.
pub fn module(name: &str) -> Option<&'static Module> {
    module_index().get(name).copied()
}

/// Parameter count of a function id.
pub fn param_count(id: u32) -> usize {
    by_id(id).map(|f| f.params.len()).unwrap_or(0)
}

/// Run the native function `id` with `args`, writing any output to `sink`.
pub fn dispatch(
    id: u32,
    args: &[NativeArg],
    sink: &mut dyn Sink,
) -> Result<NativeValue, NativeError> {
    match by_id(id) {
        Some(f) => (f.imp)(args, sink),
        None => Err(NativeError(format!("unknown intrinsic {id}"))),
    }
}

/// JS-style float formatting: integral values print without a trailing `.0`.
/// ECMAScript Number::toString(10): shortest round-trip digits, exponent form
/// at `>= 1e21` and `< 1e-6`, `-0` renders as `0`.
pub fn format_float(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n == 0.0 {
        return "0".to_string();
    }
    if n.is_infinite() {
        return if n < 0.0 { "-Infinity" } else { "Infinity" }.to_string();
    }
    let sign = if n < 0.0 { "-" } else { "" };
    // `{:e}` yields the shortest round-trip digits: `d.ddde<exp>`.
    let sci = format!("{:e}", n.abs());
    let (mantissa, exp) = sci
        .split_once('e')
        .expect("scientific form has an exponent");
    let exp: i32 = exp.parse().expect("integer exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let point = exp + 1; // decimal point position relative to the digit string
    let body = if k <= point && point <= 21 {
        format!("{digits}{}", "0".repeat((point - k) as usize))
    } else if 0 < point && point <= 21 {
        format!(
            "{}.{}",
            &digits[..point as usize],
            &digits[point as usize..]
        )
    } else if -6 < point && point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else {
        let e = point - 1;
        let e_text = if e < 0 {
            format!("-{}", -e)
        } else {
            format!("+{e}")
        };
        if k == 1 {
            format!("{digits}e{e_text}")
        } else {
            format!("{}.{}e{e_text}", &digits[..1], &digits[1..])
        }
    };
    format!("{sign}{body}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_is_id_zero_and_resolves() {
        // io's first function is `print`, so PRINT == 0.
        assert_eq!(by_id(PRINT).unwrap().name, "print");
        assert_eq!(intrinsic_id(PRINT).get(), 0);
        let (id, f) = resolve("time", "nowMillis").unwrap();
        assert_eq!(f.name, "nowMillis");
        // Ids are positional and round-trip through by_id.
        assert_eq!(by_id(id).unwrap().name, "nowMillis");
    }

    #[test]
    fn core_namespaces_preserve_historical_ids() {
        // Every function is reachable through the consolidated `zun:core`
        // surface at exactly the id its historical module assigns, so the
        // consolidation is a pure re-addressing (no id drift).
        for module in MODULES {
            for function in module.functions {
                let (old_id, _) = resolve(module.name, function.name).expect("historical export");
                let namespace = module_namespace(module.name, function.name);
                let (core_id, core_fn) =
                    resolve_core(namespace, function.name).expect("core export");
                assert_eq!(old_id, core_id, "id drift for {}", function.name);
                assert_eq!(core_fn.name, function.name);
                assert_eq!(resolve_name(function.name).unwrap().0, old_id);
                assert!(is_namespace(namespace));
            }
        }
        // Spot-check the per-type split of the former `zun:collections`.
        assert_eq!(
            resolve_core("weakMap", "weakMapSet").unwrap().0,
            resolve("collections", "weakMapSet").unwrap().0
        );
        assert_eq!(module_namespace("collections", "objectKeys"), "object");
        assert_eq!(module_namespace("collections", "bigIntAdd"), "bigint");
        assert!(is_core_export("string"));
        assert!(is_core_export("length"));
        assert!(!is_core_export("definitely-not-a-thing"));
    }

    #[test]
    fn short_members_alias_to_the_same_native_ids() {
        // The JS-idiomatic short member resolves to exactly the same id as the
        // native's historical full name, per namespace. Building the index also
        // asserts no (namespace, short) collision, so this exercises that too.
        let cases = [
            ("weakMap", "set", "weakMapSet"),
            ("weakMap", "get", "weakMapGet"),
            ("weakMap", "has", "weakMapHas"),
            ("weakMap", "delete", "weakMapDelete"),
            ("map", "set", "mapSet"),
            ("map", "get", "mapGet"),
            ("map", "entries", "mapEntries"),
            ("set", "add", "setAdd"),
            ("set", "values", "setValues"),
            ("object", "keys", "objectKeys"),
            ("object", "fromEntries", "objectFromEntries"),
            ("object", "is", "objectIs"),
            ("regexp", "isMatch", "regexpIsMatch"),
            ("regexp", "source", "regexpSource"),
            ("finalizationRegistry", "register", "finalizationRegister"),
            (
                "finalizationRegistry",
                "unregister",
                "finalizationUnregister",
            ),
            ("bigint", "add", "bigIntAdd"),
            ("promise", "resolve", "promiseResolve"),
            ("reflect", "has", "reflectHas"),
            ("proxy", "get", "proxyGet"),
        ];
        for (namespace, short, full) in cases {
            let short_id = resolve_core(namespace, short).expect("short member").0;
            let full_id = resolve_core(namespace, full).expect("full member").0;
            assert_eq!(
                short_id, full_id,
                "{namespace}.{short} != {namespace}.{full}"
            );
        }
        // Short names are namespace-relative, never global: `get` is ambiguous
        // across namespaces and resolves differently per namespace.
        assert_ne!(
            resolve_core("map", "get").unwrap().0,
            resolve_core("weakMap", "get").unwrap().0
        );
        // Already-idiomatic namespaces keep resolving by their bare names and
        // synthesize no colliding alias for the typed `*Number` scaffolding.
        assert!(resolve_core("math", "sqrt").is_some());
        assert_eq!(
            resolve_core("math", "sqrt").unwrap().0,
            resolve("math", "sqrt").unwrap().0
        );
    }

    #[test]
    fn param_counts_are_right() {
        let (concat_id, _) = resolve("string", "concat").unwrap();
        assert_eq!(param_count(concat_id), 2);
    }

    #[test]
    fn late_groups_are_appended_in_order() {
        // Every id before a group is unchanged when the group lands: each one is
        // appended after the previous last (`classShape`, then one read per
        // element kind plus the index coercion, then the host hooks, then
        // `newTarget`).
        let [.., reads, hooks, target, compression] = MODULES else {
            panic!("modules");
        };
        assert_eq!(
            (reads.name, hooks.name, target.name, compression.name),
            ("typedArrayAny", "hostHooks", "newTarget", "compression")
        );
        assert_eq!(reads.functions.len(), 13, "12 reads and `numberToIndex`");
        let before: usize = MODULES.iter().map(|m| m.functions.len()).sum::<usize>()
            - reads.functions.len()
            - hooks.functions.len()
            - target.functions.len()
            - compression.functions.len();
        let (first, f) = resolve("typedArrayAny", reads.functions[0].name).unwrap();
        assert_eq!(first as usize, before);
        assert_eq!(f.ret, NativeTy::Opaque);
        let (shape, _) = resolve("classShape", "dynamicBase").unwrap();
        assert_eq!(shape as usize, before - 1);
        let (hook, _) = resolve("hostHooks", hooks.functions[0].name).unwrap();
        assert_eq!(hook as usize, before + reads.functions.len());
        let (class_of, _) = resolve("newTarget", "newTargetClass").unwrap();
        assert_eq!(
            class_of as usize,
            before + reads.functions.len() + hooks.functions.len()
        );
        let (chunk, _) = resolve("compression", compression.functions[0].name).unwrap();
        assert_eq!(
            chunk as usize,
            before + reads.functions.len() + hooks.functions.len() + target.functions.len()
        );
    }

    #[test]
    fn name_indexes_preserve_positional_ids() {
        for (module_index, module) in MODULES.iter().enumerate() {
            for (function_index, function) in module.functions.iter().enumerate() {
                let (id, resolved) = resolve(module.name, function.name).expect("indexed export");
                assert_eq!(id, global_id(module_index, function_index));
                assert_eq!(resolved.name, function.name);
            }
        }
    }

    #[test]
    fn math_intrinsics_resolve_after_existing_ids() {
        let (id, function) = resolve("math", "sqrt").expect("math intrinsic");
        assert_eq!(function.ret, NativeTy::F64);
        assert_eq!(
            id as usize,
            MODULES[..2]
                .iter()
                .map(|m| m.functions.len())
                .sum::<usize>()
                + 1
        );
    }

    #[test]
    fn math_intrinsics_execute_with_numeric_values() {
        let (id, _) = resolve("math", "sqrt").unwrap();
        let mut sink = TestSink;
        let value = dispatch(id, &[NativeArg::Float(81.0)], &mut sink).unwrap();
        assert!(matches!(value, NativeValue::Float(value) if value == 9.0));
    }

    #[test]
    fn extern_receiver_is_passed_as_the_first_native_argument() {
        let (id, _) = resolve("math", "receiverValue").unwrap();
        let mut sink = TestSink;
        let value = dispatch(id, &[NativeArg::Opaque, NativeArg::Float(7.5)], &mut sink).unwrap();
        assert!(matches!(value, NativeValue::Float(value) if value == 7.5));
    }

    #[test]
    fn date_intrinsics_decompose_and_format_utc() {
        let (minute_id, _) = resolve("date", "minute").unwrap();
        let (second_id, _) = resolve("date", "second").unwrap();
        let (millisecond_id, _) = resolve("date", "millisecond").unwrap();
        let (ordinal_id, _) = resolve("date", "dayOfYear").unwrap();
        let (iso_id, _) = resolve("date", "isoDateTime").unwrap();
        let mut sink = TestSink;
        let timestamp = 3_723_004_i64;
        assert!(matches!(
            dispatch(minute_id, &[NativeArg::Int(timestamp)], &mut sink).unwrap(),
            NativeValue::Int(2)
        ));
        assert!(matches!(
            dispatch(second_id, &[NativeArg::Int(timestamp)], &mut sink).unwrap(),
            NativeValue::Int(3)
        ));
        assert!(matches!(
            dispatch(millisecond_id, &[NativeArg::Int(timestamp)], &mut sink).unwrap(),
            NativeValue::Int(4)
        ));
        assert!(matches!(
            dispatch(ordinal_id, &[NativeArg::Int(timestamp)], &mut sink).unwrap(),
            NativeValue::Int(1)
        ));
        assert!(
            matches!(dispatch(iso_id, &[NativeArg::Int(timestamp)], &mut sink).unwrap(), NativeValue::Str(value) if value == "1970-01-01T01:02:03.004Z")
        );
        let (parse_id, _) = resolve("date", "parseIsoDateTime").unwrap();
        assert!(
            matches!(dispatch(parse_id, &[NativeArg::Str("1970-01-01T01:02:03.004Z")], &mut sink).unwrap(), NativeValue::Int(value) if value == timestamp)
        );
        let (parse_date_id, _) = resolve("date", "parseIsoDate").unwrap();
        assert!(matches!(
            dispatch(parse_date_id, &[NativeArg::Str("1970-01-01")], &mut sink).unwrap(),
            NativeValue::Int(0)
        ));
        assert!(dispatch(parse_date_id, &[NativeArg::Str("1970-02-30")], &mut sink).is_err());
        assert!(dispatch(parse_id, &[NativeArg::Str("not-a-date")], &mut sink).is_err());
        let leap_day =
            match dispatch(parse_date_id, &[NativeArg::Str("2020-02-29")], &mut sink).unwrap() {
                NativeValue::Int(value) => value,
                other => panic!("unexpected parsed leap-day value: {other:?}"),
            };
        assert!(matches!(
            dispatch(ordinal_id, &[NativeArg::Int(leap_day)], &mut sink).unwrap(),
            NativeValue::Int(60)
        ));
    }

    #[test]
    fn string_primitives_use_machine_facing_signatures() {
        let (length_id, length_fn) = resolve("string", "length").unwrap();
        assert_eq!(length_fn.params, &[NativeTy::Str]);
        assert_eq!(length_fn.ret, NativeTy::U64);
        let (concat_id, _) = resolve("string", "concat").unwrap();
        let mut sink = TestSink;
        assert!(matches!(
            dispatch(length_id, &[NativeArg::Str("hé")], &mut sink).unwrap(),
            NativeValue::Int(2)
        ));
        let (compare_id, compare_fn) = resolve("string", "compare").unwrap();
        assert_eq!(compare_fn.params, &[NativeTy::Str, NativeTy::Str]);
        assert!(matches!(
            dispatch(
                compare_id,
                &[NativeArg::Str("abc"), NativeArg::Str("abd")],
                &mut sink
            )
            .unwrap(),
            NativeValue::Int(-1)
        ));
        let (to_int_id, to_int_fn) = resolve("string", "toInt").unwrap();
        assert_eq!(to_int_fn.params, &[NativeTy::Str]);
        assert!(matches!(
            dispatch(to_int_id, &[NativeArg::Str(" -42 ")], &mut sink).unwrap(),
            NativeValue::Int(-42)
        ));
        let (to_float_id, to_float_fn) = resolve("string", "toFloat").unwrap();
        assert_eq!(to_float_fn.params, &[NativeTy::Str]);
        assert!(matches!(
            dispatch(to_float_id, &[NativeArg::Str(" 3.5 ")], &mut sink).unwrap(),
            NativeValue::Float(value) if value == 3.5
        ));
        let (to_boolean_id, to_boolean_fn) = resolve("string", "toBoolean").unwrap();
        assert_eq!(to_boolean_fn.params, &[NativeTy::Str]);
        assert!(matches!(
            dispatch(to_boolean_id, &[NativeArg::Str(" true ")], &mut sink).unwrap(),
            NativeValue::Bool(true)
        ));
        assert!(matches!(
            dispatch(length_id, &[NativeArg::Str("😀")], &mut sink).unwrap(),
            NativeValue::Int(2)
        ));
        assert!(matches!(
            dispatch(concat_id, &[NativeArg::Str("a"), NativeArg::Str("b")], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "ab"
        ));
        let (contains_id, _) = resolve("string", "contains").unwrap();
        assert!(matches!(
            dispatch(
                contains_id,
                &[NativeArg::Str("abc"), NativeArg::Str("bc")],
                &mut sink
            )
            .unwrap(),
            NativeValue::Bool(true)
        ));
        let (count_id, count_fn) = resolve("string", "count").unwrap();
        assert_eq!(count_fn.params, &[NativeTy::Str, NativeTy::Str]);
        assert!(matches!(
            dispatch(
                count_id,
                &[NativeArg::Str("aaaa"), NativeArg::Str("aa")],
                &mut sink
            )
            .unwrap(),
            NativeValue::Int(2)
        ));
        let (includes_id, includes_fn) = resolve("string", "includes").unwrap();
        assert_eq!(includes_fn.params, &[NativeTy::Str, NativeTy::Str]);
        assert!(matches!(
            dispatch(
                includes_id,
                &[NativeArg::Str("abc"), NativeArg::Str("bc")],
                &mut sink
            )
            .unwrap(),
            NativeValue::Bool(true)
        ));
        let (index_id, index_fn) = resolve("string", "indexOf").unwrap();
        assert_eq!(index_fn.params, &[NativeTy::Str, NativeTy::Str]);
        assert!(matches!(
            dispatch(
                index_id,
                &[NativeArg::Str("😀zun"), NativeArg::Str("zun")],
                &mut sink
            )
            .unwrap(),
            NativeValue::Int(2)
        ));
        let (last_index_id, _) = resolve("string", "lastIndexOf").unwrap();
        assert!(matches!(
            dispatch(
                last_index_id,
                &[NativeArg::Str("zunzun"), NativeArg::Str("zun")],
                &mut sink
            )
            .unwrap(),
            NativeValue::Int(3)
        ));
        let (replace_id, replace_fn) = resolve("string", "replace").unwrap();
        assert_eq!(
            replace_fn.params,
            &[NativeTy::Str, NativeTy::Str, NativeTy::Str]
        );
        assert!(matches!(
            dispatch(replace_id, &[NativeArg::Str("zun vm"), NativeArg::Str("vm"), NativeArg::Str("runtime")], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "zun runtime"
        ));
        let (substring_id, substring_fn) = resolve("string", "substring").unwrap();
        assert_eq!(
            substring_fn.params,
            &[NativeTy::Str, NativeTy::U64, NativeTy::U64]
        );
        assert!(matches!(
            dispatch(substring_id, &[NativeArg::Str("😀zun"), NativeArg::Int(2), NativeArg::Int(5)], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "zun"
        ));
        let (pad_id, pad_fn) = resolve("string", "padStart").unwrap();
        assert_eq!(
            pad_fn.params,
            &[NativeTy::Str, NativeTy::U64, NativeTy::Str]
        );
        assert!(matches!(
            dispatch(pad_id, &[NativeArg::Str("zun"), NativeArg::Int(5), NativeArg::Str("0")], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "00zun"
        ));
        let (pad_end_id, pad_end_fn) = resolve("string", "padEnd").unwrap();
        assert_eq!(
            pad_end_fn.params,
            &[NativeTy::Str, NativeTy::U64, NativeTy::Str]
        );
        assert!(matches!(
            dispatch(pad_end_id, &[NativeArg::Str("zun"), NativeArg::Int(5), NativeArg::Str("0")], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "zun00"
        ));
        let (lower_id, _) = resolve("string", "toLowerCase").unwrap();
        assert!(matches!(
            dispatch(lower_id, &[NativeArg::Str("ZuN")], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "zun"
        ));
        let (upper_id, _) = resolve("string", "toUpperCase").unwrap();
        assert!(matches!(
            dispatch(upper_id, &[NativeArg::Str("ZuN")], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "ZUN"
        ));
        let (trim_start_id, _) = resolve("string", "trimStart").unwrap();
        assert!(matches!(
            dispatch(trim_start_id, &[NativeArg::Str("  zun  ")], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "zun  "
        ));
        let (trim_end_id, _) = resolve("string", "trimEnd").unwrap();
        assert!(matches!(
            dispatch(trim_end_id, &[NativeArg::Str("  zun  ")], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "  zun"
        ));
        let (char_code_id, _) = resolve("string", "charCodeAt").unwrap();
        assert!(matches!(
            dispatch(
                char_code_id,
                &[NativeArg::Str("hé"), NativeArg::Int(1)],
                &mut sink
            )
            .unwrap(),
            NativeValue::Int(0xE9)
        ));
        assert!(matches!(
            dispatch(
                char_code_id,
                &[NativeArg::Str("😀"), NativeArg::Int(0)],
                &mut sink
            )
            .unwrap(),
            NativeValue::Int(0xD83D)
        ));
        let (starts_id, _) = resolve("string", "startsWith").unwrap();
        assert!(matches!(
            dispatch(
                starts_id,
                &[NativeArg::Str("zun"), NativeArg::Str("zu")],
                &mut sink
            )
            .unwrap(),
            NativeValue::Bool(true)
        ));
        let (ends_id, _) = resolve("string", "endsWith").unwrap();
        assert!(matches!(
            dispatch(
                ends_id,
                &[NativeArg::Str("zun"), NativeArg::Str("un")],
                &mut sink
            )
            .unwrap(),
            NativeValue::Bool(true)
        ));
        let (trim_id, _) = resolve("string", "trim").unwrap();
        assert!(matches!(
            dispatch(trim_id, &[NativeArg::Str("  zun  ")], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "zun"
        ));
        let (repeat_id, repeat_fn) = resolve("string", "repeat").unwrap();
        assert_eq!(repeat_fn.params, &[NativeTy::Str, NativeTy::U64]);
        assert!(matches!(
            dispatch(repeat_id, &[NativeArg::Str("zu"), NativeArg::Int(3)], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "zuzuzu"
        ));
        let (reverse_id, reverse_fn) = resolve("string", "reverse").unwrap();
        assert_eq!(reverse_fn.params, &[NativeTy::Str]);
        assert!(matches!(
            dispatch(reverse_id, &[NativeArg::Str("zun")], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "nuz"
        ));
    }

    #[test]
    fn string_at_slice_and_code_point_statics() {
        let mut sink = TestSink;
        let (at_id, _) = resolve("string", "at").unwrap();
        // Negative index counts from the end; out of range is `undefined`.
        assert!(matches!(
            dispatch(at_id, &[NativeArg::Str("hello"), NativeArg::Float(-1.0)], &mut sink).unwrap(),
            NativeValue::Str(v) if v == "o"
        ));
        assert!(matches!(
            dispatch(
                at_id,
                &[NativeArg::Str("hello"), NativeArg::Float(9.0)],
                &mut sink
            )
            .unwrap(),
            NativeValue::Void
        ));
        let (slice_id, _) = resolve("string", "slice").unwrap();
        assert!(matches!(
            dispatch(slice_id, &[NativeArg::Str("hello"), NativeArg::Float(1.0), NativeArg::Float(3.0)], &mut sink).unwrap(),
            NativeValue::Str(v) if v == "el"
        ));
        assert!(matches!(
            dispatch(slice_id, &[NativeArg::Str("hello"), NativeArg::Float(-2.0), NativeArg::Float(9e15)], &mut sink).unwrap(),
            NativeValue::Str(v) if v == "lo"
        ));
        let (cp_id, _) = resolve("string", "codePointAt").unwrap();
        // "😀" is a surrogate pair at index 0: the combined astral code point.
        assert!(matches!(
            dispatch(cp_id, &[NativeArg::Str("😀"), NativeArg::Int(0)], &mut sink).unwrap(),
            NativeValue::Int(0x1F600)
        ));
        assert!(matches!(
            dispatch(
                cp_id,
                &[NativeArg::Str("héllo"), NativeArg::Int(1)],
                &mut sink
            )
            .unwrap(),
            NativeValue::Int(0xE9)
        ));
        let (replace_all_id, _) = resolve("string", "replaceAll").unwrap();
        assert!(matches!(
            dispatch(replace_all_id, &[NativeArg::Str("aXbXc"), NativeArg::Str("X"), NativeArg::Str("-")], &mut sink).unwrap(),
            NativeValue::Str(v) if v == "a-b-c"
        ));
        let (char_code_id, _) = resolve("string", "fromCharCode1").unwrap();
        assert!(matches!(
            dispatch(char_code_id, &[NativeArg::Int(104)], &mut sink).unwrap(),
            NativeValue::Str(v) if v == "h"
        ));
        let (code_point_id, _) = resolve("string", "fromCodePoint1").unwrap();
        assert!(matches!(
            dispatch(code_point_id, &[NativeArg::Int(0x1F600)], &mut sink).unwrap(),
            NativeValue::Str(v) if v == "😀"
        ));
        assert!(dispatch(code_point_id, &[NativeArg::Int(0x110000)], &mut sink).is_err());
    }

    #[test]
    fn number_primitives_parse_and_format() {
        let (parse_id, _) = resolve("number", "parseFloat").unwrap();
        let (fixed_id, _) = resolve("number", "toFixed").unwrap();
        let mut sink = TestSink;
        let (string_id, string_fn) = resolve("number", "toString").unwrap();
        assert_eq!(string_fn.params, &[NativeTy::F64]);
        assert!(matches!(
            dispatch(string_id, &[NativeArg::Float(12.5)], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "12.5"
        ));
        assert!(matches!(
            dispatch(parse_id, &[NativeArg::Str(" 3.50 ")], &mut sink).unwrap(),
            NativeValue::Float(value) if value == 3.5
        ));
        assert!(matches!(
            dispatch(fixed_id, &[NativeArg::Float(3.5), NativeArg::Int(2)], &mut sink).unwrap(),
            NativeValue::Str(value) if value == "3.50"
        ));
        let (finite_id, finite_fn) = resolve("number", "isFinite").unwrap();
        let (nan_id, nan_fn) = resolve("number", "isNaN").unwrap();
        assert_eq!(finite_fn.params, &[NativeTy::F64]);
        assert_eq!(nan_fn.params, &[NativeTy::F64]);
        assert!(matches!(
            dispatch(finite_id, &[NativeArg::Float(12.5)], &mut sink).unwrap(),
            NativeValue::Bool(true)
        ));
        assert!(matches!(
            dispatch(finite_id, &[NativeArg::Float(f64::INFINITY)], &mut sink).unwrap(),
            NativeValue::Bool(false)
        ));
        assert!(matches!(
            dispatch(nan_id, &[NativeArg::Float(f64::NAN)], &mut sink).unwrap(),
            NativeValue::Bool(true)
        ));
        let (negative_zero_id, _) = resolve("number", "isNegativeZero").unwrap();
        let (safe_integer_id, _) = resolve("number", "isSafeInteger").unwrap();
        assert!(matches!(
            dispatch(negative_zero_id, &[NativeArg::Float(-0.0)], &mut sink).unwrap(),
            NativeValue::Bool(true)
        ));
        assert!(matches!(
            dispatch(negative_zero_id, &[NativeArg::Float(0.0)], &mut sink).unwrap(),
            NativeValue::Bool(false)
        ));
        assert!(matches!(
            dispatch(
                safe_integer_id,
                &[NativeArg::Float(9_007_199_254_740_991.0)],
                &mut sink
            )
            .unwrap(),
            NativeValue::Bool(true)
        ));
        assert!(matches!(
            dispatch(safe_integer_id, &[NativeArg::Float(1.5)], &mut sink).unwrap(),
            NativeValue::Bool(false)
        ));
        assert!(matches!(
            dispatch(
                safe_integer_id,
                &[NativeArg::Float(f64::INFINITY)],
                &mut sink
            )
            .unwrap(),
            NativeValue::Bool(false)
        ));
    }

    #[test]
    fn number_strict_statics_do_not_coerce() {
        let mut sink = TestSink;
        let (is_nan, _) = resolve("number", "isNaNStrict").unwrap();
        let (is_finite, _) = resolve("number", "isFiniteStrict").unwrap();
        let (is_integer, _) = resolve("number", "isIntegerStrict").unwrap();
        let (is_safe, _) = resolve("number", "isSafeIntegerStrict").unwrap();
        let string_any = zun_core::Any::string(0);
        assert!(matches!(
            dispatch(is_nan, &[NativeArg::Float(f64::NAN)], &mut sink).unwrap(),
            NativeValue::Bool(true)
        ));
        // A non-number answers `false` without coercion.
        assert!(matches!(
            dispatch(is_nan, &[NativeArg::Any(string_any)], &mut sink).unwrap(),
            NativeValue::Bool(false)
        ));
        assert!(matches!(
            dispatch(is_finite, &[NativeArg::Float(f64::INFINITY)], &mut sink).unwrap(),
            NativeValue::Bool(false)
        ));
        assert!(matches!(
            dispatch(is_integer, &[NativeArg::Float(4.0)], &mut sink).unwrap(),
            NativeValue::Bool(true)
        ));
        assert!(matches!(
            dispatch(is_integer, &[NativeArg::Float(4.5)], &mut sink).unwrap(),
            NativeValue::Bool(false)
        ));
        assert!(matches!(
            dispatch(
                is_safe,
                &[NativeArg::Float(9_007_199_254_740_992.0)],
                &mut sink
            )
            .unwrap(),
            NativeValue::Bool(false)
        ));
    }

    #[test]
    #[allow(clippy::approx_constant)] // 3.14 is literal test data, not an approximation of PI
    fn number_parse_statics_follow_js_semantics() {
        let mut sink = TestSink;
        let (parse_float, _) = resolve("number", "parseFloatPrefix").unwrap();
        let (parse_int, _) = resolve("number", "parseIntRadix").unwrap();
        assert!(matches!(
            dispatch(parse_float, &[NativeArg::Str("3.14abc")], &mut sink).unwrap(),
            NativeValue::Float(v) if v == 3.14
        ));
        assert!(matches!(
            dispatch(parse_float, &[NativeArg::Str("nope")], &mut sink).unwrap(),
            NativeValue::Float(v) if v.is_nan()
        ));
        assert!(matches!(
            dispatch(parse_int, &[NativeArg::Str("42"), NativeArg::Int(0)], &mut sink).unwrap(),
            NativeValue::Float(v) if v == 42.0
        ));
        assert!(matches!(
            dispatch(parse_int, &[NativeArg::Str("ff"), NativeArg::Int(16)], &mut sink).unwrap(),
            NativeValue::Float(v) if v == 255.0
        ));
        assert!(matches!(
            dispatch(parse_int, &[NativeArg::Str("0x1F"), NativeArg::Int(0)], &mut sink).unwrap(),
            NativeValue::Float(v) if v == 31.0
        ));
        assert!(matches!(
            dispatch(parse_int, &[NativeArg::Str("-10"), NativeArg::Int(2)], &mut sink).unwrap(),
            NativeValue::Float(v) if v == -2.0
        ));
    }

    #[test]
    #[allow(clippy::approx_constant)] // literals are test data
    fn number_parse_float_prefix_matches_longest_f64_prefix() {
        let mut sink = TestSink;
        let (parse_float, _) = resolve("number", "parseFloatPrefix").unwrap();
        let mut parse = |text: &str| match dispatch(
            parse_float,
            &[NativeArg::Str(text)],
            &mut sink,
        )
        .unwrap()
        {
            NativeValue::Float(value) => value,
            other => panic!("expected Float, got {other:?}"),
        };
        assert_eq!(parse("1.2e3x"), 1200.0);
        assert_eq!(parse("  -4.5"), -4.5);
        assert_eq!(parse(".5"), 0.5);
        assert_eq!(parse("1e"), 1.0);
        assert_eq!(parse("1e+"), 1.0);
        assert_eq!(parse("0x10"), 0.0);
        assert_eq!(parse("5.e3"), 5000.0);
        assert_eq!(parse("1.e"), 1.0);
        assert_eq!(parse("Infinity"), f64::INFINITY);
        assert_eq!(parse("-Infinity"), f64::NEG_INFINITY);
        assert_eq!(parse("3.14abc"), 3.14);
        assert!(parse("abc").is_nan());
        assert!(parse("").is_nan());
        assert!(parse(".").is_nan());
        assert!(parse("+").is_nan());
    }

    #[test]
    fn number_to_string_radix_renders_bases() {
        let mut sink = TestSink;
        let (to_string, _) = resolve("number", "toStringRadix").unwrap();
        assert!(matches!(
            dispatch(to_string, &[NativeArg::Float(255.0), NativeArg::Int(16)], &mut sink).unwrap(),
            NativeValue::Str(v) if v == "ff"
        ));
        assert!(matches!(
            dispatch(to_string, &[NativeArg::Float(10.0), NativeArg::Int(2)], &mut sink).unwrap(),
            NativeValue::Str(v) if v == "1010"
        ));
        assert!(matches!(
            dispatch(to_string, &[NativeArg::Float(255.0), NativeArg::Int(10)], &mut sink).unwrap(),
            NativeValue::Str(v) if v == "255"
        ));
        assert!(matches!(
            dispatch(to_string, &[NativeArg::Float(f64::INFINITY), NativeArg::Int(2)], &mut sink).unwrap(),
            NativeValue::Str(v) if v == "Infinity"
        ));
        assert!(dispatch(
            to_string,
            &[NativeArg::Float(1.0), NativeArg::Int(40)],
            &mut sink
        )
        .is_err());
    }

    #[test]
    fn math_rounding_matches_numeric_expectations() {
        let mut sink = TestSink;
        let (floor_id, _) = resolve("math", "floor").unwrap();
        let (ceil_id, _) = resolve("math", "ceil").unwrap();
        let (round_id, _) = resolve("math", "round").unwrap();
        assert!(
            matches!(dispatch(floor_id, &[NativeArg::Float(-1.2)], &mut sink).unwrap(), NativeValue::Float(v) if v == -2.0)
        );
        assert!(
            matches!(dispatch(ceil_id, &[NativeArg::Float(-1.2)], &mut sink).unwrap(), NativeValue::Float(v) if v == -1.0)
        );
        assert!(
            matches!(dispatch(round_id, &[NativeArg::Float(1.6)], &mut sink).unwrap(), NativeValue::Float(v) if v == 2.0)
        );
    }

    #[test]
    fn math_power_matches_numeric_expectations() {
        let (id, _) = resolve("math", "powNumber").expect("powNumber intrinsic");
        let mut sink = TestSink;
        let value = dispatch(
            id,
            &[NativeArg::Float(2.0), NativeArg::Float(3.0)],
            &mut sink,
        )
        .unwrap();
        assert!(matches!(value, NativeValue::Float(value) if value == 8.0));
    }

    #[test]
    fn math_trigonometry_matches_numeric_expectations() {
        let mut sink = TestSink;
        let (sin_id, _) = resolve("math", "sinNumber").unwrap();
        let (cos_id, _) = resolve("math", "cosNumber").unwrap();
        assert!(
            matches!(dispatch(sin_id, &[NativeArg::Float(0.0)], &mut sink).unwrap(), NativeValue::Float(value) if value == 0.0)
        );
        assert!(
            matches!(dispatch(cos_id, &[NativeArg::Float(0.0)], &mut sink).unwrap(), NativeValue::Float(value) if value == 1.0)
        );
    }

    #[test]
    fn math_exponential_and_logarithm_match_numeric_expectations() {
        let mut sink = TestSink;
        let (exp_id, _) = resolve("math", "expNumber").unwrap();
        let (log_id, _) = resolve("math", "logNumber").unwrap();
        assert!(
            matches!(dispatch(exp_id, &[NativeArg::Float(0.0)], &mut sink).unwrap(), NativeValue::Float(value) if value == 1.0)
        );
        assert!(
            matches!(dispatch(log_id, &[NativeArg::Float(1.0)], &mut sink).unwrap(), NativeValue::Float(value) if value == 0.0)
        );
    }

    #[test]
    fn math_tangent_and_atan2_match_numeric_expectations() {
        let mut sink = TestSink;
        let (tan_id, _) = resolve("math", "tanNumber").unwrap();
        let (atan2_id, _) = resolve("math", "atan2Number").unwrap();
        assert!(
            matches!(dispatch(tan_id, &[NativeArg::Float(0.0)], &mut sink).unwrap(), NativeValue::Float(value) if value == 0.0)
        );
        assert!(
            matches!(dispatch(atan2_id, &[NativeArg::Float(1.0), NativeArg::Float(0.0)], &mut sink).unwrap(), NativeValue::Float(value) if (value - std::f64::consts::FRAC_PI_2).abs() < 1e-12)
        );
    }

    #[test]
    fn math_hypot_matches_numeric_expectations() {
        let (id, _) = resolve("math", "hypotNumber").unwrap();
        let mut sink = TestSink;
        assert!(
            matches!(dispatch(id, &[NativeArg::Float(3.0), NativeArg::Float(4.0)], &mut sink).unwrap(), NativeValue::Float(value) if value == 5.0)
        );
    }

    struct TestSink;

    impl Sink for TestSink {
        fn println(&mut self, _: &str) {}
    }
}
