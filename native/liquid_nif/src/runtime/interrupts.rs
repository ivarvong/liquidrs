//! Stack-based interrupt signals for Liquid loop control flow.
//!
//! `{% break %}` and `{% continue %}` tags push an [`Interrupt`] onto the
//! context's interrupt stack. The evaluator checks for pending interrupts after
//! each node, and loop constructs (`for`, `tablerow`) consume them: `Break`
//! exits the loop, `Continue` advances to the next iteration. The `render` tag
//! creates an isolated interrupt stack, while `include` shares the parent's.

/// A loop control flow signal pushed by `{% break %}` or `{% continue %}`.
#[derive(Debug, Clone, PartialEq)]
pub enum Interrupt {
    Break,
    Continue,
}
