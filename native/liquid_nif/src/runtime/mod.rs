//! Runtime components for Liquid template evaluation.
//!
//! Contains the execution context (scope stack, variable resolution), the AST
//! evaluator (renderer), all filter implementations, and the interrupt mechanism
//! for `break`/`continue` propagation.

pub mod context;
pub mod evaluator;
pub mod filters;
pub mod interrupts;
