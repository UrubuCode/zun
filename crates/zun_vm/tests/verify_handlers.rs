//! Module-level verification checks the exception table, not only the code.
//!
//! `zun_verify::verify_body` validates handler regions and catch types, but for
//! a long time only its unit tests called it: `verify_module` ran the bare
//! stack-height check, so a malformed handler table in a `.zm` reached both
//! tiers unchecked. These build such tables directly, since the compiler never
//! emits one.

use zun_il::{encode, Instruction, Opcode, Operand};
use zun_metadata::{BlobIndex, MethodDef, TableKind, Token};
use zun_module::{write_body_with_handlers, ExceptionHandler, HandlerKind, Module};
use zun_verify::ErrorKind;

/// `const.f64 0; pop; const.f64 0; pop; ret` — two 9-byte constants, so offsets
/// 1..9 and 11..19 are inside an instruction.
fn code() -> Vec<u8> {
    let mut code = Vec::new();
    for instr in [
        Instruction::new(Opcode::ConstF64, Operand::Float64(0.0)),
        Instruction::simple(Opcode::Pop),
        Instruction::new(Opcode::ConstF64, Operand::Float64(0.0)),
        Instruction::simple(Opcode::Pop),
        Instruction::simple(Opcode::Ret),
    ] {
        encode(&instr, &mut code);
    }
    code
}

fn module_with(handler: ExceptionHandler) -> Module {
    let code = code();
    let mut module = Module::new();
    let offset = write_body_with_handlers(&mut module.code, 0, 0, false, 0, &[], &code, &[handler]);
    let name = module.strings.intern("f");
    module.tables.add_method_def(MethodDef {
        name,
        signature: BlobIndex(0),
        body_offset: offset,
        is_static: false,
    });
    module
}

/// Instruction starts are 0 (const), 9 (pop), 10 (const), 19 (pop), 20 (ret).
fn handler(try_start: u32, try_end: u32, catch_type: Option<Token>) -> ExceptionHandler {
    ExceptionHandler {
        try_start,
        try_end,
        handler_start: 10,
        handler_end: 20,
        kind: HandlerKind::Catch,
        catch_type,
    }
}

#[test]
fn a_well_formed_handler_table_verifies() {
    let module = module_with(handler(0, 10, None));
    assert_eq!(zun_vm::verify_module(&module), Ok(()));
}

#[test]
fn a_region_that_starts_inside_an_instruction_is_rejected() {
    // Offset 1 is the first operand byte of `const.f64`.
    let module = module_with(handler(1, 10, None));
    let error = zun_vm::verify_module(&module).expect_err("a mid-instruction region must not verify");
    assert_eq!(error.error.kind, ErrorKind::InvalidHandlerRegion);
}

#[test]
fn a_region_that_ends_inside_an_instruction_is_rejected() {
    let module = module_with(handler(0, 5, None));
    let error = zun_vm::verify_module(&module).expect_err("a mid-instruction region must not verify");
    assert_eq!(error.error.kind, ErrorKind::InvalidHandlerRegion);
}

#[test]
fn a_catch_type_naming_no_type_is_rejected() {
    // The module defines no types at all, so rid 7 names nothing.
    let module = module_with(handler(0, 10, Some(Token::new(TableKind::TypeDef, 7))));
    let error = zun_vm::verify_module(&module).expect_err("a dangling catch type must not verify");
    assert_eq!(error.error.kind, ErrorKind::InvalidCatchType);
}

#[test]
fn a_catch_type_from_the_wrong_table_is_rejected() {
    let module = module_with(handler(0, 10, Some(Token::new(TableKind::MethodDef, 1))));
    let error = zun_vm::verify_module(&module).expect_err("a method token is not a catch type");
    assert_eq!(error.error.kind, ErrorKind::InvalidCatchType);
}

/// Module-level signature gate: a present signature must agree with the body
/// frame; an absent one is skipped; a malformed blob is rejected.
mod signature_gate {
    use super::*;
    use zun_il::{JitKind, MethodSig};
    use zun_module::write_body;

    fn module_with_signature(sig: impl FnOnce(&mut Module) -> BlobIndex) -> Module {
        let mut module = Module::new();
        let mut code = Vec::new();
        encode(&Instruction::simple(Opcode::Ret), &mut code);
        // One object parameter, no return value.
        let offset = write_body(&mut module.code, 1, 1, false, 255, &[JitKind::Object.to_byte()], &code);
        let signature = sig(&mut module);
        let name = module.strings.intern("f");
        module.tables.add_method_def(MethodDef { name, signature, body_offset: offset, is_static: false });
        module
    }

    fn agreeing() -> MethodSig {
        MethodSig {
            param_kinds: vec![JitKind::Object],
            returns_value: false,
            return_kind: JitKind::Other,
            rest_param: false,
        }
    }

    #[test]
    fn a_signature_that_agrees_verifies() {
        let module = module_with_signature(|m| agreeing().encode(&mut m.blobs));
        assert_eq!(zun_vm::verify_module(&module), Ok(()));
    }

    #[test]
    fn an_absent_signature_is_not_an_error() {
        let module = module_with_signature(|_| BlobIndex(0));
        assert_eq!(zun_vm::verify_module(&module), Ok(()));
    }

    #[test]
    fn a_disagreeing_signature_is_rejected() {
        let module = module_with_signature(|m| {
            let mut sig = agreeing();
            sig.param_kinds.push(JitKind::Bool);
            sig.encode(&mut m.blobs)
        });
        let err = zun_vm::verify_module(&module).unwrap_err();
        assert!(matches!(err.error.kind, ErrorKind::SignatureMismatch(_)), "{err}");
    }

    #[test]
    fn a_malformed_signature_is_rejected() {
        let module = module_with_signature(|m| m.blobs.intern(b"R"));
        let err = zun_vm::verify_module(&module).unwrap_err();
        assert!(matches!(err.error.kind, ErrorKind::MalformedSignature(_)), "{err}");
    }
}
