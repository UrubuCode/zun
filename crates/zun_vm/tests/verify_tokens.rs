//! Module-level verification checks that a token operand names a live row.
//!
//! Before this, `zun_verify::ErrorKind` had no token variant at all and the
//! only token checked anywhere was a handler's catch type. A `ldfld`, `call` or
//! `newobj` whose token named a row past the end of its table verified, and the
//! interpreter and the JIT both trusted it. The compiler never emits such a
//! token, so these bodies are built by hand.

use zun_il::{encode, Instruction, Opcode, Operand};
use zun_metadata::{BlobIndex, FieldDef, MethodDef, TableKind, Token};
use zun_module::{write_body_with_handlers, Module};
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
