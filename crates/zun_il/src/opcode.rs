//! The ZIL master opcode table.
//!
//! Every fact the rest of the toolchain needs about an opcode — its byte value,
//! its mnemonic, and the shape of its inline operand — lives in the single
//! [`define_opcodes!`] invocation below. The macro expands to the [`Opcode`]
//! enum plus the lookup functions, so the assembler, disassembler, verifier, and
//! codegen importer all read from one source of truth. Adding an instruction
//! means adding one row here and nowhere else.
//!
//! ZIL is a stack machine: operands are consumed from and results pushed to an
//! evaluation stack. Opcodes reference types and members by metadata [`Token`],
//! never by byte offset, so object and method layout can change freely.
//!
//! [`Token`]: zun_metadata::Token

use zun_metadata::TableKind;

/// The shape of the bytes that follow an opcode in the instruction stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperandKind {
    /// No inline operand.
    None,
    /// A 32-bit signed immediate (little-endian).
    Imm32,
    /// A 64-bit signed immediate (little-endian).
    Imm64,
    /// A 64-bit IEEE-754 float immediate (little-endian bits).
    Float64,
    /// A 4-byte metadata token.
    Token,
    /// A metadata token followed by a signed 32-bit immediate.
    TokenImm32,
    /// A 2-byte local-variable slot index.
    Local,
    /// A 4-byte index into the module's string heap.
    StringRef,
    /// A 4-byte signed branch displacement, relative to the end of the
    /// instruction.
    Branch,
}

impl OperandKind {
    /// Number of inline bytes this operand kind occupies.
    pub const fn size(self) -> usize {
        match self {
            OperandKind::None => 0,
            OperandKind::Local => 2,
            OperandKind::Imm32
            | OperandKind::Token
            | OperandKind::Branch
            | OperandKind::StringRef => 4,
            OperandKind::Imm64 | OperandKind::Float64 => 8,
            OperandKind::TokenImm32 => 8,
        }
    }
}

/// Generate the [`Opcode`] enum and its lookup tables from a single list.
/// The net effect of an opcode on the evaluation stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackEffect {
    /// Pops `pops` values and pushes `pushes` values — both fixed.
    Fixed {
        /// Values consumed from the stack.
        pops: u8,
        /// Values produced onto the stack.
        pushes: u8,
    },
    /// Effect depends on a callee signature not known from the opcode alone
    /// (the call family). The verifier resolves arity from metadata.
    Call,
    /// Transfers control and does not fall through (`br`, `ret`).
    Terminator,
}

macro_rules! define_opcodes {
    ($(
        $(#[$meta:meta])*
        $name:ident = $byte:literal, $operand:ident, $mnemonic:literal, $effect:expr;
    )*) => {
        /// A ZIL instruction opcode. The discriminant is the on-disk byte value
        /// and is part of the format: never renumber an existing opcode.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub enum Opcode {
            $( $(#[$meta])* $name = $byte, )*
        }

        impl Opcode {
            /// Decode an opcode from its byte value.
            pub const fn from_byte(byte: u8) -> Option<Opcode> {
                match byte {
                    $( $byte => Some(Opcode::$name), )*
                    _ => None,
                }
            }

            /// The byte value this opcode encodes to.
            pub const fn to_byte(self) -> u8 {
                self as u8
            }

            /// The textual mnemonic used by the disassembler.
            pub const fn mnemonic(self) -> &'static str {
                match self {
                    $( Opcode::$name => $mnemonic, )*
                }
            }

            /// The inline operand shape this opcode expects.
            pub const fn operand(self) -> OperandKind {
                match self {
                    $( Opcode::$name => OperandKind::$operand, )*
                }
            }

            /// This opcode's effect on the evaluation stack.
            pub const fn stack_effect(self) -> StackEffect {
                match self {
                    $( Opcode::$name => $effect, )*
                }
            }

            /// Every opcode, in table order. Used by tests and tooling.
            pub const ALL: &'static [Opcode] = &[ $( Opcode::$name, )* ];
        }
    };
}

define_opcodes! {
    /// Do nothing.
    Nop = 0x00, None, "nop", StackEffect::Fixed { pops: 0, pushes: 0 };

    // --- constants ---
    /// Push a 32-bit integer constant.
    ConstI32 = 0x10, Imm32, "const.i32", StackEffect::Fixed { pops: 0, pushes: 1 };
    /// Push a 64-bit integer constant.
    ConstI64 = 0x11, Imm64, "const.i64", StackEffect::Fixed { pops: 0, pushes: 1 };
    /// Push a 64-bit float constant.
    ConstF64 = 0x12, Float64, "const.f64", StackEffect::Fixed { pops: 0, pushes: 1 };
    /// Push `null`. The `Imm32` operand is a [`NullKind`](crate::NullKind): `0`
    /// for the zero handle of a nullable class reference, `1` for the `null`
    /// value of an `any`. The front end knows which one it means, so the IL
    /// carries it rather than letting a tier guess from the surrounding code.
    /// Tier 0 pushes `Value::Null` either way; Tier 1 picks the representation.
    ConstNull = 0x13, Imm32, "const.null", StackEffect::Fixed { pops: 0, pushes: 1 };
    /// Push boolean true (as i32 1).
    ConstTrue = 0x14, None, "const.true", StackEffect::Fixed { pops: 0, pushes: 1 };
    /// Push boolean false (as i32 0).
    ConstFalse = 0x15, None, "const.false", StackEffect::Fixed { pops: 0, pushes: 1 };
    /// Push a string literal from the module string heap.
    ConstStr = 0x16, StringRef, "const.str", StackEffect::Fixed { pops: 0, pushes: 1 };

    // --- locals ---
    /// Push the value of a local slot.
    LoadLocal = 0x20, Local, "ldloc", StackEffect::Fixed { pops: 0, pushes: 1 };
    /// Pop and store into a local slot.
    StoreLocal = 0x21, Local, "stloc", StackEffect::Fixed { pops: 1, pushes: 0 };

    // --- stack ---
    /// Remove the top stack value.
    Pop = 0x28, None, "pop", StackEffect::Fixed { pops: 1, pushes: 0 };
    /// Duplicate the top stack value.
    Dup = 0x29, None, "dup", StackEffect::Fixed { pops: 1, pushes: 2 };

    // --- integer arithmetic (pop two, push one) ---
    /// Integer add.
    AddI32 = 0x30, None, "add.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Integer subtract.
    SubI32 = 0x31, None, "sub.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Integer multiply.
    MulI32 = 0x32, None, "mul.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Signed integer divide.
    DivI32 = 0x33, None, "div.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Signed integer remainder.
    RemI32 = 0x34, None, "rem.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Integer negate (pop one, push one).
    NegI32 = 0x35, None, "neg.i32", StackEffect::Fixed { pops: 1, pushes: 1 };

    // --- float arithmetic ---
    /// Float add.
    AddF64 = 0x40, None, "add.f64", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Float subtract.
    SubF64 = 0x41, None, "sub.f64", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Float multiply.
    MulF64 = 0x42, None, "mul.f64", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Float divide.
    DivF64 = 0x43, None, "div.f64", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Float remainder (JS `%` semantics).
    RemF64 = 0x44, None, "rem.f64", StackEffect::Fixed { pops: 2, pushes: 1 };

    /// Convert the numeric value on top of the stack to another numeric kind
    /// (width/signedness/float), encoded in the immediate. Covers the `as`
    /// operator and implicit narrowing on store.
    Conv = 0x45, Imm32, "conv", StackEffect::Fixed { pops: 1, pushes: 1 };

    // --- strings ---
    /// String concatenation (pop two strings, push one).
    Concat = 0x48, None, "concat", StackEffect::Fixed { pops: 2, pushes: 1 };

    // --- comparison (pop two, push i32 0/1) ---
    /// Equal.
    CmpEq = 0x50, None, "cmp.eq", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Not equal.
    CmpNe = 0x51, None, "cmp.ne", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Signed less-than.
    CmpLt = 0x52, None, "cmp.lt", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Signed less-than-or-equal.
    CmpLe = 0x53, None, "cmp.le", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Signed greater-than.
    CmpGt = 0x54, None, "cmp.gt", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Signed greater-than-or-equal.
    CmpGe = 0x55, None, "cmp.ge", StackEffect::Fixed { pops: 2, pushes: 1 };

    // --- control flow ---
    /// Unconditional branch.
    Branch = 0x60, Branch, "br", StackEffect::Terminator;
    /// Branch if the popped value is non-zero.
    BranchTrue = 0x61, Branch, "br.true", StackEffect::Fixed { pops: 1, pushes: 0 };
    /// Branch if the popped value is zero.
    BranchFalse = 0x62, Branch, "br.false", StackEffect::Fixed { pops: 1, pushes: 0 };
    /// Return, popping the return value if the method has one.
    Ret = 0x63, None, "ret", StackEffect::Terminator;
    /// Throw the exception object on top of the evaluation stack.
    Throw = 0x84, None, "throw", StackEffect::Terminator;
    /// Rethrow the current exception after executing a finally handler.
    Rethrow = 0x85, None, "rethrow", StackEffect::Terminator;

    // --- objects and calls (operand is a metadata token) ---
    /// Allocate an object and run its constructor.
    NewObj = 0x70, Token, "newobj", StackEffect::Call;
    /// Load an object field.
    LoadField = 0x71, Token, "ldfld", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Store an object field, leaving the stored value on the stack so a field
    /// assignment can be used as an expression.
    StoreField = 0x72, Token, "stfld", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Load a class-static field by metadata token.
    LoadStatic = 0x92, Token, "ldsfld", StackEffect::Fixed { pops: 0, pushes: 1 };
    /// Store a class-static field, leaving the value on the stack.
    StoreStatic = 0x93, Token, "stsfld", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Direct (static / non-virtual) call.
    Call = 0x73, Token, "call", StackEffect::Call;
    /// Virtual / interface call.
    CallVirt = 0x74, Token, "callvirt", StackEffect::Call;
    /// Call a runtime builtin by id. Phase-1 scaffolding: builtins move to
    /// `zun_core` MemberRefs once the std exists.
    CallBuiltin = 0x75, Imm32, "call.builtin", StackEffect::Call;
    /// Box a typed value into the dynamic Any representation.
    BoxAny = 0x76, None, "box.any", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Unbox an Any value. The `Imm32` operand is the [`crate::JitKind`] byte
    /// (`JitKind::to_byte`) of the unboxed value, or `JitKind::Other` (255) when the
    /// producer does not know it. Tier 0 ignores it (its stack is tagged); Tier 1 types
    /// its slot with it, coercing a number as Tier 0's `conv` does, keeping the `any`
    /// for `Other`, and declining to lower the kinds whose mismatch it cannot answer
    /// the way Tier 0 does.
    UnboxAny = 0x77, Imm32, "unbox.any", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Allocate an object backed by a dynamic property dictionary.
    NewDynamic = 0x78, None, "new.dynamic", StackEffect::Fixed { pops: 0, pushes: 1 };
    /// Load the per-realm global singleton.
    RealmGlobal = 0x94, None, "realm.global", StackEffect::Fixed { pops: 0, pushes: 1 };
    /// Load a dynamic property by its module string-heap name.
    LoadDynamic = 0x79, StringRef, "lddyn", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Store an Any value in a dynamic property, leaving it on the stack.
    StoreDynamic = 0x7A, StringRef, "stdyn", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Load a dynamic property whose name is supplied on the evaluation stack.
    LoadDynamicValue = 0x8F, None, "lddyn.value", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Store an Any value using a property name supplied on the evaluation stack.
    StoreDynamicValue = 0x90, None, "stdyn.value", StackEffect::Fixed { pops: 3, pushes: 1 };
    /// Check an object reference against a metadata type and preserve it.
    CastClass = 0x91, Token, "castclass", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Allocate a managed array with a length popped from the stack.
    NewArray = 0x7B, None, "newarray", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Load an array element; stack order is array, index.
    LoadArray = 0x7C, None, "ldelem", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Store an array element; stack order is array, index, value.
    StoreArray = 0x7D, None, "stelem", StackEffect::Fixed { pops: 3, pushes: 1 };
    /// Read the length of a managed array.
    ArrayLength = 0x7E, None, "arraylen", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Remove and return the last element of a managed array.
    ArrayPop = 0x7F, None, "arraypop", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Append a value and return the new length of a managed array.
    ArrayPush = 0x80, None, "arraypush", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Load a top-level function handle without invoking it.
    LoadFunction = 0x81, Token, "ldftn", StackEffect::Fixed { pops: 0, pushes: 1 };
    /// Build a closure handle from a managed environment and method token.
    MakeClosure = 0x83, Token, "mkclosure", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Invoke a function handle with the signature named by the operand.
    CallIndirect = 0x82, Token, "call.indirect", StackEffect::Call;
    /// Invoke a rest-parameter function with an explicit argument count.
    CallRest = 0x86, TokenImm32, "call.rest", StackEffect::Call;
    /// Invoke a rest-parameter function with an array of arguments.
    CallRestArray = 0x87, Token, "call.rest.array", StackEffect::Call;
    /// Invoke a rest-parameter function with fixed arguments and an array.
    CallRestArrayFixed = 0x88, TokenImm32, "call.rest.array.fixed", StackEffect::Call;
    /// Virtually invoke a rest-parameter method with an explicit argument count.
    CallVirtRest = 0x89, TokenImm32, "callvirt.rest", StackEffect::Call;
    /// Virtually invoke a zero-fixed-parameter rest method with an array.
    CallVirtRestArray = 0x8A, Token, "callvirt.rest.array", StackEffect::Call;
    /// Virtually invoke a rest method with fixed arguments and an array.
    CallVirtRestArrayFixed = 0x8B, TokenImm32, "callvirt.rest.array.fixed", StackEffect::Call;
    /// Invoke a function value with an explicit argument count for its rest parameter.
    CallIndirectRest = 0x8C, TokenImm32, "call.indirect.rest", StackEffect::Call;
    /// Suspend on a managed Promise and produce its settled result.
    ///
    /// This opcode is reserved for async state-machine lowering. The parser
    /// and semantic checker must not emit it until continuation metadata and
    /// interpreter resumption are available.
    Await = 0x8D, None, "await", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Suspend a generator and publish the value on its iterator result.
    ///
    /// The state-machine lowering owns resumption metadata; ordinary source
    /// functions are rejected before this opcode can be emitted.
    Yield = 0x8E, None, "yield", StackEffect::Fixed { pops: 1, pushes: 0 };
    /// Dynamically import a module: pops a string specifier, pushes a Promise that
    /// resolves to the module namespace object (or rejects if it cannot be loaded).
    ///
    /// Async and dynamic, so it is Tier 0 only; the JIT importer never lists it.
    ImportDynamic = 0x95, None, "import.dynamic", StackEffect::Fixed { pops: 1, pushes: 1 };

    // --- float math machine ops (PLAN.md §3, criterion (d)) ---
    //
    // Each of these lowers to exactly one Cranelift instruction, so the
    // operation is an instruction in the JIT rather than a libcall. They are
    // *semantic* intrinsics: the Tier 0 interpreter implements the identical
    // result, and the equivalence suite pins that down at the edges (NaN, ±0,
    // ±Infinity) where the two paths are most likely to diverge.
    //
    // Only operations whose JS semantics match an IEEE-754 primitive exactly
    // belong here. `Math.round` (JS rounds halves toward +Infinity, while the
    // machine `nearest` rounds halves to even) and `Math.sign` (a comparison
    // chain, not an instruction) are deliberately absent and stay on the
    // native path, as do the transcendentals, which go to libm.
    /// Square root of the float on top of the stack (IEEE-754; NaN for a
    /// negative operand).
    SqrtF64 = 0x96, None, "sqrt.f64", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Absolute value: clears the sign bit.
    AbsF64 = 0x97, None, "abs.f64", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Float negate: flips the sign bit (so `-(-0.0)` is `+0.0` and `-NaN` is
    /// still NaN).
    NegF64 = 0x98, None, "neg.f64", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Round toward -Infinity.
    FloorF64 = 0x99, None, "floor.f64", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Round toward +Infinity.
    CeilF64 = 0x9A, None, "ceil.f64", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Round toward zero.
    TruncF64 = 0x9B, None, "trunc.f64", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Lesser of two floats, IEEE-754 2019 `minimum`: NaN propagates and
    /// `-0.0` is less than `+0.0`, which is exactly `Math.min`.
    MinF64 = 0x9C, None, "min.f64", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Greater of two floats, IEEE-754 2019 `maximum`: NaN propagates and
    /// `+0.0` is greater than `-0.0`, which is exactly `Math.max`.
    MaxF64 = 0x9D, None, "max.f64", StackEffect::Fixed { pops: 2, pushes: 1 };

    // --- integer math machine ops (PLAN.md §3, criterion (d)) ---
    //
    // Width- and signedness-generic, like the integer arithmetic above: the
    // operand's numeric kind decides whether `min`/`max` compare signed or
    // unsigned, and how wide the bit-counting ops consider their operand to
    // be. `clz` of `1u8` is 7, not 63.
    /// Lesser of two integers, compared according to the operand kind's
    /// signedness.
    MinI32 = 0x9E, None, "min.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Greater of two integers, compared according to the operand kind's
    /// signedness.
    MaxI32 = 0x9F, None, "max.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Count leading zero bits within the operand kind's width.
    ClzI32 = 0xA0, None, "clz.i32", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Count trailing zero bits within the operand kind's width; a zero
    /// operand yields the full width.
    CtzI32 = 0xA1, None, "ctz.i32", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Count set bits within the operand kind's width.
    PopcntI32 = 0xA2, None, "popcnt.i32", StackEffect::Fixed { pops: 1, pushes: 1 };

    // These two are machine ops without being single instructions: no ISA has
    // JS's rounding rule or signum, so each lowers to a short branchless
    // sequence rather than a libm call.
    /// `Math.round`: round half toward +Infinity, preserving the sign of a
    /// zero result. Note this is *not* the machine `nearest`, which rounds
    /// halves to even — `round(2.5)` is 3, not 2.
    RoundF64 = 0xA3, None, "round.f64", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// `Math.sign`: -1, -0, +0, 1, or NaN. Zeros and NaN pass through with
    /// their sign intact.
    SignF64 = 0xA4, None, "sign.f64", StackEffect::Fixed { pops: 1, pushes: 1 };

    // --- integer bitwise, shift, and exponent machine ops ---
    //
    // Width- and signedness-generic like the integer arithmetic above: the
    // result kind comes from the operands (which sema guarantees match) and the
    // value wraps to that width. `shr.i32` is arithmetic for a signed operand
    // kind and logical for an unsigned one; `ushr.i32` is always logical. Shift
    // amounts are masked to the operand kind's bit width (`& 31` for i32),
    // matching Cranelift's shift semantics. None of these can throw, so all are
    // JIT-eligible and must agree with Tier 0 on the equivalence suite.
    /// Bitwise AND.
    AndI32 = 0xA5, None, "and.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Bitwise OR.
    OrI32 = 0xA6, None, "or.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Bitwise XOR.
    XorI32 = 0xA7, None, "xor.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Bitwise NOT (one's complement), width-generic.
    NotI32 = 0xA8, None, "not.i32", StackEffect::Fixed { pops: 1, pushes: 1 };
    /// Left shift; amount masked to the operand kind's width.
    ShlI32 = 0xA9, None, "shl.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Right shift: arithmetic for a signed operand kind, logical for unsigned.
    ShrI32 = 0xAA, None, "shr.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Unsigned/logical right shift (JS `>>>`), regardless of operand kind.
    UShrI32 = 0xAB, None, "ushr.i32", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// Integer exponentiation `a ** b`, wrapping to the operand kind. A negative
    /// exponent yields 1 (the empty product); exactness is pinned by the
    /// equivalence suite.
    PowI32 = 0xAC, None, "pow.i32", StackEffect::Fixed { pops: 2, pushes: 1 };

    /// Push `undefined` (an `Any` with the Void tag). Used to give `void x` a
    /// value after its operand is evaluated and discarded. Tier 0 only: the
    /// typed JIT does not list it, so a method using it stays on the interpreter.
    ConstUndef = 0xAD, None, "const.undef", StackEffect::Fixed { pops: 0, pushes: 1 };

    /// Invoke a dynamic function value (e.g. a `bind` result) with an explicit
    /// argument count N (the `Imm32` operand). Pops N arguments and the callee
    /// handle; pushes the result. Tier 0 only: not JIT-eligible, so a method
    /// using it stays on the interpreter.
    CallIndirectN = 0xAE, Imm32, "call.indirect.n", StackEffect::Call;
    /// Marker emitted as the first instruction of an `async` function body. It
    /// has no stack effect; the interpreter recognises it at method entry and
    /// runs the body as a generator-style coroutine driven by the microtask
    /// queue, returning a Promise to the caller. Tier 0 only (the JIT's
    /// whitelist never lists it, so such a method stays on the interpreter).
    AsyncStart = 0xAF, None, "async.start", StackEffect::Fixed { pops: 0, pushes: 0 };
    /// Marker emitted as the first instruction of an `async function*` body.
    /// Calling such a function creates an async-generator object (a prelude
    /// wrapper over the underlying coroutine) instead of running the body.
    AsyncGenStart = 0xB0, None, "async.gen.start", StackEffect::Fixed { pops: 0, pushes: 0 };
    /// Give the object of a literal (`{ name: value }`) the property named by
    /// the operand, leaving the value on the stack. It defines an own property,
    /// where `stdyn` assigns and may run a setter the object inherits. Tier 0
    /// only, as `new.dynamic` is.
    InitDynamic = 0xB1, StringRef, "stdyn.init", StackEffect::Fixed { pops: 2, pushes: 1 };
    /// `stdyn.init` for a computed key (`{ [key]: value }`), which is on the
    /// stack between the object and the value.
    InitDynamicValue = 0xB2, None, "stdyn.init.value", StackEffect::Fixed { pops: 3, pushes: 1 };
}

/// Which metadata tables a token operand may name, and where a null token is a
/// sanctioned sentinel.
///
/// This lives beside the master table rather than in the verifier so there is
/// one answer, read by whoever needs it. It is *not* a second copy of the
/// opcode's arity or operand decoding: the operand kind still comes from the
/// row, and `token_tables_agree_with_operand_kind` pins the two together.
impl Opcode {
    /// The metadata tables a token operand of this opcode is allowed to name.
    ///
    /// Empty for an opcode that carries no token. The sets are deliberately the
    /// union of the "def" and "ref" tables for each family: `zun_ilgen` emits
    /// the def form, and the module linker rewrites a cross-module reference
    /// into the ref form.
    pub const fn token_tables(self) -> &'static [TableKind] {
        use Opcode::*;
        const TYPES: &[TableKind] = &[TableKind::TypeDef, TableKind::TypeRef];
        const FIELDS: &[TableKind] = &[TableKind::FieldDef, TableKind::MemberRef];
        const METHODS: &[TableKind] = &[TableKind::MethodDef, TableKind::MemberRef];
        match self {
            NewObj | CastClass => TYPES,
            LoadField | StoreField | LoadStatic | StoreStatic => FIELDS,
            Call | CallVirt | LoadFunction | MakeClosure | CallIndirect | CallRest
            | CallRestArray | CallRestArrayFixed | CallVirtRest | CallVirtRestArray
            | CallVirtRestArrayFixed | CallIndirectRest => METHODS,
            _ => &[],
        }
    }

    /// Whether a token with RID 0 ("null token") is a sanctioned sentinel for
    /// this opcode rather than a dangling reference.
    ///
    /// The indirect-call family uses it for an erased dynamic callee: `zun_ilgen`
    /// emits `Token::null(MethodDef)` for `DYNAMIC_FUNCTION`/`DYNAMIC_PREDICATE`
    /// and `Token::null(MemberRef)` for `DYNAMIC_REDUCER`, and
    /// `zun_module::resolve_call_effect` gives the null form its own arity.
    pub const fn allows_null_token(self) -> bool {
        matches!(self, Opcode::CallIndirect | Opcode::CallIndirectRest)
    }

    /// The host helper Tier 1 calls to execute this opcode, when it has one.
    ///
    /// This is the ZIL answer to the CLR's `inc/jithelpers.h`: one table saying
    /// which runtime entry point implements an opcode the code generator does
    /// not open-code. Before it, an opcode with no inline lowering was simply
    /// absent from `zun_codegen`'s allowlist and **pinned the whole method to
    /// Tier 0** — 21 of the 102 opcodes did. The CLR instead compiles every
    /// method and calls a helper for whatever it does not open-code
    /// (`vm/tieredcompilation.cpp:44-49`: back out of the *optimization*, not
    /// out of the execution engine).
    ///
    /// It lives beside the master table, like [`Opcode::token_tables`], so that
    /// the fact is written once and read by the importer and by eligibility;
    /// `host_helper_agrees_with_the_row` pins it to the row's stack effect.
    pub const fn host_helper(self) -> Option<HostHelper> {
        match self {
            // `new.dynamic` has a working helper (`zun_jit_new_dynamic`, which
            // calls `heap.alloc_dynamic()`, the body of Tier 0's own arm) and is
            // deliberately **not** given a row, because enabling it was measured
            // to make the workload it unpins 2.65x slower.
            //
            // Release build, 2 000 000 iterations of
            // `const o = {}; o.x = i; total = total + o.x;` in a hot loop:
            // 2612-2635 ms refused (`[jit] ... stays interpreted: opcode not
            // lowered: NewDynamic`) against 6887-7029 ms compiled. The loop
            // becoming eligible routes its `stdyn`/`lddyn` through
            // `zun_jit_dyn_access` — a bridge round-trip into the interpreter —
            // in place of Tier 0's inline `try_store_dynamic_fast` /
            // `try_load_dynamic_fast`, which answer an own data property without
            // publishing an activation at all. It is not the helper's safepoint:
            // removing the frame publication changed nothing (6775-6932 ms).
            //
            // So the gain is behind an *inline* dynamic-access path in Tier 1
            // (the shape test / inline cache that `translate/dynamic.rs` calls a
            // later stage), not behind this opcode. Re-enabling it is this
            // commented row plus `"zun_jit_new_dynamic"` in
            // `thunks::host::host_thunk_address`.
            //
            // Opcode::NewDynamic => Some(HostHelper {
            //     symbol: "zun_jit_new_dynamic",
            //     result: HelperResult::Object,
            //     may_gc: true,
            //     may_throw: false,
            // }),
            // `heap.global_object()`: a per-realm singleton, which the first
            // call allocates (`zun_gc`'s `global_object` falls through to
            // `alloc_dynamic`), so this collects like `new.dynamic`. Cannot
            // throw.
            Opcode::RealmGlobal => Some(HostHelper {
                symbol: "zun_jit_realm_global",
                result: HelperResult::Object,
                may_gc: true,
                may_throw: false,
            }),
            _ => None,
        }
    }
}

/// What calling an opcode's host helper costs and yields, read by the Tier 1
/// importer's generic helper-call path (`zun_codegen::translate::host_helper`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostHelper {
    /// The `extern "C"` symbol the generated code calls. Registered by the JIT
    /// (and resolved by name in an AOT image) next to the other `zun_jit_*`
    /// thunks.
    ///
    /// Its signature is **fixed, not derived from the fields below**:
    /// `extern "C" fn(caller_sp: usize, caller_fp: usize) -> R`, where `R` is
    /// `i64` for [`HelperResult::Object`] and nothing for
    /// [`HelperResult::None`]. Making the arguments conditional on `may_gc`
    /// once produced a call site that passed none to a thunk that read two, and
    /// the process segfaulted; no compiler can see across this boundary, so the
    /// shape is the same for every row.
    pub symbol: &'static str,
    /// What the helper leaves on the evaluation stack.
    pub result: HelperResult,
    /// Whether the helper can run a collection. When set, the call site passes
    /// its `sp`/`fp` so the collector sees this compiled frame, and every
    /// managed reference live across the call needs a stack map.
    pub may_gc: bool,
    /// Whether the helper can leave a pending exception. When set, the call site
    /// emits the post-call pending check and routes a throw like a callee's.
    pub may_throw: bool,
}

/// The evaluation-stack result of a host helper. Only the shapes the generic
/// Tier 1 path actually lowers are listed: a new variant is a deliberate
/// extension of that path, not something a new table row can assume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperResult {
    /// Pushes nothing.
    None,
    /// Pushes one managed object reference (`JitKind::Object`).
    Object,
}

impl HelperResult {
    /// How many evaluation-stack entries this result occupies.
    pub const fn pushes(self) -> u8 {
        match self {
            HelperResult::None => 0,
            HelperResult::Object => 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Opcode, OperandKind};

    /// An opcode carries a token exactly when it declares the tables that token
    /// may name. Without this the two could drift and a new token-bearing opcode
    /// would be admitted with no existence check at all.
    #[test]
    fn token_tables_agree_with_operand_kind() {
        for &op in Opcode::ALL {
            let carries_token = matches!(
                op.operand(),
                OperandKind::Token | OperandKind::TokenImm32
            );
            assert_eq!(
                carries_token,
                !op.token_tables().is_empty(),
                "{}: operand {:?} but token_tables() {:?}",
                op.mnemonic(),
                op.operand(),
                op.token_tables()
            );
        }
    }

    /// A host helper's declared result must match the row's stack effect, and
    /// the generic Tier 1 path only lowers the shape it was written for: a
    /// nullary producer with no inline operand. Anything else must extend
    /// `zun_codegen::translate::host_helper` in the same change, so this test
    /// fails the moment a row declares a helper the importer cannot call.
    #[test]
    fn host_helper_agrees_with_the_row() {
        let mut symbols = std::collections::HashSet::new();
        for &op in Opcode::ALL {
            let Some(helper) = op.host_helper() else {
                continue;
            };
            assert!(
                symbols.insert(helper.symbol),
                "{}: duplicate helper symbol {}",
                op.mnemonic(),
                helper.symbol
            );
            assert!(
                helper.symbol.starts_with("zun_jit_"),
                "{}: helper {} is not a zun_jit_* thunk",
                op.mnemonic(),
                helper.symbol
            );
            assert_eq!(
                op.operand(),
                OperandKind::None,
                "{}: the generic helper path passes no inline operand",
                op.mnemonic()
            );
            match op.stack_effect() {
                super::StackEffect::Fixed { pops, pushes } => {
                    assert_eq!(
                        pops,
                        0,
                        "{}: the generic helper path marshals no operands",
                        op.mnemonic()
                    );
                    assert_eq!(
                        pushes,
                        helper.result.pushes(),
                        "{}: row pushes {} but the helper yields {:?}",
                        op.mnemonic(),
                        pushes,
                        helper.result
                    );
                }
                other => panic!("{}: a helper needs a fixed effect, not {other:?}", op.mnemonic()),
            }
        }
    }

    /// A null token is sanctioned only where a real sentinel exists.
    #[test]
    fn only_indirect_calls_sanction_a_null_token() {
        let sanctioned: Vec<&str> = Opcode::ALL
            .iter()
            .filter(|op| op.allows_null_token())
            .map(|op| op.mnemonic())
            .collect();
        assert_eq!(sanctioned, ["call.indirect", "call.indirect.rest"]);
    }

    #[test]
    fn byte_roundtrip_for_all() {
        for &op in Opcode::ALL {
            assert_eq!(Opcode::from_byte(op.to_byte()), Some(op));
        }
    }

    #[test]
    fn byte_values_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for &op in Opcode::ALL {
            assert!(seen.insert(op.to_byte()), "duplicate byte for {op:?}");
        }
    }

    #[test]
    fn mnemonics_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for &op in Opcode::ALL {
            assert!(
                seen.insert(op.mnemonic()),
                "duplicate mnemonic {}",
                op.mnemonic()
            );
        }
    }

    #[test]
    fn unknown_byte_is_none() {
        assert_eq!(Opcode::from_byte(0xFF), None);
    }

    #[test]
    fn operand_sizes() {
        assert_eq!(Opcode::Nop.operand(), OperandKind::None);
        assert_eq!(Opcode::ConstI64.operand().size(), 8);
        assert_eq!(Opcode::Call.operand().size(), 4);
        assert_eq!(Opcode::CallRest.operand().size(), 8);
        assert_eq!(Opcode::LoadLocal.operand().size(), 2);
    }
}
