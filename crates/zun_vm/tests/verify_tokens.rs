//! Module-level verification checks that a token operand names a live row.
//!
//! Before this, `zun_verify::ErrorKind` had no token variant at all and the
//! only token checked anywhere was a handler's catch type. A `ldfld`, `call` or
//! `newobj` whose token named a row past the end of its table verified, and the
//! interpreter and the JIT both trusted it. The compiler never emits such a
//! token, so these bodies are built by hand.

use zun_il::{encode, Instruction, Opcode, Operand};
use zun_metadata::{BlobIndex, FieldDef, MethodDef, TableKind, Token};
use zun_module::{write_body_with_handlers, write_closure_body_with_handlers, Module};
use zun_verify::ErrorKind;

/// A module with one method whose body is `instrs`, and `field_rows` FieldDef
/// rows. It defines no TypeDefs, so any type token is dangling.
fn module_with(instrs: &[Instruction], field_rows: u32) -> Module {
    let mut code = Vec::new();
    for instr in instrs {
        encode(instr, &mut code);
    }
    let mut module = Module::new();
    let offset = write_body_with_handlers(&mut module.code, 1, 0, false, 0, &[], &code, &[]);
    for index in 0..field_rows {
        let name = module.strings.intern(&format!("field{index}"));
        module.tables.add_field_def(FieldDef {
            name,
            signature: BlobIndex(0),
            kind: 0,
            is_static: true,
            is_private: false,
        });
    }
    let name = module.strings.intern("f");
    module.tables.add_method_def(MethodDef {
        name,
        signature: BlobIndex(0),
        body_offset: offset,
        is_static: true,
    });
    module
}

/// `ldsfld` of FieldDef rid 1 when one field row exists: nothing to complain
/// about. The control for every rejection below.
#[test]
fn a_static_field_token_that_names_a_row_verifies() {
    let module = module_with(
        &[
            Instruction::new(
                Opcode::LoadStatic,
                Operand::Token(Token::new(TableKind::FieldDef, 1)),
            ),
            Instruction::simple(Opcode::Pop),
            Instruction::simple(Opcode::Ret),
        ],
        1,
    );
    assert_eq!(zun_vm::verify_module(&module), Ok(()));
}

/// The negative case this check exists for: rid 2 when the field table has one
/// row. This body verified before.
#[test]
fn a_field_token_past_the_end_of_the_table_is_rejected() {
    let module = module_with(
        &[
            Instruction::new(
                Opcode::LoadStatic,
                Operand::Token(Token::new(TableKind::FieldDef, 2)),
            ),
            Instruction::simple(Opcode::Pop),
            Instruction::simple(Opcode::Ret),
        ],
        1,
    );
    let error = zun_vm::verify_module(&module).expect_err("a dangling field token must not verify");
    assert_eq!(
        error.error.kind,
        ErrorKind::BadToken {
            table: Some(TableKind::FieldDef as u8),
            rid: 2,
        }
    );
}

/// A `newobj` naming a TypeDef in a module that defines no types.
#[test]
fn a_type_token_in_a_module_without_types_is_rejected() {
    let module = module_with(
        &[
            Instruction::new(
                Opcode::NewObj,
                Operand::Token(Token::new(TableKind::TypeDef, 1)),
            ),
            Instruction::simple(Opcode::Pop),
            Instruction::simple(Opcode::Ret),
        ],
        0,
    );
    let error = zun_vm::verify_module(&module).expect_err("a dangling type token must not verify");
    assert_eq!(
        error.error.kind,
        ErrorKind::BadToken {
            table: Some(TableKind::TypeDef as u8),
            rid: 1,
        }
    );
}

/// A token of the wrong table for its opcode: `newobj` takes a type, not a
/// field, even when that field row exists.
#[test]
fn a_token_of_the_wrong_table_for_its_opcode_is_rejected() {
    let module = module_with(
        &[
            Instruction::new(
                Opcode::NewObj,
                Operand::Token(Token::new(TableKind::FieldDef, 1)),
            ),
            Instruction::simple(Opcode::Pop),
            Instruction::simple(Opcode::Ret),
        ],
        1,
    );
    let error = zun_vm::verify_module(&module).expect_err("a field token is not a type token");
    assert_eq!(
        error.error.kind,
        ErrorKind::BadToken {
            table: Some(TableKind::FieldDef as u8),
            rid: 1,
        }
    );
}

/// The sanctioned sentinel, through the real module path: `call.indirect` with
/// RID 0 is the erased dynamic callee and must keep verifying.
#[test]
fn call_indirect_with_a_null_token_still_verifies() {
    let module = module_with(
        &[
            Instruction::new(Opcode::ConstI32, Operand::Imm32(0)),
            Instruction::new(Opcode::ConstI32, Operand::Imm32(0)),
            Instruction::new(
                Opcode::CallIndirect,
                Operand::Token(Token::null(TableKind::MethodDef)),
            ),
            Instruction::simple(Opcode::Pop),
            Instruction::simple(Opcode::Ret),
        ],
        0,
    );
    assert_eq!(zun_vm::verify_module(&module), Ok(()));
}

/// A null token where no sentinel is sanctioned: `stsfld` must reject it.
#[test]
fn a_null_field_token_is_rejected() {
    let module = module_with(
        &[
            Instruction::new(Opcode::ConstI32, Operand::Imm32(0)),
            Instruction::new(
                Opcode::StoreStatic,
                Operand::Token(Token::null(TableKind::FieldDef)),
            ),
            Instruction::simple(Opcode::Pop),
            Instruction::simple(Opcode::Ret),
        ],
        1,
    );
    let error = zun_vm::verify_module(&module).expect_err("a null field token must not verify");
    assert_eq!(
        error.error.kind,
        ErrorKind::BadToken {
            table: Some(TableKind::FieldDef as u8),
            rid: 0,
        }
    );
}

// ---------------------------------------------------------------------------
// The arity of a concrete-token `call.indirect` at a closure method.
// ---------------------------------------------------------------------------

/// Build a module whose method 1 is a closure method with `param_count`
/// declared parameters (local 0 the environment when `closure_env`), and whose
/// method 2 pushes a function value plus `pushed_args` arguments and calls it
/// through a concrete token naming method 1.
///
/// `ldftn` stands in for the function value: the verifier is height-only and
/// does not type stack operands, so what matters here is how many operands the
/// call consumes, not where the handle came from.
fn closure_call_module(param_count: u16, closure_env: bool, pushed_args: u16) -> Module {
    let mut module = Module::new();
    let kinds = vec![0u8; param_count as usize];
    // The target needs a body that returns a value, because the caller below
    // pops the call's result. An empty body made every fixture in this group
    // fail with `FallsOffEnd` before the height check it exists to make was
    // ever reached -- which is how they shipped green-looking and red.
    let mut target_code = Vec::new();
    for instr in [
        Instruction::new(Opcode::ConstI32, Operand::Imm32(0)),
        Instruction::simple(Opcode::Ret),
    ] {
        encode(&instr, &mut target_code);
    }
    let target = if closure_env {
        write_closure_body_with_handlers(
            &mut module.code,
            param_count,
            param_count,
            true,
            0,
            &kinds,
            &target_code,
            &[],
        )
    } else {
        write_body_with_handlers(
            &mut module.code,
            param_count,
            param_count,
            true,
            0,
            &kinds,
            &target_code,
            &[],
        )
    };
    let name = module.strings.intern("target");
    module.tables.add_method_def(MethodDef {
        name,
        signature: BlobIndex(0),
        body_offset: target,
        is_static: true,
    });

    let mut instrs = vec![Instruction::new(
        Opcode::LoadFunction,
        Operand::Token(Token::new(TableKind::MethodDef, 1)),
    )];
    for _ in 0..pushed_args {
        instrs.push(Instruction::new(Opcode::ConstI32, Operand::Imm32(0)));
    }
    instrs.push(Instruction::new(
        Opcode::CallIndirect,
        Operand::Token(Token::new(TableKind::MethodDef, 1)),
    ));
    instrs.push(Instruction::simple(Opcode::Pop));
    instrs.push(Instruction::simple(Opcode::Ret));
    let mut code = Vec::new();
    for instr in &instrs {
        encode(instr, &mut code);
    }
    let caller = write_body_with_handlers(&mut module.code, 0, 0, false, 0, &[], &code, &[]);
    let name = module.strings.intern("caller");
    module.tables.add_method_def(MethodDef {
        name,
        signature: BlobIndex(0),
        body_offset: caller,
        is_static: true,
    });
    module
}

/// Valid: a closure method declaring `env + one argument` is called with the
/// handle and **one** argument. The function value supplies local 0, so the
/// call site pushes `param_count - 1` arguments.
#[test]
fn a_concrete_closure_call_verifies_without_pushing_the_environment() {
    let module = closure_call_module(2, true, 1);
    assert_eq!(zun_vm::verify_module(&module), Ok(()));
}

/// Invalid: the same closure method called as though the environment were a
/// stack operand. Pushing the handle and two arguments leaves one operand
/// unconsumed, which `ret` reports as the wrong return height.
///
/// This is the fixture that pins the convention. Had the arity been defined the
/// other way — the call site pushing the environment — this program would be
/// the valid one and the test above would fail. The environment is not
/// available at a call site at all: it lives inside the function value.
#[test]
fn a_concrete_closure_call_that_also_pushes_an_environment_is_rejected() {
    let module = closure_call_module(2, true, 2);
    let error =
        zun_vm::verify_module(&module).expect_err("pushing the environment must not verify");
    assert!(
        matches!(
            error.error.kind,
            ErrorKind::BadReturnHeight { .. } | ErrorKind::StackMismatch { .. }
        ),
        "expected a height complaint, got {:?}",
        error.error.kind
    );
}

/// Invalid: a closure method called with too few arguments underflows, so the
/// relaxed arity is not simply "anything goes".
#[test]
fn a_concrete_closure_call_with_too_few_arguments_underflows() {
    let module = closure_call_module(3, true, 1);
    let error = zun_vm::verify_module(&module).expect_err("too few arguments must not verify");
    assert_eq!(error.error.kind, ErrorKind::StackUnderflow);
}

/// The control: the identical body at a method *without* the flag needs the
/// full `param_count` arguments. One flag bit is the whole difference between
/// these two, which is what makes the shape decidable from the module alone.
#[test]
fn the_same_call_at_a_non_closure_method_needs_every_parameter() {
    assert_eq!(zun_vm::verify_module(&closure_call_module(2, false, 2)), Ok(()));
    let error = zun_vm::verify_module(&closure_call_module(2, false, 1))
        .expect_err("a non-closure method still needs every argument");
    assert_eq!(error.error.kind, ErrorKind::StackUnderflow);
}
