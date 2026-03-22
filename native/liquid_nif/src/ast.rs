//! Abstract syntax tree types for Liquid templates.
//!
//! The AST is produced by the parser and consumed by the evaluator. Node types
//! cover all Liquid tags, output expressions, and control flow constructs.
//! Parse-time optimizations include precomputed [`BodyInfo`] (blank detection),
//! [`LoopUsage`] flags (whether loop bodies reference their variable or metadata),
//! and `offset_slot` hashing for O(1) `offset:continue` state lookups.

use crate::value::Value;

/// Parse-time flags indicating what a for/tablerow loop body actually references.
/// Used to skip unnecessary scope assignments when the loop variable or metadata
/// (forloop/tablerowloop) is never read.
#[derive(Debug, Clone, Copy)]
pub struct LoopUsage {
    pub uses_loop_var: bool,
    pub uses_metadata: bool,
}

/// Precomputed properties of a tag body, determined at parse time.
/// Currently tracks whether the body is "blank" (produces only whitespace),
/// enabling Ruby Liquid's blank-body output suppression optimization.
#[derive(Debug, Clone, Copy)]
pub struct BodyInfo {
    pub is_blank: bool,
}

/// Compute body info for a slice of nodes.
pub fn body_info(nodes: &[Node]) -> BodyInfo {
    BodyInfo {
        is_blank: nodes_are_blank(nodes),
    }
}

/// A static text segment in the template, stored with a precomputed newline count
/// for line tracking during rendering without rescanning the string.
#[derive(Debug, Clone)]
pub struct TextNode {
    pub text: String,
    pub newline_count: u32,
}

impl TextNode {
    pub fn new(text: String) -> Self {
        let newline_count = text.bytes().filter(|&b| b == b'\n').count() as u32;
        Self {
            text,
            newline_count,
        }
    }
}

/// Analyze a for-loop body to determine whether it references the loop variable
/// or the `forloop` metadata object.
pub fn for_loop_usage(nodes: &[Node], var_name: &str) -> LoopUsage {
    LoopUsage {
        uses_loop_var: nodes_reference_variable(nodes, var_name),
        uses_metadata: nodes_reference_variable(nodes, "forloop"),
    }
}

/// Analyze a tablerow body to determine whether it references the loop variable
/// or the `tablerowloop` metadata object.
pub fn tablerow_loop_usage(nodes: &[Node], var_name: &str) -> LoopUsage {
    LoopUsage {
        uses_loop_var: nodes_reference_variable(nodes, var_name),
        uses_metadata: nodes_reference_variable(nodes, "tablerowloop"),
    }
}

/// Returns true if every node in the slice produces only whitespace output.
pub fn nodes_are_blank(nodes: &[Node]) -> bool {
    nodes.iter().all(|n| n.is_blank())
}

/// Returns true if any node in the slice references the given variable name.
pub fn nodes_reference_variable(nodes: &[Node], variable_name: &str) -> bool {
    nodes
        .iter()
        .any(|node| node_references_variable(node, variable_name))
}

fn node_references_variable(node: &Node, variable_name: &str) -> bool {
    match node {
        Node::Text(_) | Node::Comment | Node::Raw(_) | Node::Break | Node::Continue => false,
        Node::Output { expr } | Node::Echo { expr } => {
            filtered_expr_references_variable(expr, variable_name)
        }
        Node::Assign { value, .. } => filtered_expr_references_variable(value, variable_name),
        Node::Capture { body, .. } | Node::IfChanged { body } | Node::Liquid { body } => {
            nodes_reference_variable(body, variable_name)
        }
        Node::If {
            branches,
            else_body,
        } => {
            branches.iter().any(|(expr, body, _)| {
                expr_references_variable(expr, variable_name)
                    || nodes_reference_variable(body, variable_name)
            }) || else_body
                .as_ref()
                .is_some_and(|(body, _)| nodes_reference_variable(body, variable_name))
        }
        Node::Unless {
            condition,
            body,
            elsif_branches,
            else_body,
            ..
        } => {
            expr_references_variable(condition, variable_name)
                || nodes_reference_variable(body, variable_name)
                || elsif_branches.iter().any(|(expr, branch_body, _)| {
                    expr_references_variable(expr, variable_name)
                        || nodes_reference_variable(branch_body, variable_name)
                })
                || else_body
                    .as_ref()
                    .is_some_and(|(branch, _)| nodes_reference_variable(branch, variable_name))
        }
        Node::Case { expr, blocks } => {
            expr_references_variable(expr, variable_name)
                || blocks.iter().any(|(values, body, _)| {
                    values.as_ref().is_some_and(|items| {
                        items
                            .iter()
                            .any(|item| expr_references_variable(item, variable_name))
                    }) || nodes_reference_variable(body, variable_name)
                })
        }
        Node::For {
            iterable,
            body,
            else_body,
            limit,
            offset,
            ..
        } => {
            expr_references_variable(iterable, variable_name)
                || limit
                    .as_ref()
                    .is_some_and(|expr| expr_references_variable(expr, variable_name))
                || match offset {
                    Some(ForOffset::Expr(expr)) => expr_references_variable(expr, variable_name),
                    _ => false,
                }
                || nodes_reference_variable(body, variable_name)
                || else_body
                    .as_ref()
                    .is_some_and(|branch| nodes_reference_variable(branch, variable_name))
        }
        Node::Tablerow {
            iterable,
            body,
            cols,
            limit,
            offset,
            ..
        } => {
            expr_references_variable(iterable, variable_name)
                || cols
                    .as_ref()
                    .is_some_and(|expr| expr_references_variable(expr, variable_name))
                || limit
                    .as_ref()
                    .is_some_and(|expr| expr_references_variable(expr, variable_name))
                || offset
                    .as_ref()
                    .is_some_and(|expr| expr_references_variable(expr, variable_name))
                || nodes_reference_variable(body, variable_name)
        }
        Node::Cycle { name, values, .. } => {
            name.as_ref()
                .is_some_and(|expr| expr_references_variable(expr, variable_name))
                || values
                    .iter()
                    .any(|expr| expr_references_variable(expr, variable_name))
        }
        Node::Increment { .. } | Node::Decrement { .. } => false,
        Node::Render {
            with, for_, kwargs, ..
        } => {
            variable_name == "forloop"
                || variable_name == "tablerowloop"
                || with
                    .as_ref()
                    .is_some_and(|binding| expr_references_variable(&binding.expr, variable_name))
                || for_
                    .as_ref()
                    .is_some_and(|expr| expr_references_variable(expr, variable_name))
                || kwargs
                    .iter()
                    .any(|(_, expr)| expr_references_variable(expr, variable_name))
        }
        Node::Include {
            partial,
            with,
            for_,
            kwargs,
            ..
        } => {
            variable_name == "forloop"
                || variable_name == "tablerowloop"
                || expr_references_variable(partial, variable_name)
                || with
                    .as_ref()
                    .is_some_and(|expr| expr_references_variable(expr, variable_name))
                || for_
                    .as_ref()
                    .is_some_and(|expr| expr_references_variable(expr, variable_name))
                || kwargs
                    .iter()
                    .any(|(_, expr)| expr_references_variable(expr, variable_name))
        }
    }
}

fn filtered_expr_references_variable(expr: &FilteredExpr, variable_name: &str) -> bool {
    expr_references_variable(&expr.base, variable_name)
        || expr.filters.iter().any(|filter| {
            filter
                .args
                .iter()
                .any(|arg| expr_references_variable(arg, variable_name))
                || filter
                    .kwargs
                    .iter()
                    .any(|(_, value)| expr_references_variable(value, variable_name))
        })
}

fn expr_references_variable(expr: &Expr, variable_name: &str) -> bool {
    match expr {
        Expr::Literal(_) | Expr::UnknownOp(_) => false,
        Expr::Variable(path) => {
            path.root == variable_name
                || path.lookups.iter().any(|lookup| match lookup {
                    Lookup::Dot(_) => false,
                    Lookup::Index(expr) => expr_references_variable(expr, variable_name),
                })
        }
        Expr::Range(start, end) | Expr::And(start, end) | Expr::Or(start, end) => {
            expr_references_variable(start, variable_name)
                || expr_references_variable(end, variable_name)
        }
        Expr::Array(items) => items
            .iter()
            .any(|item| expr_references_variable(item, variable_name)),
        Expr::Comparison { left, right, .. } => {
            expr_references_variable(left, variable_name)
                || expr_references_variable(right, variable_name)
        }
    }
}

impl Node {
    /// Returns true if this node produces only whitespace output.
    /// Used for Ruby Liquid's blank body optimization.
    pub fn is_blank(&self) -> bool {
        match self {
            Node::Text(text) => text.text.chars().all(|c| c.is_whitespace()),
            Node::Assign { .. }
            | Node::Increment { .. }
            | Node::Decrement { .. }
            | Node::Comment
            | Node::Break
            | Node::Continue => true,
            Node::If {
                branches,
                else_body,
            } => {
                branches.iter().all(|(_, _, info)| info.is_blank)
                    && else_body.as_ref().is_none_or(|(_, info)| info.is_blank)
            }
            Node::Unless {
                body: _,
                body_info,
                elsif_branches,
                else_body,
                ..
            } => {
                body_info.is_blank
                    && elsif_branches.iter().all(|(_, _, info)| info.is_blank)
                    && else_body.as_ref().is_none_or(|(_, info)| info.is_blank)
            }
            Node::For {
                body, else_body, ..
            } => nodes_are_blank(body) && else_body.as_ref().is_none_or(|b| nodes_are_blank(b)),
            Node::Case { blocks, .. } => blocks.iter().all(|(_, _, info)| info.is_blank),
            Node::Capture { .. } => true,
            Node::Liquid { body } => nodes_are_blank(body),
            Node::IfChanged { body } => nodes_are_blank(body),
            _ => false,
        }
    }
}

/// A node in the Liquid template AST. Each variant corresponds to a Liquid tag,
/// output expression, or static text segment.
#[derive(Debug, Clone)]
pub enum Node {
    Text(TextNode),
    Output {
        expr: FilteredExpr,
    },
    Assign {
        name: String,
        value: FilteredExpr,
    },
    Capture {
        name: String,
        body: Vec<Node>,
    },
    If {
        branches: Vec<(Expr, Vec<Node>, BodyInfo)>,
        else_body: Option<(Vec<Node>, BodyInfo)>,
    },
    Unless {
        condition: Expr,
        body: Vec<Node>,
        body_info: BodyInfo,
        elsif_branches: Vec<(Expr, Vec<Node>, BodyInfo)>,
        else_body: Option<(Vec<Node>, BodyInfo)>,
    },
    Case {
        expr: Expr,
        /// Each block is (Option<values>, body). None values = else block.
        blocks: Vec<(Option<Vec<Expr>>, Vec<Node>, BodyInfo)>,
    },
    For {
        var: String,
        iterable: Expr,
        body: Vec<Node>,
        usage: LoopUsage,
        else_body: Option<Vec<Node>>,
        limit: Option<Expr>,
        offset: Option<ForOffset>,
        reversed: bool,
        /// Precomputed at parse time: the string exposed as `forloop.name` in templates.
        /// Stored here so render never needs to call `format!` or `expr_name`.
        loop_name: std::sync::Arc<str>,
        /// Unique index into `Context::registers.for_offsets` for `offset:continue` state.
        /// Assigned once at parse time via a global counter — same pattern as Cycle::source_id.
        /// Using a Vec index instead of a HashMap<String> key eliminates per-render format!/Debug.
        offset_slot: u32,
    },
    Tablerow {
        var: String,
        iterable: Expr,
        body: Vec<Node>,
        usage: LoopUsage,
        cols: Option<Expr>,
        limit: Option<Expr>,
        offset: Option<Expr>,
    },
    Cycle {
        name: Option<Expr>,
        values: Vec<Expr>,
        source_id: u64,
    },
    Increment {
        name: String,
    },
    Decrement {
        name: String,
    },
    Comment,
    Raw(String),
    IfChanged {
        body: Vec<Node>,
    },
    Echo {
        expr: FilteredExpr,
    },
    Liquid {
        body: Vec<Node>,
    },
    Break,
    Continue,
    Render {
        partial: String,
        with: Option<RenderBinding>,
        for_: Option<Expr>,
        as_: Option<String>,
        kwargs: Vec<(String, Expr)>,
    },
    Include {
        partial: Expr,
        with: Option<Expr>,
        for_: Option<Expr>,
        as_: Option<String>,
        kwargs: Vec<(String, Expr)>,
    },
}

/// The offset parameter for a `{% for %}` loop: either an expression or the
/// special `continue` keyword that resumes from the last iteration's position.
#[derive(Debug, Clone)]
pub enum ForOffset {
    Expr(Expr),
    Continue,
}

/// Binding for the `{% render 'partial' with expr %}` construct.
#[derive(Debug, Clone)]
pub struct RenderBinding {
    pub expr: Expr,
    pub alias: Option<String>,
}

/// An expression with zero or more chained filters: `expr | filter1 | filter2: arg`.
#[derive(Debug, Clone)]
pub struct FilteredExpr {
    pub base: Expr,
    pub filters: Vec<Filter>,
}

/// A single filter in a filter chain, with its name, positional args, and keyword args.
#[derive(Debug, Clone)]
pub struct Filter {
    pub name: String,
    pub args: Vec<Expr>,
    pub kwargs: Vec<(String, Expr)>,
    /// True when kwargs appeared before positional args (Ruby quirk: collect kwargs into hash as last arg)
    pub leading_kwargs: bool,
}

/// An expression in the Liquid language: literals, variables, ranges, comparisons,
/// and logical operators. Liquid's `and`/`or` are right-associative with equal
/// precedence, which differs from most programming languages.
#[derive(Debug, Clone)]
pub enum Expr {
    Literal(Value),
    Variable(VariablePath),
    Range(Box<Expr>, Box<Expr>),
    Array(Vec<Expr>),
    Comparison {
        left: Box<Expr>,
        op: CompOp,
        right: Box<Expr>,
    },
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    /// An unknown operator encountered in a condition expression (lax mode).
    /// When evaluated in render_errors mode, this generates an inline error.
    UnknownOp(String),
}

/// Comparison operators supported in Liquid expressions.
#[derive(Debug, Clone, PartialEq)]
pub enum CompOp {
    Eq,
    Neq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Contains,
}

/// A variable reference with optional property chain: `foo.bar[0]["baz"]`.
#[derive(Debug, Clone)]
pub struct VariablePath {
    pub root: String,
    pub lookups: Vec<Lookup>,
}

/// A single step in a variable property chain: dot access or bracket index.
#[derive(Debug, Clone)]
pub enum Lookup {
    Dot(String),
    Index(Expr),
}

/// Returns true if the expression contains an UnknownOp anywhere in its tree.
pub fn expr_contains_unknown_op(expr: &Expr) -> bool {
    match expr {
        Expr::UnknownOp(_) => true,
        Expr::And(l, r) | Expr::Or(l, r) => {
            expr_contains_unknown_op(l) || expr_contains_unknown_op(r)
        }
        Expr::Comparison { left, right, .. } => {
            expr_contains_unknown_op(left) || expr_contains_unknown_op(right)
        }
        Expr::Range(l, r) => expr_contains_unknown_op(l) || expr_contains_unknown_op(r),
        Expr::Array(items) => items.iter().any(expr_contains_unknown_op),
        _ => false,
    }
}
