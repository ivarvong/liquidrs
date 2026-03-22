//! Error types for the Liquid template engine.
//!
//! All fallible operations in the lexer, parser, and evaluator return
//! [`LiquidError`]. Errors carry location information where available
//! (line/column for syntax errors, line for render errors) and produce
//! Ruby Liquid-compatible display strings for inline error rendering.

use std::fmt;

/// Represents all error conditions that can occur during Liquid template
/// processing: parse-time syntax errors, render-time evaluation errors,
/// missing partial files, and resource limit violations.
#[derive(Clone, Debug)]
pub enum LiquidError {
    /// A syntax error encountered during lexing or parsing.
    Syntax {
        message: String,
        line: usize,
        col: usize,
    },
    /// A runtime error encountered during template rendering.
    Render { message: String, line: u32 },
    /// A referenced partial template was not found in the filesystem.
    FileNotFound { name: String },
    /// Render depth exceeded the maximum allowed nesting level.
    StackOverflow,
    /// Output or intermediate data exceeded memory limits.
    MemoryLimit,
}

impl LiquidError {
    /// Create a render error at line 1 (default when line info is unavailable).
    pub fn render(message: impl Into<String>) -> Self {
        LiquidError::Render {
            message: message.into(),
            line: 1,
        }
    }

    /// Create a render error with specific line information.
    pub fn render_at(message: impl Into<String>, line: u32) -> Self {
        LiquidError::Render {
            message: message.into(),
            line,
        }
    }
}

impl fmt::Display for LiquidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LiquidError::Syntax { message, line, col } => {
                write!(
                    f,
                    "Liquid syntax error (line {}, col {}): {}",
                    line, col, message
                )
            }
            LiquidError::Render { message, .. } => {
                write!(f, "Liquid error: {}", message)
            }
            LiquidError::FileNotFound { name } => {
                write!(f, "Liquid error: Could not find template '{}'", name)
            }
            LiquidError::StackOverflow => {
                write!(f, "Liquid error: Stack level too deep")
            }
            LiquidError::MemoryLimit => {
                write!(f, "Liquid error: Memory limit exceeded")
            }
        }
    }
}

impl std::error::Error for LiquidError {}
