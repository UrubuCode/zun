//! Whole-module verification.
//!
//! Runs the `zun_verify` body checker over every method in a module, resolving
//! call arities from the callees' body frames (until signatures exist, the
//! frame carries `param_count` and the return shape). A module that passes is
//! safe for the interpreter and, later, the JIT to consume without guards.

use zun_il::{Opcode, Operand};
use zun_loader::{ModuleLoader, ModuleScope};
use zun_module::{read_body, Module};
use zun_verify::{verify_body, MethodInfo};

/// A verification failure tied to the method it occurred in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleVerifyError {
    /// 1-based RID of the offending method.
    pub method_rid: u32,
    /// The method's name, for the message.
    pub method_name: String,
    /// The underlying body-level error.
    pub error: zun_verify::VerifyError,
}

impl core::fmt::Display for ModuleVerifyError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "in method `{}` (#{}) at offset {}: {:?}",
            self.method_name, self.method_rid, self.error.offset, self.error.kind
        )
    }
}

/// Verify every method body in `module`.
pub fn verify_module(module: &Module) -> Result<(), ModuleVerifyError> {
    verify_method_range(module, 1, module.tables.method_defs.len() as u32)
}

/// Verify only methods `first_rid..first_rid + count` (1-based), e.g. the ones
/// just appended by the runtime linker for `new Function`.
pub fn verify_method_range(
    module: &Module,
    first_rid: u32,
    count: u32,
) -> Result<(), ModuleVerifyError> {
    verify_module_with(module, first_rid..first_rid + count, |opcode, operand| {
        resolve_call(module, opcode, operand)
    })
}

/// Verify a loaded scope, resolving external method references through its loader.
pub fn verify_loaded_module(
    scope: &ModuleScope,
    loader: &ModuleLoader,
) -> Result<(), ModuleVerifyError> {
    let module = scope.module();
    verify_module_with(
        module,
        1..module.tables.method_defs.len() as u32 + 1,
        |opcode, operand| resolve_loaded_call(scope, loader, opcode, operand),
    )
}

fn verify_module_with(
    module: &Module,
    rids: std::ops::Range<u32>,
    resolve: impl Fn(Opcode, &Operand) -> Option<(u8, u8)>,
) -> Result<(), ModuleVerifyError> {
    for (i, method) in module.tables.method_defs.iter().enumerate() {
        let rid = i as u32 + 1;
        if !rids.contains(&rid) {
            continue;
        }
        if method.body_offset == u32::MAX {
            continue; // abstract / external: no body to verify
        }
        let body = read_body(&module.code, method.body_offset).map_err(|_| ModuleVerifyError {
            method_rid: rid,
            method_name: module.strings.get(method.name).to_string(),
            error: zun_verify::VerifyError {
                offset: 0,
                kind: zun_verify::ErrorKind::BadEncoding,
            },
        })?;

        // Signature/frame consistency. "Present implies agrees": an empty
        // signature (`BlobIndex(0)`) is skipped, not rejected, because not every
        // method-defining path writes one yet; a signature that is present must
        // match the body frame, since consumers may trust either.
        let sig_error = |kind| ModuleVerifyError {
            method_rid: rid,
            method_name: module.strings.get(method.name).to_string(),
            error: zun_verify::VerifyError { offset: 0, kind },
        };
        match zun_il::MethodSig::read(&module.blobs, method.signature) {
            Ok(None) => {}
            Ok(Some(sig)) => {
                zun_verify::verify_signature(&sig, &body).map_err(sig_error)?;
            }
            Err(e) => return Err(sig_error(zun_verify::ErrorKind::MalformedSignature(e))),
        }

        let info = MethodInfo {
            local_count: body.local_count,
            returns_value: body.returns_value,
        };

        // `verify_body`, not bare `verify`: it also checks the exception table --
        // every region on an instruction boundary and inside the body, no two
        // regions crossing, and each catch type naming a real `TypeDef`. Without
        // it a malformed handler table reached both tiers unchecked.
        let catch_type_exists = |token: zun_metadata::Token| {
            token.table() == Some(zun_metadata::TableKind::TypeDef)
                && (1..=module.tables.type_defs.len() as u32).contains(&token.rid())
        };
        // Token existence: every token operand must name a live row of one of
        // the tables its opcode allows (`Opcode::token_tables`). A token naming
        // a row that does not exist used to verify, and both tiers trusted it.
        // `TableKind::ModuleRef` is listed for completeness even though no
        // opcode's token set names it today.
        let token_exists = |token: zun_metadata::Token| {
            let rows = match token.table() {
                Some(zun_metadata::TableKind::TypeDef) => module.tables.type_defs.len(),
                Some(zun_metadata::TableKind::TypeRef) => module.tables.type_refs.len(),
                Some(zun_metadata::TableKind::MethodDef) => module.tables.method_defs.len(),
                Some(zun_metadata::TableKind::FieldDef) => module.tables.field_defs.len(),
                Some(zun_metadata::TableKind::MemberRef) => module.tables.member_refs.len(),
                Some(zun_metadata::TableKind::ModuleRef) => module.tables.module_refs.len(),
                None => return false,
            };
            (1..=rows as u32).contains(&token.rid())
        };
        verify_body(&body, info, &resolve, &catch_type_exists, &token_exists).map_err(|error| ModuleVerifyError {
            method_rid: rid,
            method_name: module.strings.get(method.name).to_string(),
            error,
        })?;
    }
    Ok(())
}

fn resolve_loaded_call(
    requester: &ModuleScope,
    loader: &ModuleLoader,
    opcode: Opcode,
    operand: &Operand,
) -> Option<(u8, u8)> {
    if !matches!(
        opcode,
        Opcode::Call | Opcode::CallVirt | Opcode::CallIndirect
    ) {
        return resolve_call(requester.module(), opcode, operand);
    }
    let token = match operand {
        Operand::Token(token) => *token,
        _ => return None,
    };
    if opcode == Opcode::CallIndirect
        && token.table() == Some(zun_metadata::TableKind::MemberRef)
        && token.rid() == 0
    {
        return Some((3, 1));
    }
    if token.table() != Some(zun_metadata::TableKind::MemberRef) {
        return resolve_call(requester.module(), opcode, operand);
    }
    let (scope, method) = loader.resolve_method_ref(requester, token).ok()?;
    let method = scope
        .module()
        .tables
        .method_defs
        .get(method.rid() as usize - 1)?;
    let body = read_body(&scope.module().code, method.body_offset).ok()?;
    Some((body.param_count as u8, 1))
}

/// Resolve a call-family opcode's `(pops, pushes)` from module metadata. The
/// resolver is shared with the JIT's operand analysis (`zun_module`); only the
/// builtin arity table is supplied here.
fn resolve_call(module: &Module, opcode: Opcode, operand: &Operand) -> Option<(u8, u8)> {
    zun_module::resolve_call_effect(module, opcode, operand, zun_natives::param_count)
}
