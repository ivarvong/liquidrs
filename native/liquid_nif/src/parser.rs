//! Recursive descent parser that converts a token stream from the lexer into a
//! typed AST defined in `ast.rs`. Handles Liquid-specific grammar oddities
//! including right-associative `and`/`or` operators, keywords (`true`, `false`,
//! `nil`, `blank`, `empty`) that double as valid variable names, and the `liquid`
//! multi-statement tag.
//!
//! Performs several parse-time optimizations: blank body detection for whitespace
//! stripping, for-loop variable usage analysis, offset slot pre-hashing, and
//! blank-tag contraction. Entry points are `parse()` (lax mode) and
//! `parse_strict()` (strict mode).

use std::sync::atomic::{AtomicU64, Ordering};

use crate::ast::*;
use crate::error::LiquidError;
use crate::lexer::{self, Segment, Token};
use crate::value::Value;

/// Ruby Liquid blank-tag adjacent whitespace stripping:
/// When a blank tag is preceded by a Text node ending with `\n` (and possibly spaces),
/// the trailing newline from that Text node is stripped.
/// This ensures `{{depth}}\n{% assign %}\n{% include %}` outputs `depth\n<include_output>`
/// instead of `depth\n\n<include_output>`.
///
/// Uses a single-pass collect into a new Vec to avoid O(n) Vec::remove shifts,
/// which would produce O(n²) behaviour for templates with many blank tags.
fn strip_blank_tag_whitespace(nodes: Vec<Node>) -> Vec<Node> {
    let mut result: Vec<Node> = Vec::with_capacity(nodes.len());
    for node in nodes {
        let is_non_text_blank = node.is_blank() && !matches!(node, Node::Text(_));
        if is_non_text_blank {
            // Strip the trailing newline from the preceding Text node, dropping
            // that node entirely if stripping leaves it empty.
            if let Some(Node::Text(ref mut text)) = result.last_mut() {
                if text.text.ends_with('\n') {
                    text.text.pop();
                    text.newline_count = text.newline_count.saturating_sub(1);
                    if text.text.is_empty() {
                        result.pop();
                    }
                }
            }
        }
        result.push(node);
    }
    result
}

static CYCLE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn next_cycle_id() -> u64 {
    CYCLE_COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Compute the `offset_slot` for a for-loop: a stable u32 derived from the
/// `loop_name` string (the `"var-iterable"` identity of the loop).
///
/// `offset:continue` resumes from wherever the last loop over the *same (var, iterable)
/// pair* left off — so two `{% for i in items %}` loops in the same template must share
/// the same slot.  We derive the slot by hashing `loop_name` with FxHash, then folding
/// the 64-bit result into a 32-bit value.  Hash collisions are astronomically unlikely
/// for any real template but would produce incorrect `offset:continue` behaviour, not
/// unsafety.
fn for_offset_slot(loop_name: &str) -> u32 {
    use rustc_hash::FxHasher;
    use std::hash::{Hash, Hasher};
    let mut h = FxHasher::default();
    loop_name.hash(&mut h);
    let v = h.finish();
    // XOR-fold 64 → 32 to keep the slot index small
    ((v ^ (v >> 32)) & 0xFFFF_FFFF) as u32
}

/// Build the `forloop.name` string for a for-loop at parse time:
/// `"var-iterable_repr"`, e.g. `"i-(1..100)"` or `"product-products"`.
/// Mirrors the logic previously in `evaluator::expr_name` but runs once per parse.
fn for_loop_name(var: &str, iterable: &crate::ast::Expr) -> std::sync::Arc<str> {
    use crate::ast::Expr;
    use crate::ast::Lookup;
    let iterable_repr = match iterable {
        Expr::Variable(path) => {
            let mut s = path.root.clone();
            for lookup in &path.lookups {
                match lookup {
                    Lookup::Dot(prop) => {
                        s.push('.');
                        s.push_str(prop);
                    }
                    Lookup::Index(idx) => {
                        s.push('[');
                        s.push_str(&format!("{:?}", idx));
                        s.push(']');
                    }
                }
            }
            s
        }
        Expr::Range(start, end) => {
            let s = |e: &Expr| match e {
                Expr::Literal(v) => v.to_output(),
                Expr::Variable(p) => p.root.clone(),
                _ => String::new(),
            };
            format!("({}..{})", s(start), s(end))
        }
        Expr::Literal(v) => v.to_output(),
        _ => String::new(),
    };
    std::sync::Arc::from(format!("{}-{}", var, iterable_repr).as_str())
}

pub fn parse(source: &str) -> Result<Vec<Node>, LiquidError> {
    let segments = lexer::tokenize_template(source)?;
    let mut parser = TemplateParser::new(&segments, false);
    parser.parse_body(&[])
}

pub fn parse_strict(source: &str) -> Result<Vec<Node>, LiquidError> {
    let segments = lexer::tokenize_template(source)?;
    let mut parser = TemplateParser::new(&segments, true);
    parser.parse_body(&[])
}

const MAX_PARSE_DEPTH: usize = 120;

struct TemplateParser<'a, 'src> {
    segments: &'a [Segment<'src>],
    pos: usize,
    strict: bool,
    depth: usize,
}

impl<'a, 'src> TemplateParser<'a, 'src> {
    fn new(segments: &'a [Segment<'src>], strict: bool) -> Self {
        TemplateParser {
            segments,
            pos: 0,
            strict,
            depth: 0,
        }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.segments.len()
    }

    fn peek_tag_name(&self) -> Option<&str> {
        if self.pos >= self.segments.len() {
            return None;
        }
        match &self.segments[self.pos] {
            Segment::Tag { body, .. } => {
                let body = body.trim();
                let word = body.split_whitespace().next()?;
                // Preserve '#' for inline comments; for others, extract valid identifier part
                if word.starts_with('#') {
                    return Some(word);
                }
                let end = word
                    .find(|c: char| !c.is_alphanumeric() && c != '_')
                    .unwrap_or(word.len());
                Some(&word[..end])
            }
            _ => None,
        }
    }

    fn consume_tag_body(&mut self) -> Result<&'src str, LiquidError> {
        if self.pos >= self.segments.len() {
            return Err(LiquidError::Syntax {
                message: "Unexpected end of template".to_string(),
                line: 0,
                col: 0,
            });
        }
        match &self.segments[self.pos] {
            Segment::Tag { body, .. } => {
                let b = *body;
                self.pos += 1;
                Ok(b)
            }
            _ => Err(LiquidError::Syntax {
                message: "Expected tag".to_string(),
                line: 0,
                col: 0,
            }),
        }
    }

    fn parse_body(&mut self, end_tags: &[&str]) -> Result<Vec<Node>, LiquidError> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err(LiquidError::Syntax {
                message: "Nesting too deep".to_string(),
                line: 0,
                col: 0,
            });
        }
        let result = self.parse_body_inner(end_tags);
        self.depth -= 1;
        result
    }

    fn parse_body_inner(&mut self, end_tags: &[&str]) -> Result<Vec<Node>, LiquidError> {
        let mut nodes = Vec::new();

        while !self.at_end() {
            if !end_tags.is_empty() {
                if let Some(tag_name) = self.peek_tag_name() {
                    if end_tags.contains(&tag_name) {
                        break;
                    }
                }
            }

            match &self.segments[self.pos] {
                Segment::Raw(text) => {
                    if !text.is_empty() {
                        nodes.push(Node::Text(TextNode::new(text.to_string())));
                    }
                    self.pos += 1;
                }
                Segment::Object { body, .. } => {
                    let expr = if self.strict {
                        parse_filtered_expr_strict(body)?
                    } else {
                        parse_filtered_expr(body)?
                    };
                    nodes.push(Node::Output { expr });
                    self.pos += 1;
                }
                Segment::Tag { body, .. } => {
                    let body_str = *body;
                    let raw_tag_name = body_str.split_whitespace().next().unwrap_or("");
                    // Extract the valid identifier part of the tag name (handles malformed tags like "comment}{%")
                    // But preserve '#' prefix for inline comments
                    let tag_name = if raw_tag_name.starts_with('#') {
                        raw_tag_name // keep "#..." as-is for inline comment handling
                    } else {
                        let end_pos = raw_tag_name
                            .find(|c: char| !c.is_alphanumeric() && c != '_')
                            .unwrap_or(raw_tag_name.len());
                        &raw_tag_name[..end_pos]
                    };

                    match tag_name {
                        "if" => {
                            self.pos += 1;
                            let node = self.parse_if_tag(body_str)?;
                            nodes.push(node);
                        }
                        "unless" => {
                            self.pos += 1;
                            let node = self.parse_unless_tag(body_str)?;
                            nodes.push(node);
                        }
                        "case" => {
                            self.pos += 1;
                            let node = self.parse_case_tag(body_str)?;
                            nodes.push(node);
                        }
                        "for" => {
                            self.pos += 1;
                            let node = self.parse_for_tag(body_str)?;
                            nodes.push(node);
                        }
                        "tablerow" => {
                            self.pos += 1;
                            let node = self.parse_tablerow_tag(body_str)?;
                            nodes.push(node);
                        }
                        "capture" => {
                            self.pos += 1;
                            let node = self.parse_capture_tag(body_str)?;
                            nodes.push(node);
                        }
                        "assign" => {
                            self.pos += 1;
                            let node = parse_assign_tag(body_str, self.strict)?;
                            nodes.push(node);
                        }
                        "increment" => {
                            self.pos += 1;
                            let name = body_str
                                .trim()
                                .strip_prefix("increment")
                                .unwrap()
                                .trim()
                                .to_string();
                            nodes.push(Node::Increment { name });
                        }
                        "decrement" => {
                            self.pos += 1;
                            let name = body_str
                                .trim()
                                .strip_prefix("decrement")
                                .unwrap()
                                .trim()
                                .to_string();
                            nodes.push(Node::Decrement { name });
                        }
                        "cycle" => {
                            self.pos += 1;
                            let node = parse_cycle_tag(body_str)?;
                            nodes.push(node);
                        }
                        "comment" => {
                            self.pos += 1;
                            self.skip_until_end_tag("endcomment");
                            nodes.push(Node::Comment);
                        }

                        "doc" => {
                            self.pos += 1;
                            self.skip_until_end_tag("enddoc");
                            nodes.push(Node::Comment);
                        }
                        "raw" => {
                            self.pos += 1;
                            let raw_nodes = self.parse_body(&["endraw"])?;
                            self.consume_tag_body()?;
                            let raw_text: String = raw_nodes
                                .iter()
                                .map(|n| match n {
                                    Node::Text(t) => t.text.as_str(),
                                    _ => "",
                                })
                                .collect();
                            nodes.push(Node::Raw(raw_text));
                        }
                        "echo" => {
                            self.pos += 1;
                            let rest = body_str.trim().strip_prefix("echo").unwrap().trim();
                            let expr = parse_filtered_expr(rest)?;
                            nodes.push(Node::Echo { expr });
                        }
                        "liquid" => {
                            self.pos += 1;
                            let rest = body_str.trim().strip_prefix("liquid").unwrap();
                            let body = parse_liquid_tag_body(rest)?;
                            nodes.push(Node::Liquid { body });
                        }
                        "break" => {
                            self.pos += 1;
                            nodes.push(Node::Break);
                        }
                        "continue" => {
                            self.pos += 1;
                            nodes.push(Node::Continue);
                        }
                        "render" => {
                            self.pos += 1;
                            let node = parse_render_tag(body_str)?;
                            nodes.push(node);
                        }
                        "include" => {
                            self.pos += 1;
                            let node = parse_include_tag(body_str)?;
                            nodes.push(node);
                        }
                        "ifchanged" => {
                            self.pos += 1;
                            let body = self.parse_body(&["endifchanged"])?;
                            if self.peek_tag_name() == Some("endifchanged") {
                                self.consume_tag_body()?;
                            }
                            nodes.push(Node::IfChanged { body });
                        }
                        // Shopify-specific block tags whose body is rendered as raw text
                        "style" | "schema" | "javascript" | "stylesheet" | "section" | "form"
                        | "layout" | "paginate" | "sections" => {
                            self.pos += 1;
                            let end_tag = format!("end{}", tag_name);
                            let raw_nodes = self.parse_raw_body(&end_tag)?;
                            nodes.push(Node::Raw(raw_nodes));
                        }
                        _ if tag_name.starts_with('#') => {
                            self.pos += 1;
                        }
                        // Silently ignore stray end tags at any nesting level
                        // (Ruby Liquid ignores mismatched endif, endfor, etc.)
                        "endif" | "endunless" | "endfor" | "endcase" | "endtablerow"
                        | "endcapture" | "endifchanged" | "enddoc" => {
                            self.pos += 1;
                        }
                        _ => {
                            return Err(LiquidError::Syntax {
                                message: format!("Unknown tag '{}'", tag_name),
                                line: 0,
                                col: 0,
                            });
                        }
                    }
                }
            }
        }

        if !end_tags.is_empty() && self.at_end() {
            let tag = end_tags.last().unwrap_or(&"");
            let open_tag = tag.strip_prefix("end").unwrap_or(tag);
            return Err(LiquidError::Syntax {
                message: format!("'{}' tag was never closed", open_tag),
                line: 0,
                col: 0,
            });
        }

        // Ruby Liquid blank-tag adjacent whitespace stripping:
        // When a blank tag (assign, comment, etc.) is on its own line (immediately preceded
        // and/or followed by a Text node containing only a newline), strip the trailing
        // newline from the preceding Text node.
        let nodes = strip_blank_tag_whitespace(nodes);

        Ok(nodes)
    }

    fn parse_if_tag(&mut self, first_body: &str) -> Result<Node, LiquidError> {
        let condition_str = first_body.trim().strip_prefix("if").unwrap().trim();
        let condition = parse_condition(condition_str)?;
        let body = self.parse_body(&["elsif", "else", "endif"])?;
        let initial_body_info = crate::ast::body_info(&body);

        let mut branches = vec![(condition, body, initial_body_info)];
        let mut else_body = None;

        loop {
            match self.peek_tag_name() {
                Some("elsif") => {
                    let tag_body = self.consume_tag_body()?;
                    let condition_str = tag_body.trim().strip_prefix("elsif").unwrap().trim();
                    let condition = parse_condition(condition_str)?;
                    let body = self.parse_body(&["elsif", "else", "endif"])?;
                    let body_info = crate::ast::body_info(&body);
                    branches.push((condition, body, body_info));
                }
                Some("else") => {
                    self.consume_tag_body()?;
                    let body = self.parse_body(&["elsif", "else", "endif"])?;
                    let body_info = crate::ast::body_info(&body);
                    else_body = Some((body, body_info));
                    // Ruby Liquid: first `else` terminates the branch chain.
                    // Any `elsif`/`else` after the first `else` should be skipped.
                    loop {
                        match self.peek_tag_name() {
                            Some("elsif") => {
                                self.consume_tag_body()?;
                                let _ = self.skip_block_body(&["elsif", "else", "endif"]);
                            }
                            Some("else") => {
                                self.consume_tag_body()?;
                                let _ = self.skip_block_body(&["elsif", "else", "endif"]);
                            }
                            Some("endif") => {
                                self.consume_tag_body()?;
                                break;
                            }
                            _ => break,
                        }
                    }
                    break;
                }
                Some("endif") => {
                    self.consume_tag_body()?;
                    break;
                }
                _ => {
                    break;
                }
            }
        }

        // For UnknownOp conditions: if the body is blank AND there's no non-blank else,
        // silently swallow the error (Ruby Liquid lax mode blank body optimization).
        let else_is_blank = else_body
            .as_ref()
            .map(|(_, info)| info.is_blank)
            .unwrap_or(true);

        let branches = branches
            .into_iter()
            .map(|(cond, body, info)| {
                let new_cond = if crate::ast::expr_contains_unknown_op(&cond) {
                    let body_is_blank = info.is_blank;
                    if body_is_blank && else_is_blank {
                        Expr::Literal(Value::Bool(false))
                    } else {
                        cond
                    }
                } else {
                    cond
                };
                (new_cond, body, info)
            })
            .collect();

        Ok(Node::If {
            branches,
            else_body,
        })
    }

    fn parse_unless_tag(&mut self, first_body: &str) -> Result<Node, LiquidError> {
        let condition_str = first_body.trim().strip_prefix("unless").unwrap().trim();
        let condition = parse_condition(condition_str)?;
        let body = self.parse_body(&["elsif", "else", "endunless"])?;
        let body_info = crate::ast::body_info(&body);

        let mut elsif_branches = Vec::new();
        let mut else_body = None;

        loop {
            match self.peek_tag_name() {
                Some("elsif") => {
                    let tag_body = self.consume_tag_body()?;
                    let condition_str = tag_body.trim().strip_prefix("elsif").unwrap().trim();
                    let cond = parse_condition(condition_str)?;
                    let branch_body = self.parse_body(&["elsif", "else", "endunless"])?;
                    let branch_info = crate::ast::body_info(&branch_body);
                    elsif_branches.push((cond, branch_body, branch_info));
                }
                Some("else") => {
                    self.consume_tag_body()?;
                    let body = self.parse_body(&["endunless"])?;
                    let body_info = crate::ast::body_info(&body);
                    else_body = Some((body, body_info));
                }
                Some("endunless") => {
                    self.consume_tag_body()?;
                    break;
                }
                _ => break,
            }
        }

        Ok(Node::Unless {
            condition,
            body,
            body_info,
            elsif_branches,
            else_body,
        })
    }

    fn parse_case_tag(&mut self, first_body: &str) -> Result<Node, LiquidError> {
        let expr_str = first_body.trim().strip_prefix("case").unwrap().trim();
        let expr = parse_expr_from_str(expr_str)?;

        // Content before first when/else is discarded
        let _pre_content = self.parse_body(&["when", "else", "endcase"])?;

        let mut blocks: Vec<(Option<Vec<Expr>>, Vec<Node>, crate::ast::BodyInfo)> = Vec::new();

        loop {
            match self.peek_tag_name() {
                Some("when") => {
                    let tag_body = self.consume_tag_body()?;
                    let values_str = tag_body.trim().strip_prefix("when").unwrap().trim();
                    let values = parse_when_values(values_str)?;
                    let body = self.parse_body(&["when", "else", "endcase"])?;
                    blocks.push((Some(values), body.clone(), crate::ast::body_info(&body)));
                }
                Some("else") => {
                    self.consume_tag_body()?;
                    let body = self.parse_body(&["when", "else", "endcase"])?;
                    blocks.push((None, body.clone(), crate::ast::body_info(&body)));
                }
                Some("endcase") => {
                    self.consume_tag_body()?;
                    break;
                }
                _ => break,
            }
        }

        Ok(Node::Case { expr, blocks })
    }

    fn parse_for_tag(&mut self, first_body: &str) -> Result<Node, LiquidError> {
        let rest = first_body.trim().strip_prefix("for").unwrap().trim();
        let ForParams {
            var,
            iterable,
            limit,
            offset,
            reversed,
        } = parse_for_params(rest)?;
        let body = self.parse_body(&["else", "endfor"])?;
        let usage = for_loop_usage(&body, &var);

        let else_body = if self.peek_tag_name() == Some("else") {
            self.consume_tag_body()?;
            Some(self.parse_body(&["endfor"])?)
        } else {
            None
        };

        if self.peek_tag_name() == Some("endfor") {
            self.consume_tag_body()?;
        }

        let loop_name = for_loop_name(&var, &iterable);
        let offset_slot = for_offset_slot(&loop_name);
        Ok(Node::For {
            var,
            iterable,
            body,
            usage,
            else_body,
            limit,
            offset,
            reversed,
            loop_name,
            offset_slot,
        })
    }

    fn parse_tablerow_tag(&mut self, first_body: &str) -> Result<Node, LiquidError> {
        let rest = first_body.trim().strip_prefix("tablerow").unwrap().trim();
        let TablerowParams {
            var,
            iterable,
            cols,
            limit,
            offset,
        } = parse_tablerow_params(rest)?;
        let body = self.parse_body(&["endtablerow"])?;
        let usage = tablerow_loop_usage(&body, &var);

        if self.peek_tag_name() == Some("endtablerow") {
            self.consume_tag_body()?;
        }

        Ok(Node::Tablerow {
            var,
            iterable,
            body,
            usage,
            cols,
            limit,
            offset,
        })
    }

    fn skip_block_body(&mut self, end_tags: &[&str]) -> Result<(), LiquidError> {
        let mut depth = 0i32;
        while !self.at_end() {
            if let Segment::Tag { body, .. } = &self.segments[self.pos] {
                let tag_name = body.split_whitespace().next().unwrap_or("");
                // Check for nested block openers (if, for, case, etc.)
                if matches!(
                    tag_name,
                    "if" | "unless" | "for" | "tablerow" | "case" | "capture"
                ) {
                    depth += 1;
                } else if matches!(
                    tag_name,
                    "endif" | "endunless" | "endfor" | "endtablerow" | "endcase" | "endcapture"
                ) {
                    if depth == 0 {
                        // This is OUR endif, handled by caller
                        break;
                    }
                    depth -= 1;
                } else if depth == 0 && end_tags.contains(&tag_name) {
                    break;
                }
            }
            self.pos += 1;
        }
        Ok(())
    }

    fn skip_until_end_tag(&mut self, end_tag: &str) {
        // Determine the opening tag name from end_tag (strip "end" prefix)
        let open_tag = end_tag.strip_prefix("end").unwrap_or(end_tag);
        let mut depth: usize = 1;
        while !self.at_end() {
            if let Segment::Tag { body, .. } = &self.segments[self.pos] {
                let tag_name = body.split_whitespace().next().unwrap_or("");
                if tag_name == end_tag {
                    depth -= 1;
                    if depth == 0 {
                        self.pos += 1;
                        return;
                    }
                } else if tag_name == open_tag {
                    depth += 1;
                } else if tag_name == "raw" {
                    // Skip raw blocks entirely
                    self.pos += 1;
                    while !self.at_end() {
                        if let Segment::Tag { body, .. } = &self.segments[self.pos] {
                            let tn = body.split_whitespace().next().unwrap_or("");
                            if tn == "endraw" {
                                self.pos += 1;
                                break;
                            }
                        }
                        self.pos += 1;
                    }
                    continue;
                }
            }
            self.pos += 1;
        }
    }

    fn parse_raw_body(&mut self, end_tag: &str) -> Result<String, LiquidError> {
        let mut raw_text = String::new();
        loop {
            if self.at_end() {
                return Err(LiquidError::Syntax {
                    message: format!(
                        "'{}' tag was never closed",
                        end_tag.strip_prefix("end").unwrap_or(end_tag)
                    ),
                    line: 0,
                    col: 0,
                });
            }
            match &self.segments[self.pos] {
                Segment::Tag { body, .. } => {
                    let tag_name = body.split_whitespace().next().unwrap_or("");
                    if tag_name == end_tag {
                        self.pos += 1;
                        break;
                    }
                    raw_text.push_str("{%");
                    raw_text.push_str(body);
                    raw_text.push_str("%}");
                    self.pos += 1;
                }
                Segment::Object { body, .. } => {
                    raw_text.push_str("{{");
                    raw_text.push_str(body);
                    raw_text.push_str("}}");
                    self.pos += 1;
                }
                Segment::Raw(text) => {
                    raw_text.push_str(text);
                    self.pos += 1;
                }
            }
        }
        Ok(raw_text)
    }

    fn parse_capture_tag(&mut self, first_body: &str) -> Result<Node, LiquidError> {
        let rest = first_body.trim().strip_prefix("capture").unwrap().trim();
        let name = rest
            .trim_matches(|c: char| c == '\'' || c == '"')
            .to_string();
        let body = self.parse_body(&["endcapture"])?;

        if self.peek_tag_name() == Some("endcapture") {
            self.consume_tag_body()?;
        }

        Ok(Node::Capture { name, body })
    }
}

pub fn parse_filtered_expr_strict(source: &str) -> Result<FilteredExpr, LiquidError> {
    let tokens = lexer::tokenize_expression(source)?;
    if tokens.iter().any(|t| matches!(t, Token::Minus)) {
        return Err(LiquidError::Syntax {
            message: "not a valid expression".to_string(),
            line: 0,
            col: 0,
        });
    }
    let mut parser = ExprParser::new(&tokens);
    let result = parser.parse_filtered_expr_strict()?;
    if !parser.at_end() {
        return Err(LiquidError::Syntax {
            message: "unexpected tokens in expression".to_string(),
            line: 0,
            col: parser.pos,
        });
    }
    Ok(result)
}

pub fn parse_filtered_expr(source: &str) -> Result<FilteredExpr, LiquidError> {
    let tokens = lexer::tokenize_expression(source)?;
    let mut parser = ExprParser::new(&tokens);
    parser.parse_filtered_expr()
}

fn parse_condition(source: &str) -> Result<Expr, LiquidError> {
    let tokens = lexer::tokenize_expression(source)?;
    let mut parser = ExprParser::new(&tokens);
    let expr = parser.parse_logical_expr()?;

    // Check for single = immediately after the first expression (before logical operators).
    // In condition context, this means: "0 = 0" should yield UnknownOp("=").
    // We need to re-scan the tokens since the comparison was already parsed above.
    // Actually, Token::Assign in the remaining tokens (not consumed by comparison) means
    // the expr parsed a left-operand and left = unconsumed. Check here.

    // If there are extra tokens after the condition, they may be treated as unknown operators
    // in Ruby Liquid lax mode. E.g., "true true" → error "Unknown operator true".
    // Also, Token::Assign (single =) is an unknown operator in condition context.
    // We combine: And(expr, UnknownOp(op)) so that short-circuit still works correctly.
    if !parser.at_end() {
        if let Some(tok) = parser.peek() {
            let op_name = match tok {
                Token::Assign => "=".to_string(),
                Token::Ident(s) => s.to_string(),
                Token::True => "true".to_string(),
                Token::False => "false".to_string(),
                Token::Nil | Token::Null => "nil".to_string(),
                _ => {
                    // Other extra tokens (e.g., &&) are silently ignored
                    return Ok(expr);
                }
            };
            // Consume remaining tokens to prevent parser errors
            while !parser.at_end() {
                parser.advance();
            }
            // Combine with And so short-circuit evaluation works:
            // If expr is falsy, UnknownOp is never evaluated (no error shown).
            // If expr is truthy, UnknownOp is evaluated and produces the error.
            return Ok(Expr::And(
                Box::new(expr),
                Box::new(Expr::UnknownOp(op_name)),
            ));
        }
    }

    Ok(expr)
}

fn parse_expr_from_str(source: &str) -> Result<Expr, LiquidError> {
    let tokens = lexer::tokenize_expression(source)?;
    let mut parser = ExprParser::new(&tokens);
    parser.parse_expr()
}

fn parse_assign_tag(body: &str, strict: bool) -> Result<Node, LiquidError> {
    let rest = body.trim().strip_prefix("assign").unwrap().trim();
    if let Some(eq_pos) = rest.find('=') {
        let name = rest[..eq_pos].trim().to_string();
        let value_str = rest[eq_pos + 1..].trim();
        let value = if strict {
            parse_filtered_expr_strict(value_str)?
        } else {
            parse_filtered_expr(value_str)?
        };
        Ok(Node::Assign { name, value })
    } else {
        Err(LiquidError::Syntax {
            message: "Invalid assign tag".to_string(),
            line: 0,
            col: 0,
        })
    }
}

fn parse_cycle_tag(body: &str) -> Result<Node, LiquidError> {
    let rest = body.trim().strip_prefix("cycle").unwrap().trim();
    let tokens = lexer::tokenize_expression(rest)?;
    let mut parser = ExprParser::new(&tokens);

    let first = parser.parse_expr()?;

    if parser.check(&Token::Colon) {
        parser.advance();
        let name = Some(first);
        let mut values = Vec::new();
        if !parser.at_end() {
            values.push(parser.parse_expr()?);
        }
        while parser.check(&Token::Comma) {
            parser.advance();
            if parser.at_end() {
                break; // trailing comma - ignore
            }
            values.push(parser.parse_expr()?);
        }
        if values.is_empty() {
            values.push(Expr::Literal(Value::String(String::new())));
        }
        Ok(Node::Cycle {
            name,
            values,
            source_id: next_cycle_id(),
        })
    } else {
        let mut values = vec![first];
        while parser.check(&Token::Comma) {
            parser.advance();
            if parser.at_end() {
                break; // trailing comma - ignore
            }
            values.push(parser.parse_expr()?);
        }
        Ok(Node::Cycle {
            name: None,
            values,
            source_id: next_cycle_id(),
        })
    }
}

fn parse_when_values(source: &str) -> Result<Vec<Expr>, LiquidError> {
    let tokens = lexer::tokenize_expression(source)?;
    let mut parser = ExprParser::new(&tokens);
    let mut values = vec![parser.parse_expr()?];

    while !parser.at_end() {
        if parser.check(&Token::Comma) || parser.check(&Token::Or) {
            parser.advance();
            values.push(parser.parse_expr()?);
        } else {
            break;
        }
    }

    Ok(values)
}

/// Parsed parameters for a `{% for %}` tag.
struct ForParams {
    var: String,
    iterable: Expr,
    limit: Option<Expr>,
    offset: Option<ForOffset>,
    reversed: bool,
}

fn parse_for_params(source: &str) -> Result<ForParams, LiquidError> {
    let tokens = lexer::tokenize_expression(source)?;
    let mut parser = ExprParser::new(&tokens);

    let var = parser.expect_ident()?;
    parser.expect_ident_value("in")?;
    let iterable = parser.parse_range_or_expr()?;

    let mut limit = None;
    let mut offset = None;
    let mut reversed = false;

    while !parser.at_end() {
        if parser.check(&Token::Comma) {
            parser.advance();
            continue;
        }
        if parser.check_ident("limit") {
            parser.advance();
            parser.expect_token(&Token::Colon)?;
            limit = Some(parser.parse_expr()?);
        } else if parser.check_ident("offset") {
            parser.advance();
            parser.expect_token(&Token::Colon)?;
            if parser.check_ident("continue") {
                parser.advance();
                offset = Some(ForOffset::Continue);
            } else {
                offset = Some(ForOffset::Expr(parser.parse_expr()?));
            }
        } else if parser.check_ident("reversed") {
            parser.advance();
            reversed = true;
        } else {
            break;
        }
    }

    Ok(ForParams {
        var,
        iterable,
        limit,
        offset,
        reversed,
    })
}

/// Parsed parameters for a `{% tablerow %}` tag.
struct TablerowParams {
    var: String,
    iterable: Expr,
    cols: Option<Expr>,
    limit: Option<Expr>,
    offset: Option<Expr>,
}

fn parse_tablerow_params(source: &str) -> Result<TablerowParams, LiquidError> {
    let tokens = lexer::tokenize_expression(source)?;
    let mut parser = ExprParser::new(&tokens);

    let var = parser.expect_ident()?;
    parser.expect_ident_value("in")?;
    let iterable = parser.parse_range_or_expr()?;

    let mut cols = None;
    let mut limit = None;
    let mut offset = None;

    while !parser.at_end() {
        if parser.check(&Token::Comma) {
            parser.advance();
            continue;
        }
        if parser.check_ident("cols") {
            parser.advance();
            parser.expect_token(&Token::Colon)?;
            cols = Some(parser.parse_expr()?);
        } else if parser.check_ident("limit") {
            parser.advance();
            parser.expect_token(&Token::Colon)?;
            limit = Some(parser.parse_expr()?);
        } else if parser.check_ident("offset") {
            parser.advance();
            parser.expect_token(&Token::Colon)?;
            offset = Some(parser.parse_expr()?);
        } else {
            break;
        }
    }

    Ok(TablerowParams {
        var,
        iterable,
        cols,
        limit,
        offset,
    })
}

fn parse_render_tag(body: &str) -> Result<Node, LiquidError> {
    let rest = body.trim().strip_prefix("render").unwrap().trim();
    let tokens = lexer::tokenize_expression(rest)?;
    let mut parser = ExprParser::new(&tokens);

    let partial_expr = parser.parse_expr()?;
    let partial = match &partial_expr {
        Expr::Literal(Value::String(s)) => s.clone(),
        _ => {
            return Err(LiquidError::Syntax {
                message: "render tag requires a string literal for the partial name".to_string(),
                line: 0,
                col: 0,
            })
        }
    };

    let mut with = None;
    let mut for_ = None;
    let mut as_ = None;
    let mut kwargs = Vec::new();

    while !parser.at_end() {
        if parser.check(&Token::Comma) {
            parser.advance();
        }

        if parser.check_ident("with") {
            parser.advance();
            let expr = parser.parse_expr()?;
            // Handle `with icon: "foo" as my_icon`
            if parser.check(&Token::Colon) {
                parser.advance();
                let value = parser.parse_expr()?;
                if let Expr::Variable(ref path) = expr {
                    if path.lookups.is_empty() {
                        kwargs.push((path.root.clone(), value));
                    }
                }
            }
            let alias = if parser.check_ident("as") {
                parser.advance();
                Some(parser.expect_ident()?)
            } else {
                None
            };
            with = Some(RenderBinding { expr, alias });
        } else if parser.check_ident("for") {
            parser.advance();
            let for_expr = parser.parse_expr()?;
            // Handle `for icon: false` → for=icon, kwarg icon=false
            if parser.check(&Token::Colon) {
                parser.advance();
                let value = parser.parse_expr()?;
                if let Expr::Variable(ref path) = for_expr {
                    if path.lookups.is_empty() {
                        kwargs.push((path.root.clone(), value));
                    }
                }
                for_ = Some(for_expr);
            } else {
                for_ = Some(for_expr);
            }
            if parser.check_ident("as") {
                parser.advance();
                as_ = Some(parser.expect_ident()?);
            }
        } else if !parser.at_end() {
            match parser.expect_ident() {
                Ok(name) => {
                    if parser.check(&Token::Colon) {
                        parser.advance();
                        if let Ok(value) = parser.parse_expr() {
                            kwargs.push((name, value));
                        }
                    }
                }
                Err(_) => {
                    parser.advance();
                }
            }
        }
    }

    Ok(Node::Render {
        partial,
        with,
        for_,
        as_,
        kwargs,
    })
}

fn parse_include_tag(body: &str) -> Result<Node, LiquidError> {
    let rest = body.trim().strip_prefix("include").unwrap().trim();
    let tokens = lexer::tokenize_expression(rest)?;
    let mut parser = ExprParser::new(&tokens);

    let partial = parser.parse_expr()?;

    let mut with = None;
    let mut for_ = None;
    let mut as_ = None;
    let mut kwargs = Vec::new();

    while !parser.at_end() {
        if parser.check(&Token::Comma) {
            parser.advance();
        }

        if parser.check_ident("with") {
            parser.advance();
            let with_expr = parser.parse_expr()?;
            // Handle `with icon: null` → with=icon, kwarg icon=null
            if parser.check(&Token::Colon) {
                parser.advance();
                let value = parser.parse_expr()?;
                if let Expr::Variable(ref path) = with_expr {
                    if path.lookups.is_empty() {
                        kwargs.push((path.root.clone(), value));
                    }
                }
                with = Some(with_expr);
            } else {
                with = Some(with_expr);
            }
        } else if parser.check_ident("for") {
            parser.advance();
            for_ = Some(parser.parse_expr()?);
        } else if parser.check_ident("as") {
            parser.advance();
            as_ = Some(parser.expect_ident()?);
        } else if !parser.at_end() {
            match parser.expect_ident() {
                Ok(name) => {
                    if parser.check(&Token::Colon) {
                        parser.advance();
                        let value = parser.parse_expr()?;
                        kwargs.push((name, value));
                    }
                }
                Err(_) => {
                    parser.advance();
                } // skip unrecognized token
            }
        }
    }

    Ok(Node::Include {
        partial,
        with,
        for_,
        as_,
        kwargs,
    })
}

/// Parse the body of a `{% liquid ... %}` tag by synthesizing `Segment::Tag` entries — one per
/// non-blank, non-comment line — and running them through the same `TemplateParser` used for
/// normal template segments.  This eliminates a duplicate line-based parse path that previously
/// had to be kept in sync with `parse_body_inner` for every tag type.
fn parse_liquid_tag_body(source: &str) -> Result<Vec<Node>, LiquidError> {
    // Collect trimmed, non-empty, non-comment lines as synthetic Tag segments.
    // Each line is already a subslice of `source` (a &'src str), so the lifetime holds.
    let segments: Vec<Segment<'_>> = source
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                None
            } else {
                Some(Segment::Tag {
                    body: trimmed,
                    trim_left: false,
                    trim_right: false,
                })
            }
        })
        .collect();

    let mut parser = TemplateParser::new(&segments, false);
    parser.parse_body(&[])
}

struct ExprParser<'a, 'src> {
    tokens: &'a [Token<'src>],
    pos: usize,
}

impl<'a, 'src> ExprParser<'a, 'src> {
    fn new(tokens: &'a [Token<'src>]) -> Self {
        ExprParser { tokens, pos: 0 }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> Option<&Token<'src>> {
        self.tokens.get(self.pos)
    }

    fn advance(&mut self) -> Option<&Token<'src>> {
        if self.pos < self.tokens.len() {
            let t = &self.tokens[self.pos];
            self.pos += 1;
            Some(t)
        } else {
            None
        }
    }

    fn check(&self, token: &Token) -> bool {
        self.peek()
            .is_some_and(|t| std::mem::discriminant(t) == std::mem::discriminant(token))
    }

    fn check_ident(&self, name: &str) -> bool {
        matches!(self.peek(), Some(Token::Ident(s)) if s.eq_ignore_ascii_case(name))
    }

    fn expect_token(&mut self, expected: &Token) -> Result<(), LiquidError> {
        if self.check(expected) {
            self.advance();
            Ok(())
        } else {
            Err(LiquidError::Syntax {
                message: format!("Expected {:?}", expected),
                line: 0,
                col: self.pos,
            })
        }
    }

    fn expect_ident(&mut self) -> Result<String, LiquidError> {
        match self.peek() {
            Some(Token::Ident(s)) => {
                let name = s.to_string();
                self.advance();
                Ok(name)
            }
            Some(Token::Empty) => {
                self.advance();
                Ok("empty".to_string())
            }
            Some(Token::Blank) => {
                self.advance();
                Ok("blank".to_string())
            }
            Some(Token::Nil) | Some(Token::Null) => {
                self.advance();
                Ok("nil".to_string())
            }
            Some(Token::True) => {
                self.advance();
                Ok("true".to_string())
            }
            Some(Token::False) => {
                self.advance();
                Ok("false".to_string())
            }
            _ => Err(LiquidError::Syntax {
                message: format!("Expected identifier, got {:?}", self.peek()),
                line: 0,
                col: self.pos,
            }),
        }
    }

    fn expect_ident_value(&mut self, expected: &str) -> Result<(), LiquidError> {
        match self.peek() {
            Some(Token::Ident(s)) if s.eq_ignore_ascii_case(expected) => {
                self.advance();
                Ok(())
            }
            _ => Err(LiquidError::Syntax {
                message: format!("Expected '{}'", expected),
                line: 0,
                col: self.pos,
            }),
        }
    }

    fn parse_filtered_expr_strict(&mut self) -> Result<FilteredExpr, LiquidError> {
        let base = self.parse_logical_expr()?;
        let mut filters = Vec::new();

        while self.check(&Token::Pipe) {
            self.advance();
            if self.at_end() || self.check(&Token::Pipe) {
                return Err(LiquidError::Syntax {
                    message: "expected filter name".to_string(),
                    line: 0,
                    col: self.pos,
                });
            }
            let name = self.expect_ident()?;
            let mut args = Vec::new();
            let mut kwargs = Vec::new();

            let mut leading_kwargs = false;
            if self.check(&Token::Colon) {
                self.advance();
                leading_kwargs = self.parse_filter_args(&mut args, &mut kwargs)?;
            }

            filters.push(Filter {
                name,
                args,
                kwargs,
                leading_kwargs,
            });
        }

        Ok(FilteredExpr { base, filters })
    }

    fn parse_filtered_expr(&mut self) -> Result<FilteredExpr, LiquidError> {
        let base = self.parse_logical_expr()?;
        let mut filters = Vec::new();
        let mut bad_quote_before_filter = false;

        while self.check(&Token::BadQuote) || self.check(&Token::Pipe) {
            while self.check(&Token::BadQuote) {
                self.advance();
                bad_quote_before_filter = true;
            }

            if !self.check(&Token::Pipe) {
                continue;
            }

            self.advance();
            if self.at_end() || self.check(&Token::Pipe) {
                continue;
            }
            match self.peek() {
                Some(Token::Ident(_)) | Some(Token::Empty) | Some(Token::Blank) => {}
                _ => continue,
            }
            let name = self.expect_ident()?;
            let mut args = Vec::new();
            let mut kwargs = Vec::new();

            let mut leading_kwargs = false;
            if self.check(&Token::Colon) {
                self.advance();
                leading_kwargs = self.parse_filter_args(&mut args, &mut kwargs)?;
            }

            if bad_quote_before_filter && (!args.is_empty() || !kwargs.is_empty()) {
                bad_quote_before_filter = false;
                continue;
            }

            bad_quote_before_filter = false;

            filters.push(Filter {
                name,
                args,
                kwargs,
                leading_kwargs,
            });
        }

        Ok(FilteredExpr { base, filters })
    }

    fn parse_filter_args(
        &mut self,
        args: &mut Vec<Expr>,
        kwargs: &mut Vec<(String, Expr)>,
    ) -> Result<bool, LiquidError> {
        if self.at_end() || self.check(&Token::Pipe) {
            return Ok(false);
        }

        let mut leading_kwargs = false;

        if self.is_kwarg() {
            leading_kwargs = true;
            let name = self.expect_ident()?;
            self.expect_token(&Token::Colon)?;
            let value = self.parse_expr()?;
            kwargs.push((name, value));
        } else {
            args.push(self.parse_expr()?);
        }

        while self.check(&Token::Comma) {
            self.advance();
            // Handle trailing comma: skip if next is pipe, end, or another comma
            if self.at_end() || self.check(&Token::Pipe) || self.check(&Token::Comma) {
                continue;
            }
            if self.is_kwarg() {
                let name = self.expect_ident()?;
                self.expect_token(&Token::Colon)?;
                let value = self.parse_expr()?;
                kwargs.push((name, value));
            } else {
                match self.parse_expr() {
                    Ok(expr) => args.push(expr),
                    Err(_) => break,
                }
            }
        }

        Ok(leading_kwargs)
    }

    fn is_kwarg(&self) -> bool {
        if self.pos + 1 < self.tokens.len() {
            matches!(
                (&self.tokens[self.pos], &self.tokens[self.pos + 1]),
                (Token::Ident(_), Token::Colon)
                    | (Token::Empty, Token::Colon)
                    | (Token::Blank, Token::Colon)
            )
        } else {
            false
        }
    }

    fn parse_logical_expr(&mut self) -> Result<Expr, LiquidError> {
        let left = self.parse_comparison_expr()?;

        if self.check(&Token::And) {
            self.advance();
            let right = self.parse_logical_expr()?;
            Ok(Expr::And(Box::new(left), Box::new(right)))
        } else if self.check(&Token::Or) {
            self.advance();
            let right = self.parse_logical_expr()?;
            Ok(Expr::Or(Box::new(left), Box::new(right)))
        } else {
            Ok(left)
        }
    }

    fn parse_comparison_expr(&mut self) -> Result<Expr, LiquidError> {
        let left = self.parse_expr()?;

        let op = match self.peek() {
            Some(Token::Eq) => Some(CompOp::Eq),
            Some(Token::Neq) => Some(CompOp::Neq),
            Some(Token::Lt) => Some(CompOp::Lt),
            Some(Token::LtEq) => Some(CompOp::LtEq),
            Some(Token::Gt) => Some(CompOp::Gt),
            Some(Token::GtEq) => Some(CompOp::GtEq),
            Some(Token::Contains) => Some(CompOp::Contains),
            _ => None,
        };

        if let Some(op) = op {
            self.advance();
            // Lax mode: if right side is missing, return left as-is
            match self.parse_expr() {
                Ok(right) => Ok(Expr::Comparison {
                    left: Box::new(left),
                    op,
                    right: Box::new(right),
                }),
                Err(_) => Ok(left),
            }
        } else {
            Ok(left)
        }
    }

    fn parse_range_or_expr(&mut self) -> Result<Expr, LiquidError> {
        if self.check(&Token::LParen) {
            self.advance();
            let start = self.parse_expr()?;
            let _ = self.expect_token(&Token::DotDot);
            // Handle extra dots: (1...5) → DotDot consumed, next may be:
            // - FloatLit(0.5) from ".5" (legacy behavior, but now `.5` is parsed as Ident("5"))
            // - Ident("5") from ".5" (new behavior: leading-dot digits become idents)
            let end = if let Some(Token::FloatLit(f)) = self.peek() {
                let f = *f;
                if f > 0.0 && f < 1.0 {
                    self.advance();
                    let s = format!("{}", f);
                    let digits = &s[2..]; // skip "0."
                    let n: i64 = digits.parse().unwrap_or(0);
                    Expr::Literal(Value::Int(n))
                } else {
                    self.parse_expr()?
                }
            } else if let Some(Token::Ident(s)) = self.peek() {
                // Handle (1...5) where .5 becomes Ident("5") with all-digit ident
                let is_digit_ident = s.chars().all(|c| c.is_ascii_digit());
                if is_digit_ident {
                    let n: i64 = s.parse().unwrap_or(0);
                    self.advance();
                    Expr::Literal(Value::Int(n))
                } else {
                    self.parse_expr()?
                }
            } else {
                self.parse_expr()?
            };
            let _ = self.expect_token(&Token::RParen);
            Ok(Expr::Range(Box::new(start), Box::new(end)))
        } else {
            self.parse_expr()
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, LiquidError> {
        let mut expr = self.parse_primary()?;

        loop {
            if self.check(&Token::Dot) {
                self.advance();
                let prop = self.expect_ident()?;
                expr = add_lookup(expr, Lookup::Dot(prop));
            } else if self.check(&Token::LBracket) {
                self.advance();
                let index = self.parse_expr()?;
                self.expect_token(&Token::RBracket)?;
                expr = add_lookup(expr, Lookup::Index(index));
            } else if self.check(&Token::FatArrow) {
                // Ruby Liquid: foo=>bar is equivalent to foo.bar (property access)
                self.advance();
                let prop = self.expect_ident()?;
                expr = add_lookup(expr, Lookup::Dot(prop));
            } else {
                break;
            }
        }

        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, LiquidError> {
        match self.peek() {
            Some(Token::StringLit(_)) => {
                if let Some(Token::StringLit(s)) = self.advance() {
                    Ok(Expr::Literal(Value::String(s.to_string())))
                } else {
                    unreachable!()
                }
            }
            Some(Token::IntLit(_)) => {
                if let Some(Token::IntLit(n)) = self.advance() {
                    Ok(Expr::Literal(Value::Int(*n)))
                } else {
                    unreachable!()
                }
            }
            Some(Token::BigIntLit(_)) => {
                if let Some(Token::BigIntLit(n)) = self.advance() {
                    Ok(Expr::Literal(Value::BigInt(n.clone())))
                } else {
                    unreachable!()
                }
            }
            Some(Token::FloatLit(_)) => {
                if let Some(Token::FloatLit(f)) = self.advance() {
                    Ok(Expr::Literal(Value::Float(*f)))
                } else {
                    unreachable!()
                }
            }
            Some(Token::True) => {
                if self.is_keyword_as_variable() {
                    self.parse_variable_path()
                } else {
                    self.advance();
                    Ok(Expr::Literal(Value::Bool(true)))
                }
            }
            Some(Token::False) => {
                if self.is_keyword_as_variable() {
                    self.parse_variable_path()
                } else {
                    self.advance();
                    Ok(Expr::Literal(Value::Bool(false)))
                }
            }
            Some(Token::Nil) | Some(Token::Null) => {
                if self.is_keyword_as_variable() {
                    self.parse_variable_path()
                } else {
                    self.advance();
                    Ok(Expr::Literal(Value::Nil))
                }
            }
            Some(Token::Empty) => {
                if self.is_keyword_as_variable() {
                    self.parse_variable_path()
                } else {
                    self.advance();
                    Ok(Expr::Literal(Value::String(
                        crate::value::SENTINEL_EMPTY.to_string(),
                    )))
                }
            }
            Some(Token::Blank) => {
                if self.is_keyword_as_variable() {
                    self.parse_variable_path()
                } else {
                    self.advance();
                    Ok(Expr::Literal(Value::String(
                        crate::value::SENTINEL_BLANK.to_string(),
                    )))
                }
            }
            Some(Token::LParen) => {
                self.advance();
                let inner = self.parse_logical_expr()?;
                if self.check(&Token::DotDot) {
                    self.advance();
                    // Handle extra dots: (1...5) → DotDot + FloatLit(0.5)
                    // Detect float that was actually ".N" from extra dots
                    let end = if let Some(Token::FloatLit(f)) = self.peek() {
                        let f = *f;
                        if f > 0.0 && f < 1.0 {
                            self.advance();
                            let n = (f * 10f64.powi((format!("{}", f).len() - 2) as i32)).round()
                                as i64;
                            Expr::Literal(Value::Int(n))
                        } else {
                            while self.check(&Token::Dot) {
                                self.advance();
                            }
                            self.parse_logical_expr()?
                        }
                    } else {
                        while self.check(&Token::Dot) {
                            self.advance();
                        }
                        self.parse_logical_expr()?
                    };
                    let _ = self.expect_token(&Token::RParen);
                    Ok(Expr::Range(Box::new(inner), Box::new(end)))
                } else {
                    let _ = self.expect_token(&Token::RParen);
                    Ok(inner)
                }
            }
            Some(Token::LBracket) => {
                self.advance();
                let remaining_rbrackets = self.tokens[self.pos..]
                    .iter()
                    .filter(|token| matches!(token, Token::RBracket))
                    .count();

                if self.check(&Token::LBracket) && remaining_rbrackets < 2 {
                    self.advance();
                    let index_expr = self.parse_expr()?;
                    let _ = self.expect_token(&Token::RBracket);
                    return Ok(Expr::Variable(VariablePath {
                        root: String::new(),
                        lookups: vec![Lookup::Index(index_expr)],
                    }));
                }
                // Check if this is an array literal [1, 2, 3] vs dynamic index [key]
                // Array literal: starts with a literal value or is empty
                // Ruby Liquid doesn't support array literals in expressions.
                // [1, 2, 3] is always a dynamic lookup [key] where key is the first element.
                let is_array_literal = false;

                if is_array_literal {
                    let mut items = Vec::new();
                    while !self.at_end() && !self.check(&Token::RBracket) {
                        match self.parse_expr() {
                            Ok(expr) => items.push(expr),
                            Err(_) => break,
                        }
                        if self.check(&Token::Comma) {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    let _ = self.expect_token(&Token::RBracket);
                    Ok(Expr::Array(items))
                } else {
                    match self.parse_expr() {
                        Ok(index_expr) => {
                            let _ = self.expect_token(&Token::RBracket);
                            let mut lookups = vec![Lookup::Index(index_expr)];
                            loop {
                                if self.check(&Token::Dot) {
                                    self.advance();
                                    match self.expect_ident() {
                                        Ok(prop) => lookups.push(Lookup::Dot(prop)),
                                        Err(_) => break,
                                    }
                                } else if self.check(&Token::LBracket) {
                                    self.advance();
                                    match self.parse_expr() {
                                        Ok(idx) => {
                                            let _ = self.expect_token(&Token::RBracket);
                                            lookups.push(Lookup::Index(idx));
                                        }
                                        Err(_) => break,
                                    }
                                } else {
                                    break;
                                }
                            }
                            Ok(Expr::Variable(VariablePath {
                                root: String::new(),
                                lookups,
                            }))
                        }
                        Err(_) => Ok(Expr::Literal(Value::Nil)),
                    }
                }
            }
            Some(Token::Ident(_)) => self.parse_variable_path(),
            _ => {
                // Lax tolerance: return Nil for unparseable expressions
                Ok(Expr::Literal(Value::Nil))
            }
        }
    }

    fn is_keyword_as_variable(&self) -> bool {
        if self.pos + 1 < self.tokens.len() {
            matches!(self.tokens[self.pos + 1], Token::Dot | Token::LBracket)
        } else {
            false
        }
    }

    fn parse_variable_path(&mut self) -> Result<Expr, LiquidError> {
        let root = self.expect_ident()?;
        let mut lookups = Vec::new();

        loop {
            if self.check(&Token::Dot) {
                self.advance();
                let prop = self.expect_ident()?;
                lookups.push(Lookup::Dot(prop));
            } else if self.check(&Token::LBracket) {
                self.advance();
                let index = self.parse_expr()?;
                self.expect_token(&Token::RBracket)?;
                lookups.push(Lookup::Index(index));
            } else {
                break;
            }
        }

        Ok(Expr::Variable(VariablePath { root, lookups }))
    }
}

fn add_lookup(expr: Expr, lookup: Lookup) -> Expr {
    match expr {
        Expr::Variable(mut path) => {
            path.lookups.push(lookup);
            Expr::Variable(path)
        }
        _ => {
            let root = format!("__expr_{:p}", &expr);
            Expr::Variable(VariablePath {
                root,
                lookups: vec![lookup],
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{CompOp, Expr, ForOffset, Lookup, Node};

    fn parse_cond(src: &str) -> Expr {
        let tokens = lexer::tokenize_expression(src).unwrap();
        let mut parser = ExprParser::new(&tokens);
        parser.parse_logical_expr().unwrap()
    }

    fn parse_filt(src: &str) -> FilteredExpr {
        parse_filtered_expr(src).unwrap()
    }

    #[test]
    fn and_or_right_associative() {
        let expr = parse_cond("a and b or c");
        match expr {
            Expr::And(left, right) => {
                assert!(matches!(*left, Expr::Variable(_)));
                match *right {
                    Expr::Or(b, c) => {
                        assert!(matches!(*b, Expr::Variable(_)));
                        assert!(matches!(*c, Expr::Variable(_)));
                    }
                    _ => panic!("expected Or as right child of And"),
                }
            }
            _ => panic!("expected And at top level, got: {:?}", expr),
        }
    }

    #[test]
    fn or_and_right_associative() {
        let expr = parse_cond("a or b and c");
        match expr {
            Expr::Or(left, right) => {
                assert!(matches!(*left, Expr::Variable(_)));
                match *right {
                    Expr::And(b, c) => {
                        assert!(matches!(*b, Expr::Variable(_)));
                        assert!(matches!(*c, Expr::Variable(_)));
                    }
                    _ => panic!("expected And as right child of Or"),
                }
            }
            _ => panic!("expected Or at top level"),
        }
    }

    #[test]
    fn keyword_empty_as_variable_with_dot() {
        let expr = parse_filt("empty.size");
        match &expr.base {
            Expr::Variable(path) => {
                assert_eq!(path.root, "empty");
                assert_eq!(path.lookups.len(), 1);
                assert!(matches!(&path.lookups[0], Lookup::Dot(s) if s == "size"));
            }
            _ => panic!("expected Variable for empty.size"),
        }
    }

    #[test]
    fn keyword_nil_as_variable_with_dot() {
        let expr = parse_filt("nil.property");
        match &expr.base {
            Expr::Variable(path) => {
                assert_eq!(path.root, "nil");
                assert_eq!(path.lookups.len(), 1);
                assert!(matches!(&path.lookups[0], Lookup::Dot(s) if s == "property"));
            }
            _ => panic!("expected Variable for nil.property"),
        }
    }

    #[test]
    fn keyword_true_as_variable_with_bracket() {
        let expr = parse_filt("true[0]");
        match &expr.base {
            Expr::Variable(path) => {
                assert_eq!(path.root, "true");
                assert_eq!(path.lookups.len(), 1);
            }
            _ => panic!("expected Variable for true[0]"),
        }
    }

    #[test]
    fn standalone_true_is_literal() {
        let expr = parse_filt("true");
        assert!(matches!(expr.base, Expr::Literal(Value::Bool(true))));
    }

    #[test]
    fn standalone_nil_is_literal() {
        let expr = parse_filt("nil");
        assert!(matches!(expr.base, Expr::Literal(Value::Nil)));
    }

    #[test]
    fn for_loop_params_basic() {
        let nodes = parse("{% for i in items %}{{ i }}{% endfor %}").unwrap();
        match &nodes[0] {
            Node::For {
                var,
                reversed,
                limit,
                offset,
                ..
            } => {
                assert_eq!(var, "i");
                assert!(!reversed);
                assert!(limit.is_none());
                assert!(offset.is_none());
            }
            _ => panic!("expected For node"),
        }
    }

    #[test]
    fn for_loop_with_limit_and_offset() {
        let nodes = parse("{% for i in items limit:5 offset:2 %}x{% endfor %}").unwrap();
        match &nodes[0] {
            Node::For { limit, offset, .. } => {
                assert!(limit.is_some());
                match offset {
                    Some(ForOffset::Expr(_)) => {}
                    _ => panic!("expected Expr offset"),
                }
            }
            _ => panic!("expected For node"),
        }
    }

    #[test]
    fn for_loop_reversed() {
        let nodes = parse("{% for i in items reversed %}x{% endfor %}").unwrap();
        match &nodes[0] {
            Node::For { reversed, .. } => assert!(*reversed),
            _ => panic!("expected For node"),
        }
    }

    #[test]
    fn for_loop_offset_continue() {
        let nodes = parse("{% for i in items offset:continue %}x{% endfor %}").unwrap();
        match &nodes[0] {
            Node::For { offset, .. } => {
                assert!(matches!(offset, Some(ForOffset::Continue)));
            }
            _ => panic!("expected For node"),
        }
    }

    #[test]
    fn filter_chain_parsing() {
        let expr = parse_filt("x | upcase | append: 'y'");
        assert!(matches!(expr.base, Expr::Variable(_)));
        assert_eq!(expr.filters.len(), 2);
        assert_eq!(expr.filters[0].name, "upcase");
        assert_eq!(expr.filters[0].args.len(), 0);
        assert_eq!(expr.filters[1].name, "append");
        assert_eq!(expr.filters[1].args.len(), 1);
    }

    #[test]
    fn filter_with_multiple_args() {
        let expr = parse_filt("x | replace: 'a', 'b'");
        assert_eq!(expr.filters.len(), 1);
        assert_eq!(expr.filters[0].name, "replace");
        assert_eq!(expr.filters[0].args.len(), 2);
    }

    #[test]
    fn range_expression() {
        let nodes = parse("{% for i in (1..10) %}x{% endfor %}").unwrap();
        match &nodes[0] {
            Node::For { iterable, .. } => {
                assert!(matches!(iterable, Expr::Range(_, _)));
            }
            _ => panic!("expected For node"),
        }
    }

    #[test]
    fn comparison_operators_parse() {
        let expr = parse_cond("a == b");
        match expr {
            Expr::Comparison { op, .. } => assert_eq!(op, CompOp::Eq),
            _ => panic!("expected Comparison"),
        }

        let expr = parse_cond("a != b");
        match expr {
            Expr::Comparison { op, .. } => assert_eq!(op, CompOp::Neq),
            _ => panic!("expected Comparison"),
        }

        let expr = parse_cond("a contains b");
        match expr {
            Expr::Comparison { op, .. } => assert_eq!(op, CompOp::Contains),
            _ => panic!("expected Comparison"),
        }
    }

    #[test]
    fn simple_variable_path() {
        let expr = parse_filt("product.title");
        match &expr.base {
            Expr::Variable(path) => {
                assert_eq!(path.root, "product");
                assert_eq!(path.lookups.len(), 1);
                assert!(matches!(&path.lookups[0], Lookup::Dot(s) if s == "title"));
            }
            _ => panic!("expected Variable"),
        }
    }

    #[test]
    fn nested_bracket_access() {
        let expr = parse_filt("a[0][1]");
        match &expr.base {
            Expr::Variable(path) => {
                assert_eq!(path.root, "a");
                assert_eq!(path.lookups.len(), 2);
            }
            _ => panic!("expected Variable"),
        }
    }

    #[test]
    fn assign_tag_parses() {
        let nodes = parse("{% assign x = 'hello' %}").unwrap();
        match &nodes[0] {
            Node::Assign { name, .. } => assert_eq!(name, "x"),
            _ => panic!("expected Assign node"),
        }
    }

    #[test]
    fn if_elsif_else_parses() {
        let nodes = parse("{% if a %}1{% elsif b %}2{% else %}3{% endif %}").unwrap();
        match &nodes[0] {
            Node::If {
                branches,
                else_body,
            } => {
                assert_eq!(branches.len(), 2);
                assert!(else_body.is_some());
            }
            _ => panic!("expected If node"),
        }
    }

    #[test]
    fn unless_tag_parses() {
        let nodes = parse("{% unless false %}yes{% endunless %}").unwrap();
        assert!(matches!(&nodes[0], Node::Unless { .. }));
    }

    #[test]
    fn case_tag_parses() {
        let nodes = parse("{% case x %}{% when 1 %}one{% when 2 %}two{% else %}other{% endcase %}")
            .unwrap();
        match &nodes[0] {
            Node::Case { blocks, .. } => {
                assert_eq!(blocks.len(), 3);
            }
            _ => panic!("expected Case node"),
        }
    }

    #[test]
    fn increment_decrement_parse() {
        let nodes = parse("{% increment x %}{% decrement y %}").unwrap();
        assert!(matches!(&nodes[0], Node::Increment { name } if name == "x"));
        assert!(matches!(&nodes[1], Node::Decrement { name } if name == "y"));
    }

    #[test]
    fn capture_tag_parses() {
        let nodes = parse("{% capture my_var %}content{% endcapture %}").unwrap();
        match &nodes[0] {
            Node::Capture { name, body } => {
                assert_eq!(name, "my_var");
                assert_eq!(body.len(), 1);
            }
            _ => panic!("expected Capture node"),
        }
    }

    #[test]
    fn comment_tag_parses() {
        let nodes = parse("{% comment %}ignored{% endcomment %}").unwrap();
        assert!(matches!(&nodes[0], Node::Comment));
    }

    #[test]
    fn raw_tag_parses() {
        let nodes = parse("{% raw %}{{ not_parsed }}{% endraw %}").unwrap();
        match &nodes[0] {
            Node::Raw(text) => assert!(text.contains("{{ not_parsed }}")),
            _ => panic!("expected Raw node"),
        }
    }

    #[test]
    fn string_literal_in_output() {
        let expr = parse_filt("'hello world'");
        assert!(matches!(
            &expr.base,
            Expr::Literal(Value::String(s)) if s == "hello world"
        ));
    }

    #[test]
    fn integer_literal_in_output() {
        let expr = parse_filt("42");
        assert!(matches!(&expr.base, Expr::Literal(Value::Int(42))));
    }

    #[test]
    fn float_literal_in_output() {
        let expr = parse_filt("3.15");
        match &expr.base {
            Expr::Literal(Value::Float(f)) => assert!((*f - 3.15).abs() < 1e-10),
            _ => panic!("expected Float literal"),
        }
    }

    #[test]
    fn filter_with_kwargs() {
        let expr = parse_filt("x | default: 'fallback', allow_false: true");
        assert_eq!(expr.filters.len(), 1);
        assert_eq!(expr.filters[0].name, "default");
        assert_eq!(expr.filters[0].args.len(), 1);
        assert_eq!(expr.filters[0].kwargs.len(), 1);
        assert_eq!(expr.filters[0].kwargs[0].0, "allow_false");
    }

    #[test]
    fn unclosed_if_returns_error() {
        let result = parse("{% if true %}content");
        assert!(result.is_err());
    }

    #[test]
    fn liquid_tag_parses() {
        let nodes = parse("{% liquid\nassign x = 1\necho x\n%}").unwrap();
        match &nodes[0] {
            Node::Liquid { body } => {
                assert_eq!(body.len(), 2);
                assert!(matches!(&body[0], Node::Assign { .. }));
                assert!(matches!(&body[1], Node::Echo { .. }));
            }
            _ => panic!("expected Liquid node"),
        }
    }

    #[test]
    fn render_tag_parses() {
        let nodes = parse("{% render 'partial' %}").unwrap();
        match &nodes[0] {
            Node::Render { partial, .. } => assert_eq!(partial, "partial"),
            _ => panic!("expected Render node"),
        }
    }

    #[test]
    fn include_tag_parses() {
        let nodes = parse("{% include 'snippet' %}").unwrap();
        assert!(matches!(&nodes[0], Node::Include { .. }));
    }
}
