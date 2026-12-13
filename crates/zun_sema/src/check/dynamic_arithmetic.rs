//! Operators over `any` that may compute with BigInts.
//!
//! A dynamic operator normally converts its operands to `number` and runs the
//! f64 instruction, which Tier 1 does inline. Over two BigInts it has to answer
//! a BigInt instead, so its result is `any` and it runs in the
//! `dynamicArithmetic` native. That costs a call, so it is used only where a
//! BigInt is plausible: an operand typed `bigint`, or a module that mentions
//! BigInt at all. Elsewhere a BigInt reaching such an operator is a TypeError.

use crate::check::*;

/// Whether `source` writes a BigInt literal or names the type.
pub(super) fn mentions_bigint(source: &str) -> bool {
    let bytes = source.as_bytes();
    let literal = |at: usize| {
        bytes[at] == b'n'
            && at > 0
            && bytes[at - 1].is_ascii_hexdigit()
            && !bytes.get(at + 1).is_some_and(|&next| next.is_ascii_alphanumeric() || next == b'_')
            && {
                // The whole word must be a number (`10n`, `0xffn`), not `when`.
                let start = bytes[..at]
                    .iter()
                    .rposition(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b'$'))
                    .map_or(0, |before| before + 1);
                bytes[start].is_ascii_digit()
            }
    };
    source.contains("BigInt") || source.contains("bigint") || (0..bytes.len()).any(literal)
}

impl Checker<'_> {
    /// Whether an operator over `left` and `right` may see two BigInts. With a
    /// `number` on either side it cannot: the mix throws whatever runs it.
    pub(super) fn may_be_bigints(&self, left: Ty, right: Ty) -> bool {
        match (left, right) {
            (Ty::BigInt, Ty::Any) | (Ty::Any, Ty::BigInt) => true,
            (Ty::Any, Ty::Any) => self.mentions_bigint,
            _ => false,
        }
    }

    /// `left <operator> right` through the `dynamicArithmetic` native.
    pub(super) fn dynamic_arithmetic(
        &mut self,
        operator: &str,
        left: hir::Expr,
        right: Option<hir::Expr>,
        span: Span,
    ) -> Option<hir::Expr> {
        let (id, _) = zun_natives::resolve("hostHooks", "dynamicArithmetic")?;
        let right = right.unwrap_or(hir::Expr {
            kind: hir::ExprKind::Number(0.0),
            ty: Ty::F64,
            span,
        });
        Some(hir::Expr {
            kind: hir::ExprKind::CallBuiltin {
                id,
                args: vec![
                    hir::Expr {
                        kind: hir::ExprKind::String(operator.to_string()),
                        ty: Ty::String,
                        span,
                    },
                    Self::box_to_any(left),
                    Self::box_to_any(right),
                ],
            },
            ty: Ty::Any,
            span,
        })
    }
}
