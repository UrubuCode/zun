//! Name resolution and type checking for the Zun front-end.
//!
//! Input: the AST from `zun_syntax`. Output: the typed [`hir`], where every
//! name is a resolved local slot or function index and every expression carries
//! its checked type. Sound-by-default: phase 1 rejects what it cannot type
//! (there is no `any` yet), and type errors poison expressions with
//! [`hir::Ty::Error`] rather than cascading.

pub mod check;
pub mod concrete_closure;
pub mod devirtualize;
pub mod hir;
pub mod inline;
pub mod loop_counters;
pub mod prove;
mod realm;
pub mod numeric_fold;
pub mod scalar_literals;
pub mod typed_arrays;

pub use check::{
    check, check_specialized, check_specialized_partial, check_with_externals, ExternalFunction,
};
pub use hir::{Program, Ty};
pub use prove::{
    prove_program, prove_program_with, BailReason, FunctionVerdict, ProveReport, Verdict,
};
