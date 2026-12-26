//! The policy language: a documented subset of AWS IAM JSON
//! (console-and-iam.md §3).

pub mod action;
pub mod builtin;
pub mod condition;
pub mod document;
pub mod eval;
pub mod glob;

pub use document::{Effect, Policy, PolicyError, PolicyKind, Spec};
pub use eval::{
    Context, Decision, Named, PolicySet, Principal, Reason, Request, Rights, evaluate, holds,
    rights,
};
