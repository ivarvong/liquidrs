//! Shopify Liquid template engine — Rustler NIF entry point.
//!
//! This crate implements a Shopify Liquid-compatible template renderer in Rust,
//! exposed to Elixir/Erlang via Rustler NIF functions. It provides compile,
//! render, and compile-and-render entry points that marshal Erlang terms to/from
//! the internal [`Value`] type. All compute-intensive NIF calls spawn dedicated
//! threads with 8MB stacks to prevent BEAM scheduler stack overflow and to
//! isolate Rust panics from the VM (thread `.join()` catches panics).

pub mod ast;
pub mod error;
pub mod fastmap;
pub mod lexer;
pub mod parser;
pub mod runtime;
pub mod value;

use crate::fastmap::{with_capacity_hash_map, with_capacity_index_map, HashMap, IndexMap};
use crate::runtime::context::{Context, MapFileSystem};
use crate::runtime::evaluator;
use crate::value::Value;
use rustler::{Atom, Binary, Encoder, Env, NifResult, OwnedBinary, ResourceArc, Term};
use simdutf8::basic::from_utf8 as simd_from_utf8;
use std::sync::Arc;

/// Stack size for spawned render/parse threads. 8MB is generous enough for
/// deeply nested templates while staying well within typical OS limits.
const THREAD_STACK_SIZE: usize = 8 * 1024 * 1024;

/// Spawns a dedicated thread for rendering to (a) provide a large stack and
/// (b) isolate Rust panics from the BEAM VM via `.join()`.
fn render_in_thread(
    nodes: Arc<[ast::Node]>,
    assigns_map: IndexMap<String, Value>,
    filesystem: Option<MapFileSystem>,
    strict: bool,
    render_errors: bool,
) -> Result<Vec<u8>, error::LiquidError> {
    let result = std::thread::Builder::new()
        .stack_size(THREAD_STACK_SIZE)
        .spawn(move || do_render(assigns_map, filesystem, &nodes, strict, render_errors))
        .map_err(|e| error::LiquidError::render(e.to_string()))?
        .join();
    match result {
        Ok(r) => r,
        Err(_) => Err(error::LiquidError::render("internal panic")),
    }
}

/// Core render entry point: builds a Context from assigns and invokes the evaluator.
fn do_render(
    mut assigns_map: IndexMap<String, Value>,
    filesystem: Option<MapFileSystem>,
    nodes: &[ast::Node],
    strict: bool,
    render_errors: bool,
) -> Result<Vec<u8>, error::LiquidError> {
    let fs_ref = filesystem
        .as_ref()
        .map(|f| f as &dyn crate::runtime::context::FileSystem);
    // swap_remove is O(1) vs shift_remove's O(n) — order of remaining assigns doesn't matter here.
    let template_name =
        if let Some(Value::String(name)) = assigns_map.swap_remove("__template_name__") {
            name
        } else {
            String::new()
        };
    let raise_internal = assigns_map
        .swap_remove("__raise_internal_errors__")
        .is_some();
    let mut ctx = Context::new(assigns_map, fs_ref, strict);
    ctx.render_errors = render_errors;
    ctx.template_name = template_name;
    if raise_internal {
        ctx.render_errors = false;
    }
    evaluator::render(nodes, &mut ctx)
}

/// Computes the maximum nesting depth of an AST, used to decide whether
/// rendering should spawn a dedicated thread to avoid stack overflow.
fn ast_depth(nodes: &[ast::Node]) -> usize {
    fn depth(nodes: &[ast::Node]) -> usize {
        let mut max = 0;
        for node in nodes {
            let d = match node {
                ast::Node::If {
                    branches,
                    else_body,
                } => {
                    let mut m = 0;
                    for (_, body, _) in branches {
                        m = m.max(depth(body));
                    }
                    if let Some((eb, _)) = else_body {
                        m = m.max(depth(eb));
                    }
                    m + 1
                }
                ast::Node::Unless {
                    body,
                    elsif_branches,
                    else_body,
                    ..
                } => {
                    let mut m = depth(body);
                    for (_, b, _) in elsif_branches {
                        m = m.max(depth(b));
                    }
                    if let Some((eb, _)) = else_body {
                        m = m.max(depth(eb));
                    }
                    m + 1
                }
                ast::Node::For {
                    body, else_body, ..
                } => {
                    let m = depth(body);
                    let m2 = else_body.as_ref().map(|b| depth(b)).unwrap_or(0);
                    m.max(m2) + 1
                }
                ast::Node::Case { blocks, .. } => {
                    let mut m = 0;
                    for (_, body, _) in blocks {
                        m = m.max(depth(body));
                    }
                    m + 1
                }
                ast::Node::Capture { body, .. } => depth(body) + 1,
                ast::Node::Liquid { body } => depth(body) + 1,
                ast::Node::Tablerow { body, .. } => depth(body) + 1,
                _ => 0,
            };
            max = max.max(d);
        }
        max
    }
    depth(nodes)
}

mod atoms {
    rustler::atoms! {
        ok,
        error,
        nil,
        null,
        atom_true = "true",
        atom_false = "false",
    }
}

/// A compiled Liquid template wrapped in Arc for cross-process sharing via Rustler ResourceArc.
struct CompiledTemplate {
    nodes: Arc<[ast::Node]>,
    /// Cached AST nesting depth — computed once at compile time, used at every render call
    /// to decide whether to spawn a thread for deep templates. Avoids an O(tree) walk per render.
    #[allow(dead_code)]
    depth: usize,
}

// SAFETY: CompiledTemplate contains only Arc<[Node]> (which is Send+Sync) and a
// usize. It has no interior mutability, raw pointers, or thread-local state.
// The Rustler ResourceArc requires Send+Sync for cross-scheduler sharing.
unsafe impl Send for CompiledTemplate {}
unsafe impl Sync for CompiledTemplate {}

#[rustler::nif]
fn set_frozen_now(timestamp: i64) -> Atom {
    crate::runtime::filters::set_frozen_now(timestamp);
    atoms::ok()
}

// The `rustler::resource!` macro expands to a non-local impl, which triggers a
// Rust lint. This is expected and safe — the macro is provided by Rustler.
#[allow(non_local_definitions)]
fn on_load(env: Env, _info: Term) -> bool {
    let _ = rustler::resource!(CompiledTemplate, env);
    true
}

#[rustler::nif(schedule = "DirtyCpu")]
fn compile<'a>(env: Env<'a>, source: String) -> NifResult<Term<'a>> {
    let result = std::thread::Builder::new()
        .stack_size(THREAD_STACK_SIZE)
        .spawn(move || {
            let nodes = parser::parse(&source)?;
            let depth = ast_depth(&nodes);
            Ok::<_, error::LiquidError>((nodes, depth))
        })
        .map_err(|e| rustler::Error::Term(Box::new(e.to_string())))?
        .join();

    match result {
        Ok(Ok((nodes, depth))) => {
            let template = CompiledTemplate {
                nodes: Arc::from(nodes),
                depth,
            };
            Ok((atoms::ok(), ResourceArc::new(template)).encode(env))
        }
        Ok(Err(e)) => error_tuple(env, &e.to_string()),
        Err(_) => error_tuple(env, "internal error: parse panic"),
    }
}

/// Convert a byte vector into a Binary term for returning from a NIF.
fn bytes_to_binary<'a>(env: Env<'a>, bytes: Vec<u8>) -> NifResult<Binary<'a>> {
    let mut bin = OwnedBinary::new(bytes.len())
        .ok_or_else(|| rustler::Error::Term(Box::new("binary alloc failed".to_string())))?;
    bin.as_mut_slice().copy_from_slice(&bytes);
    Ok(bin.release(env))
}

/// Encode an error string as a Binary term.
fn error_binary<'a>(env: Env<'a>, msg: &str) -> NifResult<Binary<'a>> {
    bytes_to_binary(env, msg.as_bytes().to_vec())
}

/// Return `{:ok, binary}` as an Erlang term.
fn ok_tuple<'a>(env: Env<'a>, output: Vec<u8>) -> NifResult<Term<'a>> {
    let bin = bytes_to_binary(env, output)?;
    Ok((atoms::ok(), bin).encode(env))
}

/// Return `{:error, binary}` as an Erlang term.
fn error_tuple<'a>(env: Env<'a>, msg: &str) -> NifResult<Term<'a>> {
    let bin = error_binary(env, msg)?;
    Ok((atoms::error(), bin).encode(env))
}

#[rustler::nif(schedule = "DirtyCpu")]
fn render<'a>(
    env: Env<'a>,
    template: ResourceArc<CompiledTemplate>,
    assigns: Term<'a>,
) -> NifResult<Term<'a>> {
    let assigns_map = term_to_value_map(env, assigns)?;
    let nodes = Arc::clone(&template.nodes);

    match render_in_thread(nodes, assigns_map, None, false, false) {
        Ok(output) => ok_tuple(env, output),
        Err(e) => error_tuple(env, &e.to_string()),
    }
}

#[rustler::nif(schedule = "DirtyCpu")]
fn compile_and_render<'a>(env: Env<'a>, source: String, assigns: Term<'a>) -> NifResult<Term<'a>> {
    let assigns_map = term_to_value_map(env, assigns)?;

    let result = std::thread::Builder::new()
        .stack_size(THREAD_STACK_SIZE)
        .spawn(move || {
            let nodes = parser::parse(&source)?;
            let nodes = Arc::<[ast::Node]>::from(nodes);
            do_render(assigns_map, None, &nodes, false, false)
        })
        .map_err(|e| rustler::Error::Term(Box::new(e.to_string())))?
        .join();

    match result {
        Ok(Ok(output)) => ok_tuple(env, output),
        Ok(Err(e)) => error_tuple(env, &e.to_string()),
        Err(_) => error_tuple(env, "internal error: render panic"),
    }
}

#[rustler::nif(schedule = "DirtyCpu")]
fn compile_and_render_lax<'a>(
    env: Env<'a>,
    source: String,
    assigns: Term<'a>,
) -> NifResult<Term<'a>> {
    let assigns_map = term_to_value_map(env, assigns)?;

    let result = std::thread::Builder::new()
        .stack_size(THREAD_STACK_SIZE)
        .spawn(move || {
            let nodes = parser::parse(&source)?;
            let nodes = Arc::<[ast::Node]>::from(nodes);
            do_render(assigns_map, None, &nodes, false, true)
        })
        .map_err(|e| rustler::Error::Term(Box::new(e.to_string())))?
        .join();

    match result {
        Ok(Ok(output)) => ok_tuple(env, output),
        Ok(Err(e)) => error_tuple(env, &e.to_string()),
        Err(_) => error_tuple(env, "internal error: render panic"),
    }
}

#[rustler::nif(schedule = "DirtyCpu")]
fn compile_and_render_strict<'a>(
    env: Env<'a>,
    source: String,
    assigns: Term<'a>,
) -> NifResult<Term<'a>> {
    let assigns_map = term_to_value_map(env, assigns)?;

    let result = std::thread::Builder::new()
        .stack_size(THREAD_STACK_SIZE)
        .spawn(move || {
            let nodes = parser::parse_strict(&source)?;
            let nodes = Arc::<[ast::Node]>::from(nodes);
            do_render(assigns_map, None, &nodes, true, false)
        })
        .map_err(|e| rustler::Error::Term(Box::new(e.to_string())))?
        .join();

    match result {
        Ok(Ok(output)) => ok_tuple(env, output),
        Ok(Err(e)) => error_tuple(env, &e.to_string()),
        Err(_) => error_tuple(env, "internal error: render panic"),
    }
}

#[rustler::nif(schedule = "DirtyCpu")]
fn render_with_filesystem<'a>(
    env: Env<'a>,
    template: ResourceArc<CompiledTemplate>,
    assigns: Term<'a>,
    partials: Term<'a>,
) -> NifResult<Term<'a>> {
    let assigns_map = term_to_value_map(env, assigns)?;
    let partials_map = term_to_string_map(env, partials)?;
    let nodes = Arc::clone(&template.nodes);

    match render_in_thread(
        nodes,
        assigns_map,
        Some(MapFileSystem::new(partials_map)),
        false,
        false,
    ) {
        Ok(output) => ok_tuple(env, output),
        Err(e) => error_tuple(env, &e.to_string()),
    }
}

#[rustler::nif(schedule = "DirtyCpu")]
fn render_with_filesystem_lax<'a>(
    env: Env<'a>,
    template: ResourceArc<CompiledTemplate>,
    assigns: Term<'a>,
    partials: Term<'a>,
) -> NifResult<Term<'a>> {
    let assigns_map = term_to_value_map(env, assigns)?;
    let partials_map = term_to_string_map(env, partials)?;
    let nodes = Arc::clone(&template.nodes);

    match render_in_thread(
        nodes,
        assigns_map,
        Some(MapFileSystem::new(partials_map)),
        false,
        true,
    ) {
        Ok(output) => ok_tuple(env, output),
        Err(e) => error_tuple(env, &e.to_string()),
    }
}

/// Converts an Erlang term to a Liquid Value, handling atoms, integers, floats,
/// binaries, lists, and maps.
fn term_to_value(term: Term) -> NifResult<Value> {
    match term.get_type() {
        rustler::dynamic::TermType::Atom => {
            let atom = term.decode::<rustler::types::atom::Atom>()?;
            if atom == atoms::nil() || atom == atoms::null() {
                Ok(Value::Nil)
            } else if atom == atoms::atom_true() {
                Ok(Value::Bool(true))
            } else if atom == atoms::atom_false() {
                Ok(Value::Bool(false))
            } else {
                let atom_str = term
                    .atom_to_string()
                    .map_err(|_| rustler::Error::Term(Box::new("invalid atom".to_string())))?;
                Ok(Value::String(atom_str))
            }
        }
        rustler::dynamic::TermType::Integer => {
            if let Ok(n) = term.decode::<i64>() {
                Ok(Value::Int(n))
            } else if let Ok(n) = term.decode::<u64>() {
                Ok(Value::BigInt(num_bigint::BigInt::from(n)))
            } else if let Ok(n) = term.decode::<num_bigint::BigInt>() {
                Ok(Value::BigInt(n))
            } else {
                Ok(Value::Nil)
            }
        }
        rustler::dynamic::TermType::Float => {
            if let Ok(f) = term.decode::<f64>() {
                Ok(Value::Float(f))
            } else {
                Ok(Value::Nil)
            }
        }
        rustler::dynamic::TermType::Binary => {
            let binary = rustler::types::binary::Binary::from_term(term)?;
            let bytes = binary.as_slice();

            match simd_from_utf8(bytes) {
                Ok(valid_str) => {
                    if bytes.starts_with(b":")
                        && bytes.len() > 1
                        && bytes[1..]
                            .iter()
                            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    {
                        Ok(Value::String(valid_str[1..].to_string()))
                    } else {
                        Ok(Value::String(valid_str.to_string()))
                    }
                }
                Err(_) => Ok(Value::Bytes(bytes.to_vec())),
            }
        }
        rustler::dynamic::TermType::List => {
            let mut values = Vec::new();
            for item in term.decode::<rustler::types::list::ListIterator>()? {
                values.push(term_to_value(item)?);
            }
            Ok(Value::Array(Arc::from(values)))
        }
        rustler::dynamic::TermType::Map => {
            let capacity = term.map_size().unwrap_or(0);
            let mut obj = with_capacity_index_map(capacity);
            let mut key_order: Option<Vec<String>> = None;

            for (k, v) in term.decode::<rustler::types::map::MapIterator>()? {
                let Some(decoded_key) = decode_string_key(k) else {
                    continue;
                };

                match decoded_key {
                    DecodedKey::KeyOrder => {
                        if let Some(keys) = decode_string_list(v) {
                            key_order = Some(keys);
                        }
                    }
                    DecodedKey::String(key) => {
                        let value = term_to_value(v)?;
                        obj.insert(key, value);
                    }
                }
            }

            if let Some(keys) = key_order {
                Ok(Value::Object(Arc::new(reorder_indexmap_with_key_order(
                    obj, keys,
                ))))
            } else {
                Ok(Value::Object(Arc::new(obj)))
            }
        }
        _ => Ok(Value::Nil),
    }
}

enum DecodedKey {
    KeyOrder,
    String(String),
}

fn decode_string_key(term: Term) -> Option<DecodedKey> {
    match term.get_type() {
        rustler::dynamic::TermType::Atom => {
            let atom = term.decode::<rustler::types::atom::Atom>().ok()?;
            if atom == atoms::nil() {
                Some(DecodedKey::String("nil".to_string()))
            } else if atom == atoms::null() {
                Some(DecodedKey::String("null".to_string()))
            } else if atom == atoms::atom_true() {
                Some(DecodedKey::String("true".to_string()))
            } else if atom == atoms::atom_false() {
                Some(DecodedKey::String("false".to_string()))
            } else {
                term.atom_to_string().ok().map(DecodedKey::String)
            }
        }
        rustler::dynamic::TermType::Binary => {
            let binary = rustler::types::binary::Binary::from_term(term).ok()?;
            let bytes = binary.as_slice();
            if bytes == b"__keys__" {
                Some(DecodedKey::KeyOrder)
            } else {
                simd_from_utf8(bytes)
                    .ok()
                    .map(|s| DecodedKey::String(s.to_owned()))
            }
        }
        _ => None,
    }
}

fn reorder_indexmap_with_key_order<T>(
    map: IndexMap<String, T>,
    keys: Vec<String>,
) -> IndexMap<String, T> {
    let mut key_positions = with_capacity_hash_map(keys.len());
    for (index, key) in keys.iter().enumerate() {
        key_positions.entry(key.as_str()).or_insert(index);
    }

    let mut ordered_slots: Vec<Option<(String, T)>> =
        std::iter::repeat_with(|| None).take(keys.len()).collect();
    let mut extras = Vec::new();

    for (key, value) in map {
        if let Some(&index) = key_positions.get(key.as_str()) {
            ordered_slots[index] = Some((key, value));
        } else {
            extras.push((key, value));
        }
    }

    let mut ordered = with_capacity_index_map(ordered_slots.len() + extras.len());
    for entry in ordered_slots.into_iter().flatten() {
        ordered.insert(entry.0, entry.1);
    }
    for (key, value) in extras {
        ordered.insert(key, value);
    }
    ordered
}

/// Converts an Erlang map term to an IndexMap<String, Value> for template assigns.
fn term_to_value_map(_env: Env, term: Term) -> NifResult<IndexMap<String, Value>> {
    let mut map = with_capacity_index_map(term.map_size().unwrap_or(0));
    let mut key_order: Option<Vec<String>> = None;
    if let Ok(iter) = term.decode::<rustler::types::map::MapIterator>() {
        for (k, v) in iter {
            let Some(decoded_key) = decode_string_key(k) else {
                continue;
            };
            match decoded_key {
                DecodedKey::KeyOrder => {
                    if let Some(keys) = decode_string_list(v) {
                        key_order = Some(keys);
                    }
                }
                DecodedKey::String(key) => {
                    let value = term_to_value(v)?;
                    map.insert(key, value);
                }
            }
        }
    }
    if let Some(keys) = key_order {
        Ok(reorder_indexmap_with_key_order(map, keys))
    } else {
        Ok(map)
    }
}

fn decode_string_list(term: Term) -> Option<Vec<String>> {
    let mut values = Vec::new();
    for item in term.decode::<rustler::types::list::ListIterator>().ok()? {
        values.push(item.decode::<String>().ok()?);
    }
    Some(values)
}

/// Converts an Erlang map term to a HashMap<String, String> for filesystem partials.
fn term_to_string_map(_env: Env, term: Term) -> NifResult<HashMap<String, String>> {
    let mut map = with_capacity_hash_map(term.map_size().unwrap_or(0));
    if let Ok(iter) = term.decode::<rustler::types::map::MapIterator>() {
        for (k, v) in iter {
            let Some(decoded_key) = decode_string_key(k) else {
                continue;
            };
            let DecodedKey::String(key) = decoded_key else {
                continue;
            };
            let value = if let Ok(s) = v.decode::<String>() {
                s
            } else {
                continue;
            };
            map.insert(key, value);
        }
    }
    Ok(map)
}

rustler::init!("Elixir.LiquidRs", load = on_load);
