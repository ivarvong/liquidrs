//! Core rendering engine and AST evaluator for the Liquid template runtime.
//!
//! This module walks the parsed AST produced by `parser.rs` and renders each node
//! into output collected as a byte vector. It manages scope push/pop lifecycles,
//! propagates interrupt signals (break/continue) through the evaluation stack,
//! applies blank-body optimization to suppress whitespace-only blocks, and supports
//! both strict and inline error rendering modes. Filter application is delegated to
//! `filters.rs`, and variable resolution is handled by `context.rs`.

use crate::fastmap::{new_index_map, with_capacity_index_map, IndexMap};

use crate::ast::*;
use crate::error::LiquidError;
use crate::parser;
use crate::runtime::context::Context;
use crate::runtime::filters;
use crate::runtime::interrupts::Interrupt;
use crate::value::{key_to_output, ForloopObject, TablerowloopObject, Value};
use std::sync::Arc;

/// Maximum output buffer size (100 MB). Renders that exceed this limit return
/// a MemoryLimit error rather than consuming unbounded memory.
const MAX_OUTPUT_BYTES: usize = 100 * 1024 * 1024;

/// Maximum number of render steps (node evaluations + loop iterations).
/// Prevents unbounded CPU consumption from pathological templates.
const MAX_RENDER_STEPS: usize = 5_000_000;

/// Check output size against the limit. Called after writes to the output buffer.
#[inline]
fn check_output_limit(out: &[u8]) -> Result<(), LiquidError> {
    if out.len() > MAX_OUTPUT_BYTES {
        Err(LiquidError::MemoryLimit)
    } else {
        Ok(())
    }
}

/// Increment the render step counter and check against the limit.
#[inline]
fn count_step(ctx: &mut Context) -> Result<(), LiquidError> {
    ctx.render_step_count += 1;
    if ctx.render_step_count > MAX_RENDER_STEPS {
        Err(LiquidError::render_at(
            "Resource limits exceeded",
            ctx.current_line,
        ))
    } else {
        Ok(())
    }
}

/// Push a UTF-8 string slice into a byte output buffer.
#[inline]
fn push_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
}

#[inline]
fn push_usize(out: &mut Vec<u8>, value: usize) {
    let mut buf = itoa::Buffer::new();
    out.extend_from_slice(buf.format(value).as_bytes());
}

#[inline]
fn push_tablerow_open(out: &mut Vec<u8>, row: usize, leading_newline: bool) {
    push_str(out, "<tr class=\"row");
    push_usize(out, row);
    if leading_newline {
        push_str(out, "\">\n");
    } else {
        push_str(out, "\">");
    }
}

#[inline]
fn push_tablecell_open(out: &mut Vec<u8>, col: usize) {
    push_str(out, "<td class=\"col");
    push_usize(out, col);
    push_str(out, "\">");
}

enum SegmentControl {
    Continue,
    Break,
}

/// Renders a slice of AST nodes into a byte vector by walking the tree with the given context.
pub fn render(nodes: &[Node], ctx: &mut Context) -> Result<Vec<u8>, LiquidError> {
    let mut output: Vec<u8> = Vec::with_capacity(1024);
    render_nodes(nodes, ctx, &mut output)?;
    // Ruby Liquid blank optimization: if the entire template output is whitespace-only
    // AND the template consists entirely of blank nodes, strip the output
    if crate::ast::nodes_are_blank(nodes) && output.iter().all(|&b| b.is_ascii_whitespace()) {
        output.clear();
    }
    Ok(output)
}

fn render_body_with_blank_opt(
    nodes: &[Node],
    body_info: BodyInfo,
    ctx: &mut Context,
    output: &mut Vec<u8>,
) -> Result<(), LiquidError> {
    if body_info.is_blank {
        let mut temp: Vec<u8> = Vec::new();
        render_nodes(nodes, ctx, &mut temp)?;
        if !temp.iter().all(|&b| b.is_ascii_whitespace()) {
            output.extend_from_slice(&temp);
        }
    } else {
        render_nodes(nodes, ctx, output)?;
    }
    Ok(())
}

fn render_nodes(
    nodes: &[Node],
    ctx: &mut Context,
    output: &mut Vec<u8>,
) -> Result<(), LiquidError> {
    ctx.render_depth += 1;
    if ctx.render_depth > 600 {
        ctx.render_depth -= 1;
        return Err(LiquidError::render_at("Nesting too deep", ctx.current_line));
    }
    for node in nodes {
        count_step(ctx)?;
        check_output_limit(output)?;
        if ctx.render_errors {
            match render_node(node, ctx, output) {
                Ok(()) => {}
                Err(LiquidError::Render { message, line }) => {
                    let tmpl = if ctx.template_name.is_empty() {
                        format!(" (line {})", line)
                    } else {
                        format!(" ({} line {})", ctx.template_name, line)
                    };
                    push_str(output, &format!("Liquid error{}: {}", tmpl, message));
                }
                Err(LiquidError::Syntax { message, line, .. }) => {
                    // Syntax errors from partials are output inline in render_errors mode.
                    // Rendering continues after the error (template text after the include still renders).
                    let tmpl = if ctx.template_name.is_empty() {
                        if line > 0 {
                            format!(" (line {})", line)
                        } else {
                            String::new()
                        }
                    } else {
                        format!(
                            " ({} line {})",
                            ctx.template_name,
                            if line > 0 { line } else { 1 }
                        )
                    };
                    push_str(output, &format!("Liquid syntax error{}: {}", tmpl, message));
                }
                Err(LiquidError::FileNotFound { name }) => {
                    // File not found errors output inline in render_errors mode
                    let tmpl = if ctx.template_name.is_empty() {
                        format!(" (line {})", ctx.current_line)
                    } else {
                        format!(" ({} line {})", ctx.template_name, ctx.current_line)
                    };
                    push_str(
                        output,
                        &format!("Liquid error{}: Could not find asset {}", tmpl, name),
                    );
                }
                Err(e) => {
                    ctx.render_depth -= 1;
                    return Err(e);
                }
            }
        } else {
            render_node(node, ctx, output)?;
        }
        if ctx.has_interrupt() {
            break;
        }
    }
    ctx.render_depth -= 1;
    Ok(())
}

fn render_node(node: &Node, ctx: &mut Context, output: &mut Vec<u8>) -> Result<(), LiquidError> {
    match node {
        Node::Text(text) => {
            ctx.current_line += text.newline_count;
            push_str(output, &text.text);
        }

        Node::Output { expr } => {
            append_filtered_expr_output(expr, ctx, output)?;
        }

        Node::Assign { name, value } => match eval_filtered_expr(value, ctx) {
            Ok(val) => ctx.assign(name.clone(), val),
            Err(LiquidError::Render { .. }) => {}
            Err(err) => return Err(err),
        },

        Node::Capture { name, body } => {
            let mut captured: Vec<u8> = Vec::new();
            render_nodes(body, ctx, &mut captured)?;
            let captured_str = String::from_utf8_lossy(&captured).into_owned();
            ctx.assign(name.clone(), Value::String(captured_str));
        }

        Node::If {
            branches,
            else_body,
        } => {
            let mut rendered = false;
            for (condition, body, body_info) in branches {
                let val = eval_expr(condition, ctx)?;
                if val.is_truthy() {
                    render_body_with_blank_opt(body, *body_info, ctx, output)?;
                    rendered = true;
                    break;
                }
            }
            if !rendered {
                if let Some((else_body, body_info)) = else_body {
                    render_body_with_blank_opt(else_body, *body_info, ctx, output)?;
                }
            }
        }

        Node::Unless {
            condition,
            body,
            body_info,
            elsif_branches,
            else_body,
        } => {
            let val = eval_expr(condition, ctx)?;
            if !val.is_truthy() {
                render_body_with_blank_opt(body, *body_info, ctx, output)?;
            } else {
                let mut rendered = false;
                for (cond, branch_body, branch_info) in elsif_branches {
                    let v = eval_expr(cond, ctx)?;
                    if v.is_truthy() {
                        render_body_with_blank_opt(branch_body, *branch_info, ctx, output)?;
                        rendered = true;
                        break;
                    }
                }
                if !rendered {
                    if let Some((else_body, branch_info)) = else_body {
                        render_body_with_blank_opt(else_body, *branch_info, ctx, output)?;
                    }
                }
            }
        }

        Node::Case { expr, blocks } => {
            let case_val = eval_expr(expr, ctx)?;
            // Ruby semantics: each when checks independently. Else blocks render
            // only if no when matched BEFORE the else. Multiple matching whens all render.
            let mut any_when_matched = false;
            for (values_opt, body, body_info) in blocks {
                if ctx.has_interrupt() {
                    break;
                }
                match values_opt {
                    Some(values) => {
                        for val_expr in values {
                            let val = eval_expr(val_expr, ctx)?;
                            if values_equal(&case_val, &val) {
                                any_when_matched = true;
                                render_body_with_blank_opt(body, *body_info, ctx, output)?;
                                break;
                            }
                        }
                    }
                    None => {
                        if !any_when_matched {
                            render_body_with_blank_opt(body, *body_info, ctx, output)?;
                        }
                    }
                }
            }
        }

        Node::For {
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
        } => {
            render_for(
                var,
                loop_name,
                *offset_slot,
                iterable,
                body,
                *usage,
                else_body.as_deref(),
                limit.as_ref(),
                offset.as_ref(),
                *reversed,
                ctx,
                output,
            )?;
        }

        Node::Tablerow {
            var,
            iterable,
            body,
            usage,
            cols,
            limit,
            offset,
        } => {
            render_tablerow(
                var,
                iterable,
                body,
                *usage,
                cols.as_ref(),
                limit.as_ref(),
                offset.as_ref(),
                ctx,
                output,
            )?;
        }

        Node::Cycle {
            name,
            values,
            source_id,
        } => {
            let resolved_values: Vec<Value> = values
                .iter()
                .map(|v| eval_expr(v, ctx))
                .collect::<Result<Vec<_>, _>>()?;

            let key = if let Some(name_expr) = name {
                // Named cycles share counter by name
                let name_val = eval_expr(name_expr, ctx)?;
                name_val.to_output()
            } else {
                // Unnamed cycles: if any value came from a variable expression,
                // use the source_id to get independent counters per tag location.
                // Otherwise, use resolved values as the key.
                let has_variable = values.iter().any(|v| matches!(v, Expr::Variable(_)));
                if has_variable {
                    format!("__cycle_{}", source_id)
                } else {
                    let val_strs: Vec<String> =
                        resolved_values.iter().map(|v| v.to_output()).collect();
                    val_strs.join(",")
                }
            };

            let idx = {
                let index = ctx.registers.cycle_state.entry(key).or_insert(0);
                let idx = *index % resolved_values.len();
                *index = idx + 1;
                idx
            };
            resolved_values[idx].append_to_output(output);
        }

        Node::Increment { name } => {
            let val = ctx.increment(name);
            push_str(output, &val.to_string());
        }

        Node::Decrement { name } => {
            let val = ctx.decrement(name);
            push_str(output, &val.to_string());
        }

        Node::Comment => {}

        Node::IfChanged { body } => {
            let mut temp_output: Vec<u8> = Vec::new();
            render_nodes(body, ctx, &mut temp_output)?;
            let temp_str = String::from_utf8_lossy(&temp_output).into_owned();
            let changed = ctx.last_rendered_ifchanged.as_ref() != Some(&temp_str);
            if changed {
                ctx.last_rendered_ifchanged = Some(temp_str);
                output.extend_from_slice(&temp_output);
            }
        }

        Node::Raw(text) => {
            push_str(output, text);
        }

        Node::Echo { expr } => {
            append_filtered_expr_output(expr, ctx, output)?;
        }

        Node::Liquid { body } => {
            render_nodes(body, ctx, output)?;
        }

        Node::Break => {
            ctx.push_interrupt(Interrupt::Break);
        }

        Node::Continue => {
            ctx.push_interrupt(Interrupt::Continue);
        }

        Node::Render {
            partial,
            with,
            for_,
            as_,
            kwargs,
        } => {
            render_render_tag(
                partial,
                with.as_ref(),
                for_.as_ref(),
                as_.as_deref(),
                kwargs,
                ctx,
                output,
            )?;
        }

        Node::Include {
            partial,
            with,
            for_,
            as_,
            kwargs,
        } => {
            render_include_tag(
                partial,
                with.as_ref(),
                for_.as_ref(),
                as_.as_deref(),
                kwargs,
                ctx,
                output,
            )?;
        }
    }

    Ok(())
}

fn append_filtered_expr_output(
    expr: &FilteredExpr,
    ctx: &mut Context,
    output: &mut Vec<u8>,
) -> Result<(), LiquidError> {
    if expr.filters.is_empty() {
        match &expr.base {
            Expr::Literal(value) => {
                value.append_to_output(output);
                return Ok(());
            }
            Expr::Variable(path) => {
                if let Some(value) = resolve_variable_ref(path, ctx) {
                    value.append_to_output(output);
                    return Ok(());
                }
            }
            _ => {}
        }
    }

    let value = eval_filtered_expr(expr, ctx)?;
    value.append_to_output(output);
    Ok(())
}

fn resolve_variable_ref<'a>(path: &VariablePath, ctx: &'a Context) -> Option<&'a Value> {
    if path.root.is_empty() || path.lookups.is_empty() {
        return None;
    }

    let mut current = ctx.resolve_ref(&path.root)?;
    for lookup in &path.lookups {
        match lookup {
            Lookup::Dot(prop) => {
                current = current.lookup_ref(prop)?;
            }
            Lookup::Index(_) => return None,
        }
    }

    Some(current)
}

#[allow(clippy::too_many_arguments)]
fn render_for(
    var: &str,
    loop_name: &std::sync::Arc<str>,
    offset_slot: u32,
    iterable_expr: &Expr,
    body: &[Node],
    usage: crate::ast::LoopUsage,
    else_body: Option<&[Node]>,
    limit: Option<&Expr>,
    offset: Option<&ForOffset>,
    reversed: bool,
    ctx: &mut Context,
    output: &mut Vec<u8>,
) -> Result<(), LiquidError> {
    let iterable_val = eval_expr(iterable_expr, ctx)?;

    // Strings are treated as single-element collections in for loops
    // (offset/limit are ignored for strings)
    let is_string = matches!(iterable_val, Value::String(_));

    // Ruby Liquid collection_segment logic:
    // from = offset value (can be negative)
    // to = if limit present: limit + from, else: nil
    // Then iterate with index 0..N, collecting items where from <= index and (to.nil? or index < to)

    let from: i64 = if is_string {
        0
    } else {
        match offset {
            Some(ForOffset::Continue) => ctx
                .registers
                .for_offsets
                .get(&offset_slot)
                .copied()
                .unwrap_or(0) as i64,
            Some(ForOffset::Expr(expr)) => {
                let v = eval_expr(expr, ctx)?;
                match v {
                    Value::Int(n) => n,
                    Value::BigInt(ref n) => {
                        use num_traits::ToPrimitive;
                        n.to_i64().unwrap_or(i64::MAX)
                    }
                    Value::String(ref s) => {
                        // Non-numeric string offset: error
                        if s.trim().parse::<i64>().is_err() {
                            return Err(LiquidError::render("invalid integer"));
                        }
                        s.trim().parse::<i64>().unwrap_or(0)
                    }
                    _ => 0,
                }
            }
            None => 0,
        }
    };

    let to: Option<i64> = if is_string {
        None
    } else if let Some(limit_expr) = limit {
        let v = eval_expr(limit_expr, ctx)?;
        match v {
            Value::Int(n) => Some(n + from),
            Value::String(ref s) => {
                // Non-numeric string limit: error
                if s.trim().parse::<i64>().is_err() {
                    return Err(LiquidError::render("invalid integer"));
                }
                let n = s.trim().parse::<i64>().unwrap_or(0);
                Some(n + from)
            }
            _ => {
                // Non-integer limit (bool, nil, etc.): error
                if !matches!(v, Value::Nil) {
                    return Err(LiquidError::render("invalid integer"));
                }
                None
            }
        }
    } else {
        None
    };

    let segment_len = for_segment_len(&iterable_val, from, to, is_string);

    if segment_len == 0 {
        if let Some(else_body) = else_body {
            render_nodes(else_body, ctx, output)?;
        }
        return Ok(());
    }

    let length = segment_len;
    let body_uses_loop_var = usage.uses_loop_var;
    let body_uses_forloop = usage.uses_metadata;
    let parentloop_value = ctx
        .registers
        .forloop_stack
        .last()
        .cloned()
        .unwrap_or(Value::Nil);
    let mut last_forloop_val: Option<Value> = None;
    let loop_var_name = var.to_string();
    // loop_name is already an Arc<str> computed at parse time — just bump the ref count.
    let loop_name_owned: Arc<str> = Arc::clone(loop_name);

    ctx.push_scope();
    let loop_var_slot = if body_uses_loop_var {
        ctx.assign_local_index(loop_var_name.clone(), Value::Nil)
    } else {
        None
    };
    let forloop_slot = if body_uses_forloop {
        ctx.assign_local_index("forloop".to_string(), Value::Nil)
    } else {
        None
    };

    let result = (|| {
        let mut run_iteration = |index: usize| -> Result<SegmentControl, LiquidError> {
            if body_uses_forloop {
                let forloop_val = Value::Forloop(Arc::new(ForloopObject {
                    name: loop_name_owned.clone(),
                    index: (index + 1) as i64,
                    index0: index as i64,
                    rindex: (length - index) as i64,
                    rindex0: (length - index - 1) as i64,
                    first: index == 0,
                    last: index == length - 1,
                    length: length as i64,
                    parentloop: parentloop_value.clone(),
                }));
                last_forloop_val = Some(forloop_val.clone());
                ctx.registers.forloop_stack.push(forloop_val.clone());
                if let Some(slot) = forloop_slot {
                    ctx.set_local_at(slot, forloop_val);
                }
            }

            if ctx.render_errors {
                match render_nodes(body, ctx, output) {
                    Ok(()) => {}
                    Err(LiquidError::Render { message, line }) => {
                        let tmpl = if ctx.template_name.is_empty() {
                            format!(" (line {})", line)
                        } else {
                            format!(" ({} line {})", ctx.template_name, line)
                        };
                        push_str(output, &format!("Liquid error{}: {}", tmpl, message));
                    }
                    Err(LiquidError::FileNotFound { name }) => {
                        let tmpl = if ctx.template_name.is_empty() {
                            format!(" (line {})", ctx.current_line)
                        } else {
                            format!(" ({} line {})", ctx.template_name, ctx.current_line)
                        };
                        push_str(
                            output,
                            &format!("Liquid error{}: Could not find asset {}", tmpl, name),
                        );
                    }
                    Err(e) => {
                        if body_uses_forloop {
                            ctx.registers.forloop_stack.pop();
                        }
                        return Err(e);
                    }
                }
            } else {
                render_nodes(body, ctx, output)?;
            }

            if body_uses_forloop {
                ctx.registers.forloop_stack.pop();
            }

            if let Some(interrupt) = ctx.pop_interrupt() {
                match interrupt {
                    Interrupt::Break => return Ok(SegmentControl::Break),
                    Interrupt::Continue => return Ok(SegmentControl::Continue),
                }
            }
            Ok(SegmentControl::Continue)
        };

        if let Some(slot) = loop_var_slot {
            for_each_for_segment(&iterable_val, from, to, reversed, |index, item| {
                ctx.set_local_at(slot, item);

                if body_uses_forloop {
                    let forloop_val = Value::Forloop(Arc::new(ForloopObject {
                        name: loop_name_owned.clone(),
                        index: (index + 1) as i64,
                        index0: index as i64,
                        rindex: (length - index) as i64,
                        rindex0: (length - index - 1) as i64,
                        first: index == 0,
                        last: index == length - 1,
                        length: length as i64,
                        parentloop: parentloop_value.clone(),
                    }));
                    last_forloop_val = Some(forloop_val.clone());
                    ctx.registers.forloop_stack.push(forloop_val.clone());
                    if let Some(forloop_slot) = forloop_slot {
                        ctx.set_local_at(forloop_slot, forloop_val);
                    }
                }

                if ctx.render_errors {
                    match render_nodes(body, ctx, output) {
                        Ok(()) => {}
                        Err(LiquidError::Render { message, line }) => {
                            let tmpl = if ctx.template_name.is_empty() {
                                format!(" (line {})", line)
                            } else {
                                format!(" ({} line {})", ctx.template_name, line)
                            };
                            push_str(output, &format!("Liquid error{}: {}", tmpl, message));
                        }
                        Err(LiquidError::FileNotFound { name }) => {
                            let tmpl = if ctx.template_name.is_empty() {
                                format!(" (line {})", ctx.current_line)
                            } else {
                                format!(" ({} line {})", ctx.template_name, ctx.current_line)
                            };
                            push_str(
                                output,
                                &format!("Liquid error{}: Could not find asset {}", tmpl, name),
                            );
                        }
                        Err(e) => {
                            if body_uses_forloop {
                                ctx.registers.forloop_stack.pop();
                            }
                            return Err(e);
                        }
                    }
                } else {
                    render_nodes(body, ctx, output)?;
                }

                if body_uses_forloop {
                    ctx.registers.forloop_stack.pop();
                }

                if let Some(interrupt) = ctx.pop_interrupt() {
                    match interrupt {
                        Interrupt::Break => return Ok(SegmentControl::Break),
                        Interrupt::Continue => return Ok(SegmentControl::Continue),
                    }
                }
                Ok(SegmentControl::Continue)
            })?;
        } else {
            for_each_for_segment_index_only(&iterable_val, from, to, reversed, |index| {
                run_iteration(index)
            })?;
        }

        if body_uses_forloop {
            // After the loop ends, any variable that holds the last ForloopObject (e.g.
            // `{% assign outer = forloop %}`) must be updated to the "escaped" form so
            // that post-loop access like `{{ outer.index0 }}` returns the escaped value.
            // We must scan all scopes because the forloop value may have been assigned
            // (copied) into outer scope variables by `{% assign %}` inside the body.
            if let Some(Value::Forloop(last_forloop)) = last_forloop_val {
                let escaped_value = Value::Forloop(Arc::new(last_forloop.escaped()));
                let original_value = Value::Forloop(last_forloop);
                for scope in &mut ctx.scopes {
                    for value in scope.values_mut() {
                        if *value == original_value {
                            *value = escaped_value.clone();
                        }
                    }
                }
            }
        }

        Ok(())
    })();

    ctx.pop_scope();

    result?;

    // Always record this loop's end position so a later `offset:continue` on the same
    // (var, iterable) pair can resume from here.  offset_slot is a u32 hash of the
    // loop identity, computed at parse time — so this is an integer-keyed HashMap insert
    // with no string allocation, vs the old format!("{}-{:?}", ...) on every render.
    {
        let final_offset = (from + segment_len as i64).max(0) as usize;
        ctx.registers.for_offsets.insert(offset_slot, final_offset);
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_tablerow(
    var: &str,
    iterable_expr: &Expr,
    body: &[Node],
    usage: crate::ast::LoopUsage,
    cols: Option<&Expr>,
    limit: Option<&Expr>,
    offset: Option<&Expr>,
    ctx: &mut Context,
    output: &mut Vec<u8>,
) -> Result<(), LiquidError> {
    let iterable_val = eval_expr(iterable_expr, ctx)?;

    // Nil, false, and non-iterable values produce no output at all
    if matches!(iterable_val, Value::Nil | Value::Bool(false)) {
        return Ok(());
    }

    let is_string_collection = matches!(iterable_val, Value::String(_));
    let mut from: i64 = 0;
    let mut to: Option<i64> = None;

    // For string collections: just validate limit/offset types (don't apply them)
    // For non-string collections: validate AND apply limit/offset
    if is_string_collection {
        if let Some(limit_expr) = limit {
            let v = eval_expr(limit_expr, ctx)?;
            if matches!(v, Value::Bool(_) | Value::Float(_)) {
                return Err(LiquidError::render("invalid integer"));
            }
            // For string limits: try to parse; non-parseable → 0 items
            if let Value::String(s) = &v {
                let trimmed = s.trim();
                if !trimmed.is_empty() && trimmed.parse::<i64>().is_err() {
                    to = Some(0); // treat non-numeric string limit as 0
                }
            }
        }
        if let Some(offset_expr) = offset {
            let v = eval_expr(offset_expr, ctx)?;
            if matches!(v, Value::Bool(_) | Value::Float(_)) {
                return Err(LiquidError::render("invalid integer"));
            }
        }
    } else {
        if let Some(offset_expr) = offset {
            let v = eval_expr(offset_expr, ctx)?;
            match v {
                Value::Int(n) => {
                    from = n.max(0);
                }
                Value::Nil => {}
                Value::Bool(_) | Value::Float(_) | Value::String(_) => {
                    return Err(LiquidError::render("invalid integer"));
                }
                _ => {}
            }
        }

        if let Some(limit_expr) = limit {
            let v = eval_expr(limit_expr, ctx)?;
            match v {
                Value::Int(n) if n > 0 => {
                    to = Some(from + n);
                }
                Value::Int(_) => {
                    to = Some(from);
                }
                Value::Nil => {
                    // nil limit in tablerow = 0 items
                    to = Some(from);
                }
                Value::Bool(_) | Value::Float(_) => {
                    return Err(LiquidError::render("invalid integer"));
                }
                Value::String(ref s) => {
                    // Non-numeric string limit → clear items (treat as 0)
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        match trimmed.parse::<i64>() {
                            Ok(n) if n > 0 => {
                                to = Some(from + n);
                            }
                            Ok(_) => to = Some(from),
                            Err(_) => to = Some(from), // non-parseable → 0 items
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // nil_cols: true when cols was explicitly set to nil (disables col_last completely)
    // no cols specified: col_last = last item in row
    let (num_cols, nil_cols) = if let Some(cols_expr) = cols {
        let v = eval_expr(cols_expr, ctx)?;
        match v {
            Value::Int(n) => (Some(n.max(1) as usize), false),
            Value::Nil => (None, true), // cols:nil → col_last always false
            Value::Bool(_) | Value::Float(_) | Value::String(_) => {
                return Err(LiquidError::render("invalid integer"));
            }
            _ => (None, true),
        }
    } else {
        (None, false) // no cols → col_last = last in row (= last overall)
    };

    let length = for_segment_len(&iterable_val, from, to, is_string_collection);
    let body_uses_loop_var = usage.uses_loop_var;
    let body_uses_tablerowloop = usage.uses_metadata;

    if length == 0 {
        push_str(output, "<tr class=\"row1\">\n</tr>\n");
        return Ok(());
    }

    let saved_base_scope_depth = ctx.base_scope_depth;
    ctx.push_scope();
    ctx.base_scope_depth = ctx.scopes.len().saturating_sub(1);
    let row_var_name = var.to_string();
    let row_var_slot = if body_uses_loop_var {
        ctx.assign_local_index(row_var_name.clone(), Value::Nil)
    } else {
        None
    };
    let tablerowloop_slot = if body_uses_tablerowloop {
        ctx.assign_local_index("tablerowloop".to_string(), Value::Nil)
    } else {
        None
    };
    let mut broke = false;
    let mut run_iteration = |index: usize| -> Result<SegmentControl, LiquidError> {
        let col0 = if let Some(nc) = num_cols {
            index % nc
        } else {
            index
        };
        let col = col0 + 1;
        let row = if let Some(nc) = num_cols {
            index / nc + 1
        } else {
            1
        };
        let col_first = col0 == 0;
        let col_last = if let Some(nc) = num_cols {
            col0 == nc - 1
        } else if nil_cols {
            // cols:nil → col_last is always false
            false
        } else {
            // No cols specified: col_last = last item in the (single) row = last item overall
            index == length - 1
        };

        if col_first {
            if index == 0 {
                push_tablerow_open(output, row, true);
            } else {
                push_tablerow_open(output, row, false);
            }
        }

        if body_uses_tablerowloop {
            if let Some(slot) = tablerowloop_slot {
                ctx.set_local_at(
                    slot,
                    Value::Tablerowloop(Arc::new(TablerowloopObject {
                        index: (index + 1) as i64,
                        index0: index as i64,
                        rindex: (length - index) as i64,
                        rindex0: (length - index - 1) as i64,
                        first: index == 0,
                        last: index == length - 1,
                        length: length as i64,
                        col: col as i64,
                        col0: col0 as i64,
                        row: row as i64,
                        col_first,
                        col_last,
                    })),
                );
            }
        }

        push_tablecell_open(output, col);
        render_nodes(body, ctx, output)?;
        push_str(output, "</td>");

        if let Some(interrupt) = ctx.pop_interrupt() {
            match interrupt {
                Interrupt::Break => {
                    push_str(output, "</tr>\n");
                    broke = true;
                    return Ok(SegmentControl::Break);
                }
                Interrupt::Continue => {
                    let is_last = index == length - 1;
                    let is_row_end = col_last || is_last;
                    if is_row_end {
                        push_str(output, "</tr>\n");
                    }
                    return Ok(SegmentControl::Continue);
                }
            }
        }

        let is_last = index == length - 1;
        let is_row_end = col_last || is_last;

        if is_row_end {
            push_str(output, "</tr>\n");
        }
        Ok(SegmentControl::Continue)
    };

    if let Some(slot) = row_var_slot {
        for_each_for_segment(&iterable_val, from, to, false, |index, item| {
            ctx.set_local_at(slot, item);

            let col0 = if let Some(nc) = num_cols {
                index % nc
            } else {
                index
            };
            let col = col0 + 1;
            let row = if let Some(nc) = num_cols {
                index / nc + 1
            } else {
                1
            };
            let col_first = col0 == 0;
            let col_last = if let Some(nc) = num_cols {
                col0 == nc - 1
            } else if nil_cols {
                false
            } else {
                index == length - 1
            };

            if col_first {
                if index == 0 {
                    push_tablerow_open(output, row, true);
                } else {
                    push_tablerow_open(output, row, false);
                }
            }

            if body_uses_tablerowloop {
                if let Some(tablerowloop_slot) = tablerowloop_slot {
                    ctx.set_local_at(
                        tablerowloop_slot,
                        Value::Tablerowloop(Arc::new(TablerowloopObject {
                            index: (index + 1) as i64,
                            index0: index as i64,
                            rindex: (length - index) as i64,
                            rindex0: (length - index - 1) as i64,
                            first: index == 0,
                            last: index == length - 1,
                            length: length as i64,
                            col: col as i64,
                            col0: col0 as i64,
                            row: row as i64,
                            col_first,
                            col_last,
                        })),
                    );
                }
            }

            push_tablecell_open(output, col);
            render_nodes(body, ctx, output)?;
            push_str(output, "</td>");

            if let Some(interrupt) = ctx.pop_interrupt() {
                match interrupt {
                    Interrupt::Break => {
                        push_str(output, "</tr>\n");
                        broke = true;
                        return Ok(SegmentControl::Break);
                    }
                    Interrupt::Continue => {
                        let is_last = index == length - 1;
                        let is_row_end = col_last || is_last;
                        if is_row_end {
                            push_str(output, "</tr>\n");
                        }
                        return Ok(SegmentControl::Continue);
                    }
                }
            }

            let is_last = index == length - 1;
            let is_row_end = col_last || is_last;

            if is_row_end {
                push_str(output, "</tr>\n");
            }
            Ok(SegmentControl::Continue)
        })?;
    } else {
        for_each_for_segment_index_only(&iterable_val, from, to, false, |index| {
            run_iteration(index)
        })?;
    }

    ctx.pop_scope();
    ctx.base_scope_depth = saved_base_scope_depth;

    Ok(())
}

fn for_segment_bounds(length: usize, from: i64, to: Option<i64>) -> Option<(usize, usize)> {
    let length_i64 = length as i64;
    let start = from.max(0).min(length_i64) as usize;
    let end = to.unwrap_or(length_i64).max(0).min(length_i64) as usize;

    if end <= start {
        None
    } else {
        Some((start, end))
    }
}

fn for_segment_len(iterable: &Value, from: i64, to: Option<i64>, is_string: bool) -> usize {
    if is_string {
        return match iterable {
            Value::String(s) if !s.is_empty() => 1,
            _ => 0,
        };
    }

    match iterable {
        Value::Array(items) => for_segment_bounds(items.len(), from, to)
            .map(|(start, end)| end - start)
            .unwrap_or(0),
        Value::Range(start, end) if end >= start => {
            let length = (*end - *start + 1) as usize;
            for_segment_bounds(length, from, to)
                .map(|(seg_start, seg_end)| seg_end - seg_start)
                .unwrap_or(0)
        }
        Value::Object(map) => for_segment_bounds(map.len(), from, to)
            .map(|(start, end)| end - start)
            .unwrap_or(0),
        _ => 0,
    }
}

fn for_each_for_segment<F>(
    iterable: &Value,
    from: i64,
    to: Option<i64>,
    reversed: bool,
    mut callback: F,
) -> Result<(), LiquidError>
where
    F: FnMut(usize, Value) -> Result<SegmentControl, LiquidError>,
{
    match iterable {
        Value::String(s) => {
            if !s.is_empty()
                && matches!(
                    callback(0, Value::String(s.clone()))?,
                    SegmentControl::Break
                )
            {
                return Ok(());
            }
        }
        Value::Array(items) => {
            if let Some((start, end)) = for_segment_bounds(items.len(), from, to) {
                if reversed {
                    for (segment_index, item_index) in (start..end).rev().enumerate() {
                        if matches!(
                            callback(segment_index, items[item_index].clone())?,
                            SegmentControl::Break
                        ) {
                            break;
                        }
                    }
                } else {
                    for (segment_index, item) in items[start..end].iter().enumerate() {
                        if matches!(
                            callback(segment_index, item.clone())?,
                            SegmentControl::Break
                        ) {
                            break;
                        }
                    }
                }
            }
        }
        Value::Range(start, end) if end >= start => {
            let length = (*end - *start + 1) as usize;
            if let Some((segment_start, segment_end)) = for_segment_bounds(length, from, to) {
                if reversed {
                    for (segment_index, item_index) in
                        (segment_start..segment_end).rev().enumerate()
                    {
                        if matches!(
                            callback(segment_index, Value::Int(*start + item_index as i64))?,
                            SegmentControl::Break
                        ) {
                            break;
                        }
                    }
                } else {
                    for (segment_index, item_index) in (segment_start..segment_end).enumerate() {
                        if matches!(
                            callback(segment_index, Value::Int(*start + item_index as i64))?,
                            SegmentControl::Break
                        ) {
                            break;
                        }
                    }
                }
            }
        }
        Value::Object(map) => {
            if let Some((start, end)) = for_segment_bounds(map.len(), from, to) {
                // Build each iteration item as a 2-element Arc<[Value]> directly from a
                // fixed-size array — one Arc allocation instead of Vec + Arc per pair.
                if reversed {
                    let entries: Vec<_> = map.iter().collect();
                    for (segment_index, item_index) in (start..end).rev().enumerate() {
                        let (key, value) = entries[item_index];
                        let pair: Arc<[Value]> = Arc::from([
                            Value::String(key_to_output(key).to_string()),
                            value.clone(),
                        ]);
                        if matches!(
                            callback(segment_index, Value::Array(pair))?,
                            SegmentControl::Break
                        ) {
                            break;
                        }
                    }
                } else {
                    for (segment_index, (key, value)) in
                        map.iter().skip(start).take(end - start).enumerate()
                    {
                        let pair: Arc<[Value]> = Arc::from([
                            Value::String(key_to_output(key).to_string()),
                            value.clone(),
                        ]);
                        if matches!(
                            callback(segment_index, Value::Array(pair))?,
                            SegmentControl::Break
                        ) {
                            break;
                        }
                    }
                }
            }
        }
        _ => {}
    }

    Ok(())
}

fn for_each_for_segment_index_only<F>(
    iterable: &Value,
    from: i64,
    to: Option<i64>,
    reversed: bool,
    mut callback: F,
) -> Result<(), LiquidError>
where
    F: FnMut(usize) -> Result<SegmentControl, LiquidError>,
{
    match iterable {
        Value::String(s) => {
            if !s.is_empty() && matches!(callback(0)?, SegmentControl::Break) {
                return Ok(());
            }
        }
        Value::Array(items) => {
            if let Some((start, end)) = for_segment_bounds(items.len(), from, to) {
                if reversed {
                    for (segment_index, _) in (start..end).rev().enumerate() {
                        if matches!(callback(segment_index)?, SegmentControl::Break) {
                            break;
                        }
                    }
                } else {
                    for (segment_index, _) in (start..end).enumerate() {
                        if matches!(callback(segment_index)?, SegmentControl::Break) {
                            break;
                        }
                    }
                }
            }
        }
        Value::Range(start, end) if end >= start => {
            let length = (*end - *start + 1) as usize;
            if let Some((segment_start, segment_end)) = for_segment_bounds(length, from, to) {
                if reversed {
                    for (segment_index, _) in (segment_start..segment_end).rev().enumerate() {
                        if matches!(callback(segment_index)?, SegmentControl::Break) {
                            break;
                        }
                    }
                } else {
                    for (segment_index, _) in (segment_start..segment_end).enumerate() {
                        if matches!(callback(segment_index)?, SegmentControl::Break) {
                            break;
                        }
                    }
                }
            }
        }
        Value::Object(map) => {
            if let Some((start, end)) = for_segment_bounds(map.len(), from, to) {
                if reversed {
                    for (segment_index, _) in (start..end).rev().enumerate() {
                        if matches!(callback(segment_index)?, SegmentControl::Break) {
                            break;
                        }
                    }
                } else {
                    for (segment_index, _) in (start..end).enumerate() {
                        if matches!(callback(segment_index)?, SegmentControl::Break) {
                            break;
                        }
                    }
                }
            }
        }
        _ => {}
    }

    Ok(())
}

fn parse_cached_partial(
    cache_key: &str,
    template_source: &str,
    ctx: &mut Context,
) -> Result<Arc<[Node]>, LiquidError> {
    if let Some(cached) = ctx.registers.cached_partials.get(cache_key) {
        return Ok(cached.clone());
    }

    let parsed = parser::parse(template_source)?;
    let parsed = Arc::<[Node]>::from(parsed);
    ctx.registers
        .cached_partials
        .insert(cache_key.to_string(), parsed.clone());
    Ok(parsed)
}

fn render_render_tag(
    partial: &str,
    with: Option<&RenderBinding>,
    for_: Option<&Expr>,
    as_: Option<&str>,
    kwargs: &[(String, Expr)],
    ctx: &mut Context,
    output: &mut Vec<u8>,
) -> Result<(), LiquidError> {
    ctx.check_depth()?;

    if ctx.resolve("__raise_internal_errors__").is_truthy() {
        return Err(LiquidError::render_at("internal", 2));
    }

    let template_source = if let Some(fs) = ctx.filesystem {
        fs.read_template(partial)?
    } else if partial.ends_with(".liquid") {
        return Err(LiquidError::render(
            "This liquid context does not allow includes.",
        ));
    } else {
        return Ok(());
    };

    // Set template name before parsing so syntax errors include the partial name
    let saved_tn = ctx.template_name.clone();
    ctx.template_name = partial.to_string();

    let nodes = parse_cached_partial(partial, &template_source, ctx)?;
    let partial_uses_forloop = crate::ast::nodes_reference_variable(&nodes, "forloop");

    ctx.template_name = saved_tn;

    let alias = as_.map(|s| s.to_string()).or_else(|| {
        partial
            .rsplit('/')
            .next()
            .map(|s| s.strip_suffix(".liquid").unwrap_or(s).to_string())
    });

    let partial_name_owned = partial.to_string();

    if let Some(for_expr) = for_ {
        let for_val = eval_expr(for_expr, ctx)?;

        // Evaluate kwargs in outer context
        let mut kwarg_vals: IndexMap<String, Value> = new_index_map();
        for (k, v) in kwargs {
            kwarg_vals.insert(k.clone(), eval_expr(v, ctx)?);
        }

        match &for_val {
            Value::Nil => {
                // nil for-value: render once with just kwargs (no alias)
                let assigns = kwarg_vals;
                let mut sub_ctx = ctx.create_render_context(assigns, ctx.filesystem);
                sub_ctx.template_name = partial_name_owned.clone();
                sub_ctx.disallow_includes = true;
                render_nodes(&nodes, &mut sub_ctx, output)?;
            }
            Value::Array(_) | Value::Range(_, _) | Value::Object(_) => {
                let length = for_segment_len(&for_val, 0, None, false);
                for_each_for_segment(&for_val, 0, None, false, |index, item| {
                    let mut assigns = kwarg_vals.clone();
                    if let Some(ref alias_name) = alias {
                        assigns.insert(alias_name.clone(), item);
                    }
                    if partial_uses_forloop {
                        assigns.insert(
                            "forloop".to_string(),
                            Value::Forloop(Arc::new(ForloopObject {
                                name: Arc::from(""),
                                index: (index + 1) as i64,
                                index0: index as i64,
                                rindex: (length - index) as i64,
                                rindex0: (length - index - 1) as i64,
                                first: index == 0,
                                last: index == length - 1,
                                length: length as i64,
                                parentloop: Value::Nil,
                            })),
                        );
                    }
                    let mut sub_ctx = ctx.create_render_context(assigns, ctx.filesystem);
                    sub_ctx.template_name = partial_name_owned.clone();
                    sub_ctx.disallow_includes = true;
                    render_nodes(&nodes, &mut sub_ctx, output)?;
                    Ok(SegmentControl::Continue)
                })?;
            }
            Value::String(s) if s.is_empty() => {
                // Empty string: render once with just kwargs
                let assigns = kwarg_vals;
                let mut sub_ctx = ctx.create_render_context(assigns, ctx.filesystem);
                sub_ctx.template_name = partial_name_owned.clone();
                sub_ctx.disallow_includes = true;
                render_nodes(&nodes, &mut sub_ctx, output)?;
            }
            _ => {
                // Non-nil scalar (Int, Float, Bool, non-empty String): render once
                // with alias = for_val (alias overrides same-named kwarg)
                let mut assigns = kwarg_vals;
                if let Some(ref alias_name) = alias {
                    assigns.insert(alias_name.clone(), for_val.clone());
                }
                let mut sub_ctx = ctx.create_render_context(assigns, ctx.filesystem);
                sub_ctx.template_name = partial_name_owned.clone();
                sub_ctx.disallow_includes = true;
                render_nodes(&nodes, &mut sub_ctx, output)?;
            }
        }
    } else if let Some(with_binding) = with {
        let with_val = eval_expr(&with_binding.expr, ctx)?;
        let mut assigns = new_index_map();
        let alias_name = with_binding
            .alias
            .as_deref()
            .or(alias.as_deref())
            .unwrap_or(partial);
        for (k, v) in kwargs {
            assigns.insert(k.clone(), eval_expr(v, ctx)?);
        }
        // For render tag: use with_val unless it's nil (nil → use kwarg)
        match &with_val {
            Value::Nil => {
                // with value is nil → kwarg already set, keep it
            }
            _ => {
                // non-nil with value takes priority over kwarg
                assigns.insert(alias_name.to_string(), with_val);
            }
        }

        let mut sub_ctx = ctx.create_render_context(assigns, ctx.filesystem);
        sub_ctx.template_name = partial_name_owned.clone();
        sub_ctx.disallow_includes = true;
        render_nodes(&nodes, &mut sub_ctx, output)?;
    } else {
        let mut assigns = new_index_map();
        for (k, v) in kwargs {
            assigns.insert(k.clone(), eval_expr(v, ctx)?);
        }

        let mut sub_ctx = ctx.create_render_context(assigns, ctx.filesystem);
        sub_ctx.template_name = partial_name_owned;
        sub_ctx.disallow_includes = true;
        render_nodes(&nodes, &mut sub_ctx, output)?;
    }

    Ok(())
}

fn render_include_tag(
    partial_expr: &Expr,
    with: Option<&Expr>,
    for_: Option<&Expr>,
    as_: Option<&str>,
    kwargs: &[(String, Expr)],
    ctx: &mut Context,
    output: &mut Vec<u8>,
) -> Result<(), LiquidError> {
    if ctx.disallow_includes {
        return Err(LiquidError::render(
            "include usage is not allowed in this context",
        ));
    }
    ctx.check_depth()?;

    let partial_val = eval_expr(partial_expr, ctx)?;
    // Check for illegal template name (non-string values are not allowed)
    match &partial_val {
        Value::Nil => return Err(LiquidError::render("Illegal template name")),
        Value::String(_) => {}
        _ => return Err(LiquidError::render("Illegal template name")),
    }
    let partial_name = partial_val.to_output();

    let template_source = if let Some(fs) = ctx.filesystem {
        fs.read_template(&partial_name)?
    } else {
        return Err(LiquidError::FileNotFound { name: partial_name });
    };

    // Set template name before parsing so syntax errors include the partial name
    let saved_template_name_for_parse = ctx.template_name.clone();
    ctx.template_name = partial_name.clone();

    let nodes = parse_cached_partial(&partial_name, &template_source, ctx)?;

    // Restore template name and will be set again later
    ctx.template_name = saved_template_name_for_parse;

    let alias = as_.map(|s| s.to_string()).or_else(|| {
        partial_name
            .rsplit('/')
            .next()
            .map(|s| s.strip_suffix(".liquid").unwrap_or(s).to_string())
    });

    let saved_template_name = ctx.template_name.clone();
    let saved_current_line = ctx.current_line;

    ctx.template_name = partial_name.clone();
    ctx.current_line = 1;

    let saved_base_scope_depth = ctx.base_scope_depth;
    let include_base_scope_depth = if ctx.scopes.len() > ctx.base_scope_depth + 1 {
        ctx.base_scope_depth
    } else {
        ctx.scopes.len().saturating_sub(1)
    };

    ctx.push_scope();
    ctx.base_scope_depth = include_base_scope_depth;

    let result = (|| {
        let mut render_once = |ctx: &mut Context| {
            ctx.depth += 1;
            let result = render_nodes(&nodes, ctx, output);
            ctx.depth -= 1;
            result
        };

        let with_val_opt: Option<Value> = if let Some(with_expr) = with {
            Some(eval_expr(with_expr, ctx)?)
        } else {
            None
        };

        for (k, v) in kwargs {
            let val = eval_expr(v, ctx)?;
            ctx.assign_local(k.clone(), val);
        }

        let with_should_iterate = matches!(&with_val_opt, Some(Value::Array(_)));

        if !with_should_iterate {
            if let Some(ref with_val) = with_val_opt {
                if let Some(ref alias_name) = alias {
                    ctx.assign_local(alias_name.clone(), with_val.clone());
                }
            }
        }

        if let Some(for_expr) = for_ {
            let for_val = eval_expr(for_expr, ctx)?;
            if let Value::Array(_) = &for_val {
                let alias_name = alias.clone().unwrap_or_else(|| partial_name.clone());
                ctx.assign_local(alias_name.clone(), Value::Nil);
                for_each_for_segment(&for_val, 0, None, false, |_, item| {
                    ctx.set_local(&alias_name, item);
                    render_once(ctx)?;
                    if ctx.has_interrupt() {
                        Ok(SegmentControl::Break)
                    } else {
                        Ok(SegmentControl::Continue)
                    }
                })?;
                Ok(())
            } else {
                if let Some(ref alias_name) = alias {
                    ctx.assign_local(alias_name.clone(), for_val);
                }
                render_once(ctx)
            }
        } else if with_should_iterate {
            let with_val = with_val_opt.clone().unwrap();
            let alias_name = alias.clone().unwrap_or_else(|| partial_name.clone());
            ctx.assign_local(alias_name.clone(), Value::Nil);
            for_each_for_segment(&with_val, 0, None, false, |_, item| {
                ctx.set_local(&alias_name, item);
                render_once(ctx)?;
                if ctx.has_interrupt() {
                    Ok(SegmentControl::Break)
                } else {
                    Ok(SegmentControl::Continue)
                }
            })?;
            Ok(())
        } else if with_val_opt.is_none() {
            let auto_bound_val = ctx.resolve(&partial_name);
            if !matches!(auto_bound_val, Value::Nil) {
                let auto_alias = alias.as_deref().unwrap_or(&partial_name).to_string();
                if let Value::Array(_) = &auto_bound_val {
                    ctx.assign_local(auto_alias.clone(), Value::Nil);
                    for_each_for_segment(&auto_bound_val, 0, None, false, |_, item| {
                        ctx.set_local(&auto_alias, item);
                        render_once(ctx)?;
                        if ctx.has_interrupt() {
                            Ok(SegmentControl::Break)
                        } else {
                            Ok(SegmentControl::Continue)
                        }
                    })?;
                    Ok(())
                } else {
                    ctx.assign_local(auto_alias.clone(), auto_bound_val);
                    render_once(ctx)
                }
            } else {
                render_once(ctx)
            }
        } else {
            render_once(ctx)
        }
    })();

    ctx.template_name = saved_template_name;
    ctx.current_line = saved_current_line;
    ctx.base_scope_depth = saved_base_scope_depth;
    ctx.pop_scope();

    result
}

/// Evaluates a filtered expression: resolves the base expression, then applies
/// each chained filter in order, returning the final value.
pub fn eval_filtered_expr(expr: &FilteredExpr, ctx: &mut Context) -> Result<Value, LiquidError> {
    let mut value = eval_expr(&expr.base, ctx)?;
    let empty_kwargs = new_index_map();

    for filter in &expr.filters {
        let extra_arg = usize::from(filter.leading_kwargs && !filter.kwargs.is_empty());
        let mut args = Vec::with_capacity(filter.args.len() + extra_arg);
        for arg in &filter.args {
            args.push(eval_expr(arg, ctx)?);
        }

        let mut kwargs_storage = if filter.kwargs.is_empty() {
            None
        } else {
            let mut kwargs = with_capacity_index_map(filter.kwargs.len());
            for (k, v) in &filter.kwargs {
                kwargs.insert(k.clone(), eval_expr(v, ctx)?);
            }
            Some(kwargs)
        };

        let effective_kwargs = if filter.leading_kwargs {
            if let Some(kwargs) = kwargs_storage.take() {
                args.push(Value::Object(Arc::new(kwargs)));
            }
            &empty_kwargs
        } else if let Some(ref kwargs) = kwargs_storage {
            kwargs
        } else {
            &empty_kwargs
        };

        // Context-aware Shopify filters: resolve context values without going through apply_filter
        value = match filter.name.as_str() {
            "read_current_tags" => {
                // Returns current_tags from context (ignores input, but respects assigned overwrites)
                ctx.resolve("current_tags")
            }
            "read_template" => {
                // Returns template variable from context (ignores input, respects assigned overwrites)
                ctx.resolve("template")
            }
            _ => filters::apply_filter(&filter.name, &value, &args, effective_kwargs).map_err(
                |e| match e {
                    LiquidError::Render { message, .. } => LiquidError::Render {
                        message,
                        line: ctx.current_line,
                    },
                    other => other,
                },
            )?,
        };
    }

    Ok(value)
}

/// Evaluates a single expression (literal, variable lookup, or range) to a Value.
pub fn eval_expr(expr: &Expr, ctx: &mut Context) -> Result<Value, LiquidError> {
    match expr {
        Expr::Literal(val) => Ok(val.clone()),

        Expr::Variable(path) => {
            let mut value = if path.root.is_empty() {
                // Dynamic root lookup: [key] → resolve key, use as variable name
                if let Some(Lookup::Index(idx_expr)) = path.lookups.first() {
                    let key_val = eval_expr(idx_expr, ctx)?;
                    let var_name = key_val.to_output();
                    let resolved = ctx.resolve_ref(&var_name).cloned().unwrap_or(Value::Nil);
                    // Process remaining lookups (skip the first one)
                    let mut v = resolved;
                    for lookup in path.lookups.iter().skip(1) {
                        match lookup {
                            Lookup::Dot(prop) => {
                                v = v.lookup(&Value::String(prop.clone()));
                            }
                            Lookup::Index(idx_expr) => {
                                let idx = eval_expr(idx_expr, ctx)?;
                                v = v.lookup_index(&idx);
                            }
                        }
                    }
                    return Ok(v);
                } else {
                    Value::Nil
                }
            } else {
                if !path.lookups.is_empty()
                    && path
                        .lookups
                        .iter()
                        .all(|lookup| matches!(lookup, Lookup::Dot(_)))
                {
                    enum DotCursor<'a> {
                        Borrowed(&'a Value),
                        Owned(Value),
                    }

                    let mut cursor = ctx
                        .resolve_ref(&path.root)
                        .map(DotCursor::Borrowed)
                        .unwrap_or_else(|| DotCursor::Owned(ctx.resolve(&path.root)));

                    for lookup in &path.lookups {
                        let Lookup::Dot(prop) = lookup else {
                            unreachable!();
                        };

                        cursor = match cursor {
                            DotCursor::Borrowed(current) => {
                                if let Some(next) = current.lookup_ref(prop) {
                                    DotCursor::Borrowed(next)
                                } else {
                                    DotCursor::Owned(current.lookup(&Value::String(prop.clone())))
                                }
                            }
                            DotCursor::Owned(current) => {
                                DotCursor::Owned(current.lookup(&Value::String(prop.clone())))
                            }
                        };
                    }

                    return Ok(match cursor {
                        DotCursor::Borrowed(value) => value.clone(),
                        DotCursor::Owned(value) => value,
                    });
                }

                ctx.resolve(&path.root)
            };
            for lookup in &path.lookups {
                match lookup {
                    Lookup::Dot(prop) => {
                        value = value.lookup(&Value::String(prop.clone()));
                    }
                    Lookup::Index(idx_expr) => {
                        let idx = eval_expr(idx_expr, ctx)?;
                        value = value.lookup_index(&idx);
                    }
                }
            }
            Ok(value)
        }

        Expr::Range(start, end) => {
            let s = eval_expr(start, ctx)?;
            let e = eval_expr(end, ctx)?;
            // Float bounds are not allowed (must be integers or integer-like strings)
            if matches!(s, Value::Float(_)) || matches!(e, Value::Float(_)) {
                return Err(LiquidError::render_at("invalid integer", ctx.current_line));
            }
            let s_int = to_range_bound(&s);
            let e_int = to_range_bound(&e);
            Ok(Value::Range(s_int, e_int))
        }

        Expr::Array(items) => {
            let values: Result<Vec<Value>, _> = items.iter().map(|e| eval_expr(e, ctx)).collect();
            Ok(Value::Array(Arc::from(values?)))
        }

        Expr::Comparison { left, op, right } => {
            let l = eval_expr(left, ctx)?;
            let r = eval_expr(right, ctx)?;
            let result = match op {
                CompOp::Eq => Ok(compare_eq(&l, &r)),
                CompOp::Neq => Ok(!compare_eq(&l, &r)),
                CompOp::Lt | CompOp::LtEq | CompOp::Gt | CompOp::GtEq => match l.partial_cmp(&r) {
                    Some(ord) => {
                        let b = match op {
                            CompOp::Lt => ord == std::cmp::Ordering::Less,
                            CompOp::LtEq => ord != std::cmp::Ordering::Greater,
                            CompOp::Gt => ord == std::cmp::Ordering::Greater,
                            CompOp::GtEq => ord != std::cmp::Ordering::Less,
                            _ => unreachable!(),
                        };
                        Ok(b)
                    }
                    None => {
                        if ctx.render_errors {
                            let l_repr = value_type_repr_left(&l);
                            let r_repr = value_type_repr_right(&r);
                            Err(LiquidError::render_at(
                                format!("comparison of {} with {} failed", l_repr, r_repr),
                                ctx.current_line,
                            ))
                        } else {
                            Ok(false)
                        }
                    }
                },
                CompOp::Contains => Ok(eval_contains(&l, &r)),
            };
            result.map(Value::Bool)
        }

        Expr::And(left, right) => {
            let l = eval_expr(left, ctx)?;
            if !l.is_truthy() {
                Ok(l)
            } else {
                eval_expr(right, ctx)
            }
        }

        Expr::Or(left, right) => {
            let l = eval_expr(left, ctx)?;
            if l.is_truthy() {
                Ok(l)
            } else {
                eval_expr(right, ctx)
            }
        }

        Expr::UnknownOp(op) => {
            if ctx.render_errors {
                Err(LiquidError::render_at(
                    format!("Unknown operator {}", op),
                    ctx.current_line,
                ))
            } else {
                // In non-render_errors mode, unknown operators silently evaluate to true,
                // matching Ruby Liquid lax mode behavior where the condition is treated as truthy.
                Ok(Value::Bool(true))
            }
        }
    }
}

/// Representation for the LEFT side of comparison error: always use type name
fn value_type_repr_left(val: &Value) -> String {
    match val {
        Value::Int(_) | Value::BigInt(_) => "Integer".to_string(),
        Value::Float(_) => "Float".to_string(),
        Value::String(_) | Value::Bytes(_) => "String".to_string(),
        Value::Nil => "NilClass".to_string(),
        Value::Bool(_) => "Boolean".to_string(),
        Value::Array(_) => "Array".to_string(),
        Value::Object(_) | Value::Forloop(_) | Value::Tablerowloop(_) => "Hash".to_string(),
        Value::Range(_, _) => "Range".to_string(),
    }
}

/// Representation for the RIGHT side of comparison error: numeric values shown as-is
fn value_type_repr_right(val: &Value) -> String {
    match val {
        Value::Int(n) => n.to_string(),
        Value::BigInt(n) => n.to_string(),
        Value::Float(f) => crate::value::format_float_pub(*f),
        Value::String(_) | Value::Bytes(_) => "String".to_string(),
        Value::Nil => "NilClass".to_string(),
        Value::Bool(_) => "Boolean".to_string(),
        Value::Array(_) => "Array".to_string(),
        Value::Object(_) | Value::Forloop(_) | Value::Tablerowloop(_) => "Hash".to_string(),
        Value::Range(_, _) => "Range".to_string(),
    }
}

fn to_range_bound(val: &Value) -> i64 {
    match val {
        Value::Int(n) => *n,
        Value::Float(f) => *f as i64,
        Value::String(s) => {
            let s = s.trim();
            let digits: String = s
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            digits.parse::<i64>().unwrap_or(0)
        }
        Value::Bytes(b) => {
            // Ruby's to_i on a byte string: parse leading ASCII digits/sign
            let digits: String = b
                .iter()
                .map(|&byte| byte as char)
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            digits.parse::<i64>().unwrap_or(0)
        }
        _ => 0,
    }
}

fn compare_eq(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (_, Value::String(s)) if s == crate::value::SENTINEL_EMPTY => left.is_empty(),
        (Value::String(s), _) if s == crate::value::SENTINEL_EMPTY => right.is_empty(),
        (_, Value::String(s)) if s == crate::value::SENTINEL_BLANK => left.is_blank(),
        (Value::String(s), _) if s == crate::value::SENTINEL_BLANK => right.is_blank(),
        _ => left == right,
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    // For case/when: normalize sentinels on the LEFT (case subject) to empty string
    // so that `case blank; when ' '` → `"" == " "` → false
    let a_norm = normalize_sentinel(a);
    // Right side (when value) keeps sentinel semantics for `when empty`/`when blank`
    compare_eq(&a_norm, b)
}

fn normalize_sentinel(v: &Value) -> Value {
    if let Value::String(s) = v {
        if s == crate::value::SENTINEL_BLANK || s == crate::value::SENTINEL_EMPTY {
            return Value::String(String::new());
        }
    }
    v.clone()
}

fn eval_contains(haystack: &Value, needle: &Value) -> bool {
    // Falsy values (nil and false) are never found
    if matches!(needle, Value::Nil | Value::Bool(false)) {
        return false;
    }
    match (haystack, needle) {
        (_, Value::Nil) => false,
        (Value::Nil, _) => false,
        (Value::String(h), Value::String(n)) => h.contains(n.as_str()),
        (Value::String(h), _) => h.contains(needle.to_output().as_str()),
        (Value::Array(arr), _) => arr.iter().any(|item| item == needle),
        (Value::Object(map), Value::String(k)) => {
            // For objects: check if string key exists (also check symbol-encoded)
            map.contains_key(k.as_str()) || map.contains_key(format!(":{}", k).as_str())
        }
        (Value::Object(map), Value::Int(n)) => {
            // For integer keys: only match integer-encoded keys ("~N"), not string keys ("N")
            map.contains_key(format!("~{}", n).as_str())
        }
        (Value::Object(map), _) => map.contains_key(needle.to_output().as_str()),
        _ => false,
    }
}
