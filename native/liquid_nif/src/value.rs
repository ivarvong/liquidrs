//! The Liquid value system — the core type that flows through the entire engine.
//!
//! Every variable, literal, filter input/output, and environment value is a
//! [`Value`]. This module implements the five core coercion functions that Ruby
//! Liquid depends on: [`Value::to_output`], [`Value::to_s`], [`Value::to_iterable`],
//! [`Value::is_truthy`], and [`Value::is_blank`]. It also provides Ruby-compatible
//! comparison (`PartialEq`, `PartialOrd`), hash/array property access (`lookup_str`,
//! `lookup_index`), and JSON round-tripping.
//!
//! Object keys use a prefix encoding to preserve Ruby type information from the
//! spec converter: `:key` for symbols, `~key` for integer keys, bare `key` for
//! strings. This is transparent to template authors but essential for spec
//! conformance where Ruby's symbol/string/integer key distinction matters.

use crate::fastmap::{new_index_map, IndexMap};
use num_bigint::BigInt as BigIntType;
use num_traits::ToPrimitive;
use std::fmt;
use std::sync::Arc;

/// Maximum number of elements that `to_iterable()` will materialize from a range.
/// Ranges larger than this are truncated to prevent OOM from expressions like
/// `(1..1000000000)`. This limit is generous enough for any legitimate template
/// use case while preventing pathological memory consumption.
pub const MAX_RANGE_EXPANSION: usize = 10_000_000;

/// Sentinel string used to represent the `blank` keyword when it appears as a
/// literal value in expressions (e.g. `{% if x == blank %}`). The `\x01` prefix
/// ensures it can never collide with user-provided strings.
pub const SENTINEL_BLANK: &str = "\x01blank\x01";

/// Sentinel string used to represent the `empty` keyword when it appears as a
/// literal value in expressions (e.g. `{% if x == empty %}`).
pub const SENTINEL_EMPTY: &str = "\x01empty\x01";

/// Sentinel string used to represent a recursive object reference, preventing
/// infinite recursion during hash output rendering.
pub const SENTINEL_RECURSIVE: &str = "__recursive__";

/// Returns true when `key` looks like a decimal integer (optional leading `-`, then all digits).
/// Used to decide whether to attempt the `~<key>` integer-key lookup in object maps.
#[inline]
fn is_int_like_key(key: &str) -> bool {
    let rest = key.strip_prefix('-').unwrap_or(key);
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

/// Stack-allocate a prefixed key string and call `f` with it as a `&str`, avoiding any heap
/// allocation for keys up to 255 bytes long (all realistic Liquid identifiers).
/// Falls back to a heap-allocated `String` only for pathologically long keys.
#[inline]
fn with_prefixed_key<R>(prefix: u8, key: &str, f: impl FnOnce(&str) -> R) -> R {
    let key_bytes = key.as_bytes();
    let total = 1 + key_bytes.len();
    if total <= 256 {
        let mut buf = [0u8; 257];
        buf[0] = prefix;
        buf[1..total].copy_from_slice(key_bytes);
        // SAFETY: buf[0] is a valid ASCII byte (the prefix, e.g. b':' or b'~')
        // and buf[1..total] is copied from key_bytes which is valid UTF-8.
        // The concatenation of a valid ASCII byte and valid UTF-8 is valid UTF-8.
        let s = unsafe { std::str::from_utf8_unchecked(&buf[..total]) };
        f(s)
    } else {
        let mut s = String::with_capacity(total);
        s.push(prefix as char);
        s.push_str(key);
        f(&s)
    }
}

/// Metadata for a `{% for %}` loop iteration, exposed as the `forloop` variable in templates.
/// Contains index counters, boundary flags, total length, and a reference to the parent
/// loop's metadata (for nested loops via `forloop.parentloop`).
#[derive(Clone, Debug)]
pub struct ForloopObject {
    /// Shared across all iterations of the same loop — cheap Arc ref-count bump per iteration
    /// instead of a heap-allocating String::clone.
    pub name: Arc<str>,
    pub index: i64,
    pub index0: i64,
    pub rindex: i64,
    pub rindex0: i64,
    pub first: bool,
    pub last: bool,
    pub length: i64,
    pub parentloop: Value,
}

impl ForloopObject {
    /// Returns a copy with incremented indexes and first/last set to false,
    /// used for the escaped forloop copy in render tag.
    pub fn escaped(&self) -> Self {
        Self {
            name: Arc::clone(&self.name),
            index: self.index + 1,
            index0: self.index0 + 1,
            rindex: (self.rindex - 1).max(0),
            rindex0: (self.rindex0 - 1).max(-1),
            first: false,
            last: false,
            length: self.length,
            parentloop: self.parentloop.clone(),
        }
    }

    fn lookup_str(&self, key: &str) -> Value {
        match key {
            "name" => Value::String(self.name.to_string()),
            "index" => Value::Int(self.index),
            "index0" => Value::Int(self.index0),
            "rindex" => Value::Int(self.rindex),
            "rindex0" => Value::Int(self.rindex0),
            "first" => Value::Bool(self.first),
            "last" => Value::Bool(self.last),
            "length" => Value::Int(self.length),
            "parentloop" => self.parentloop.clone(),
            _ => Value::Nil,
        }
    }
}

/// Metadata for a `{% tablerow %}` loop iteration, exposed as the `tablerowloop` variable.
/// Extends the standard loop properties with column/row tracking for HTML table generation.
#[derive(Clone, Debug)]
pub struct TablerowloopObject {
    pub index: i64,
    pub index0: i64,
    pub rindex: i64,
    pub rindex0: i64,
    pub first: bool,
    pub last: bool,
    pub length: i64,
    pub col: i64,
    pub col0: i64,
    pub row: i64,
    pub col_first: bool,
    pub col_last: bool,
}

impl TablerowloopObject {
    fn lookup_str(&self, key: &str) -> Value {
        match key {
            "index" => Value::Int(self.index),
            "index0" => Value::Int(self.index0),
            "rindex" => Value::Int(self.rindex),
            "rindex0" => Value::Int(self.rindex0),
            "first" => Value::Bool(self.first),
            "last" => Value::Bool(self.last),
            "length" => Value::Int(self.length),
            "col" => Value::Int(self.col),
            "col0" => Value::Int(self.col0),
            "row" => Value::Int(self.row),
            "col_first" => Value::Bool(self.col_first),
            "col_last" => Value::Bool(self.col_last),
            _ => Value::Nil,
        }
    }
}

/// The core value type in the Liquid engine. Every variable, literal, filter
/// result, and environment value is represented as a `Value`.
///
/// Matches Ruby Liquid's type system: nil, boolean, integer (i64 + BigInt),
/// float (f64), string, byte array, array (`Arc<[Value]>` for cheap cloning),
/// ordered map (`Arc<IndexMap>` for insertion-order preservation), ranges,
/// and loop metadata objects.
#[derive(Clone, Debug)]
pub enum Value {
    Nil,
    Bool(bool),
    Int(i64),
    BigInt(BigIntType),
    Float(f64),
    String(String),
    Bytes(Vec<u8>), // Raw bytes (for base64_decode producing non-UTF8)
    Array(Arc<[Value]>),
    Object(Arc<IndexMap<String, Value>>),
    Forloop(Arc<ForloopObject>),
    Tablerowloop(Arc<TablerowloopObject>),
    Range(i64, i64),
}

impl Value {
    /// Converts to the string representation used in template output.
    /// Nil produces "", arrays are concatenated, objects use Ruby hash syntax.
    pub fn to_output(&self) -> String {
        match self {
            Value::Nil => String::new(),
            Value::Bool(true) => "true".to_string(),
            Value::Bool(false) => "false".to_string(),
            Value::Int(n) => n.to_string(),
            Value::BigInt(n) => n.to_string(),
            Value::Float(f) => format_float(*f),
            // blank/empty sentinel values output as empty string
            Value::String(s) if s == SENTINEL_BLANK || s == SENTINEL_EMPTY => String::new(),
            Value::String(s) if s == SENTINEL_RECURSIVE => "{...}".to_string(),
            Value::String(s) => s.clone(),
            Value::Bytes(b) => String::from_utf8_lossy(b).to_string(),
            Value::Range(a, b) => format!("{}..{}", a, b),
            Value::Array(items) => items.iter().map(|v| v.to_output()).collect(),
            Value::Object(map) => {
                let pairs: Vec<String> = map
                    .iter()
                    .map(|(k, v)| format!("{}=>{}", ruby_key_repr(k), ruby_inspect_value(v)))
                    .collect();
                format!("{{{}}}", pairs.join(", "))
            }
            Value::Forloop(meta) => loop_object_to_output(meta),
            Value::Tablerowloop(meta) => tablerowloop_object_to_output(meta),
        }
    }

    /// Append this value's output representation to a byte buffer.
    /// For Bytes values, the raw bytes are appended directly without UTF-8 conversion.
    /// For all other values, the UTF-8 string representation is appended.
    pub fn append_to_output(&self, out: &mut Vec<u8>) {
        match self {
            Value::Nil => {}
            Value::Bool(true) => out.extend_from_slice(b"true"),
            Value::Bool(false) => out.extend_from_slice(b"false"),
            Value::Int(n) => {
                let mut buf = itoa::Buffer::new();
                out.extend_from_slice(buf.format(*n).as_bytes());
            }
            Value::BigInt(n) => {
                out.extend_from_slice(n.to_string().as_bytes());
            }
            Value::Float(f) => out.extend_from_slice(format_float(*f).as_bytes()),
            Value::String(s) if s == SENTINEL_BLANK || s == SENTINEL_EMPTY => {}
            Value::String(s) if s == SENTINEL_RECURSIVE => out.extend_from_slice(b"{...}"),
            Value::String(s) => out.extend_from_slice(s.as_bytes()),
            Value::Bytes(b) => out.extend_from_slice(b),
            Value::Range(a, b) => {
                let mut buf = itoa::Buffer::new();
                out.extend_from_slice(buf.format(*a).as_bytes());
                out.extend_from_slice(b"..");
                let mut buf = itoa::Buffer::new();
                out.extend_from_slice(buf.format(*b).as_bytes());
            }
            Value::Array(items) => {
                for item in items.iter() {
                    item.append_to_output(out);
                }
            }
            Value::Forloop(meta) => out.extend_from_slice(loop_object_to_output(meta).as_bytes()),
            Value::Tablerowloop(meta) => {
                out.extend_from_slice(tablerowloop_object_to_output(meta).as_bytes())
            }
            other => out.extend_from_slice(other.to_output().as_bytes()),
        }
    }

    /// Ruby-style `to_s` for filter input. Arrays use inspect format `["a", "b"]`,
    /// hashes use inspect format `{"k"=>"v"}`, other types use `to_output`.
    pub fn to_s(&self) -> String {
        match self {
            // blank/empty sentinels output as empty string
            Value::String(s) if s == SENTINEL_BLANK || s == SENTINEL_EMPTY => String::new(),
            Value::Bytes(b) => String::from_utf8_lossy(b).to_string(),
            Value::Array(items) => {
                let inner: Vec<String> = items.iter().map(ruby_inspect_value).collect();
                format!("[{}]", inner.join(", "))
            }
            Value::Object(map) => {
                let pairs: Vec<String> = map
                    .iter()
                    .map(|(k, v)| format!("{}=>{}", ruby_key_repr(k), ruby_inspect_value(v)))
                    .collect();
                format!("{{{}}}", pairs.join(", "))
            }
            Value::Forloop(meta) => loop_object_to_output(meta),
            Value::Tablerowloop(meta) => tablerowloop_object_to_output(meta),
            _ => self.to_output(),
        }
    }

    /// Converts to a `Vec<Value>` for iteration. Ranges expand, objects become
    /// `[key, value]` pairs, strings iterate as a single item, scalars yield empty.
    pub fn to_iterable(&self) -> Vec<Value> {
        match self {
            Value::Nil
            | Value::Bool(_)
            | Value::Int(_)
            | Value::BigInt(_)
            | Value::Float(_)
            | Value::Bytes(_) => {
                vec![]
            }
            Value::String(s) if s.is_empty() => vec![],
            Value::String(_) => vec![self.clone()],
            Value::Range(a, b) => {
                if a <= b {
                    let len = (*b as u64).saturating_sub(*a as u64).saturating_add(1) as usize;
                    let capped = len.min(MAX_RANGE_EXPANSION);
                    (*a..(*a + capped as i64)).map(Value::Int).collect()
                } else {
                    vec![]
                }
            }
            Value::Array(v) => v.iter().cloned().collect(),
            Value::Object(m) => m
                .iter()
                .map(|(k, v)| {
                    // Use key_to_output for proper display (strips : from symbol keys, ~ from int keys).
                    // Arc::from([...]) creates a fixed-size slice Arc without an intermediate Vec.
                    let pair: Arc<[Value]> =
                        Arc::from([Value::String(key_to_output(k).to_string()), v.clone()]);
                    Value::Array(pair)
                })
                .collect(),
            Value::Forloop(meta) => loop_object_entries(meta)
                .into_iter()
                .map(|(k, v)| {
                    let pair: Arc<[Value]> = Arc::from([Value::String(k.to_string()), v]);
                    Value::Array(pair)
                })
                .collect(),
            Value::Tablerowloop(meta) => tablerowloop_object_entries(meta)
                .into_iter()
                .map(|(k, v)| {
                    let pair: Arc<[Value]> = Arc::from([Value::String(k.to_string()), v]);
                    Value::Array(pair)
                })
                .collect(),
        }
    }

    /// Returns true unless the value is Nil or Bool(false). Everything else
    /// (including 0, empty string, empty array) is truthy in Liquid.
    pub fn is_truthy(&self) -> bool {
        !matches!(self, Value::Nil | Value::Bool(false))
    }

    /// Returns true for empty strings, empty arrays, and empty objects.
    pub fn is_empty(&self) -> bool {
        match self {
            Value::String(s) => s.is_empty(),
            Value::Array(v) => v.is_empty(),
            Value::Object(m) => m.is_empty(),
            Value::Forloop(_) | Value::Tablerowloop(_) => false,
            _ => false,
        }
    }

    /// Returns true for Nil, false, whitespace-only strings, empty arrays,
    /// and empty objects.
    pub fn is_blank(&self) -> bool {
        match self {
            Value::Nil => true,
            Value::Bool(false) => true,
            Value::String(s) => s.trim().is_empty(),
            Value::Array(v) => v.is_empty(),
            // Shopify Liquid: empty hash is blank
            Value::Object(m) => m.is_empty(),
            Value::Forloop(_) | Value::Tablerowloop(_) => false,
            _ => false,
        }
    }

    /// Coerces to a numeric value. Strings are parsed with leading-prefix
    /// extraction matching Ruby's `to_i`; non-numeric types return `Int(0)`.
    pub fn to_number(&self) -> Value {
        match self {
            Value::Int(_) | Value::BigInt(_) | Value::Float(_) => self.clone(),
            Value::String(s) => {
                let s = s.trim();
                if s.is_empty() {
                    return Value::Int(0);
                }
                // Try to parse the full string first
                if let Ok(i) = s.parse::<i64>() {
                    return Value::Int(i);
                }
                if let Ok(bi) = s.parse::<BigIntType>() {
                    return Value::BigInt(bi);
                }
                if let Ok(f) = s.parse::<f64>() {
                    return Value::Float(f);
                }
                // Ruby: extract leading numeric prefix (like Integer("6-3") = 6 via to_i)
                let (sign, rest) = if let Some(stripped) = s.strip_prefix('-') {
                    (-1i64, stripped)
                } else if let Some(stripped) = s.strip_prefix('+') {
                    (1i64, stripped)
                } else {
                    (1i64, s)
                };
                // Find the longest valid numeric prefix
                let float_prefix: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.')
                    .collect();
                if float_prefix.is_empty() {
                    return Value::Int(0);
                }
                let signed_prefix = if sign < 0 {
                    format!("-{}", float_prefix)
                } else {
                    float_prefix.clone()
                };
                if let Ok(i) = signed_prefix.parse::<i64>() {
                    Value::Int(i)
                } else if let Ok(f) = signed_prefix.parse::<f64>() {
                    Value::Float(f)
                } else {
                    Value::Int(0)
                }
            }
            _ => Value::Int(0),
        }
    }

    /// Returns `Some(&str)` if this is a String, `None` otherwise.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns `Some(i64)` if this is an Int or a BigInt that fits in i64.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            Value::BigInt(n) => n.to_i64(),
            _ => None,
        }
    }

    /// Returns `Some(f64)` if this is a Float, Int, or BigInt convertible to f64.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Float(f) => Some(*f),
            Value::Int(n) => Some(*n as f64),
            Value::BigInt(n) => n.to_f64(),
            _ => None,
        }
    }

    /// Returns `Some(&[Value])` if this is an Array, `None` otherwise.
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(v) => Some(v.as_ref()),
            _ => None,
        }
    }

    /// Returns `Some(&IndexMap)` if this is an Object, `None` otherwise.
    pub fn as_object(&self) -> Option<&IndexMap<String, Value>> {
        match self {
            Value::Object(m) => Some(m.as_ref()),
            _ => None,
        }
    }

    /// Returns the size of this value. Strings return byte length, arrays/objects
    /// return element count, ints return 8 (Ruby quirk), floats/bools return 0.
    pub fn size(&self) -> Value {
        match self {
            Value::String(s) => Value::Int(s.len() as i64),
            Value::Bytes(b) => Value::Int(b.len() as i64),
            Value::Array(v) => Value::Int(v.len() as i64),
            Value::Object(m) => Value::Int(m.len() as i64),
            Value::Forloop(_) => Value::Int(9),
            Value::Tablerowloop(_) => Value::Int(12),
            Value::Int(_) | Value::BigInt(_) => Value::Int(8),
            Value::Float(_) => Value::Int(0),
            Value::Bool(_) => Value::Int(0),
            Value::Nil => Value::Int(0),
            Value::Range(a, b) => {
                if b >= a {
                    Value::Int(b - a + 1)
                } else {
                    Value::Int(0)
                }
            }
        }
    }

    /// Bracket index lookup — only literal keys, no auto-methods.
    /// `hash["size"]` returns the value at key "size", NOT the count.
    pub fn lookup_index_ref(&self, key: &Value) -> Option<&Value> {
        match (self, key) {
            (Value::Object(map), Value::String(k)) => {
                if matches!(k.as_str(), "true" | "false" | "nil" | "null") {
                    return None;
                }
                map.get(k.as_str())
                    .or_else(|| with_prefixed_key(b':', k, |pk| map.get(pk) as Option<&Value>))
            }
            (Value::Object(map), Value::Int(idx)) => {
                let key_str = idx.to_string();
                map.get(&key_str).or_else(|| {
                    with_prefixed_key(b'~', &key_str, |pk| map.get(pk) as Option<&Value>)
                })
            }
            (Value::Object(map), Value::BigInt(n)) => {
                let key_str = n.to_string();
                with_prefixed_key(b'~', &key_str, |pk| map.get(pk) as Option<&Value>)
                    .or_else(|| map.get(key_str.as_str()))
            }
            (Value::Array(arr), Value::Int(idx)) => {
                let index = if *idx < 0 {
                    arr.len() as i64 + *idx
                } else {
                    *idx
                };
                if index >= 0 && (index as usize) < arr.len() {
                    Some(&arr[index as usize])
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Bracket-index lookup using only literal keys (no auto-methods).
    /// `hash["size"]` returns the value at key "size", not the element count.
    pub fn lookup_index(&self, key: &Value) -> Value {
        match (self, key) {
            (Value::Object(map), Value::String(k)) => {
                if matches!(k.as_str(), "true" | "false" | "nil" | "null") {
                    return Value::Nil;
                }
                if let Some(v) = map.get(k.as_str()) {
                    return v.clone();
                }
                with_prefixed_key(b':', k, |pk| map.get(pk).cloned()).unwrap_or(Value::Nil)
            }
            (Value::Object(map), Value::Int(idx)) => {
                let key_str = idx.to_string();
                if let Some(v) = map.get(&key_str) {
                    return v.clone();
                }
                with_prefixed_key(b'~', &key_str, |pk| map.get(pk).cloned()).unwrap_or(Value::Nil)
            }
            (Value::Array(arr), Value::Int(idx)) => {
                let index = if *idx < 0 {
                    arr.len() as i64 + *idx
                } else {
                    *idx
                };
                if index >= 0 && (index as usize) < arr.len() {
                    arr[index as usize].clone()
                } else {
                    Value::Nil
                }
            }
            (Value::Array(_), Value::String(_)) => Value::Nil,
            // Handle all other key types via to_output or to_s
            // Ranges can't be hash keys
            (Value::Object(_), Value::Range(_, _)) => Value::Nil,
            // BigInt keys: try "~N" format
            (Value::Object(map), Value::BigInt(n)) => {
                let int_key = format!("~{}", n);
                if let Some(v) = map.get(&int_key) {
                    return v.clone();
                }
                let key_str = n.to_string();
                map.get(&key_str).cloned().unwrap_or(Value::Nil)
            }
            (Value::Object(map), other_key) => {
                let key_str = other_key.to_output();
                if let Some(v) = map.get(&key_str) {
                    return v.clone();
                }
                // Try with to_s() format (e.g., arrays and hashes use inspect format as key)
                let key_s = other_key.to_s();
                if key_s != key_str {
                    if let Some(v) = map.get(&key_s) {
                        return v.clone();
                    }
                }
                Value::Nil
            }
            _ => Value::Nil,
        }
    }

    /// Dot-property lookup on a value, matching Ruby Liquid semantics.
    ///
    /// Resolution order for objects: explicit key → built-in property (size/first/last).
    /// This ensures forloop.first returns the boolean, not the first hash value.
    pub fn lookup_ref(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(map) => {
                if let Some(val) = map.get(key) {
                    return Some(val);
                }

                // Stack-allocate the ":<key>" symbol form — no heap allocation for keys ≤255 bytes.
                if let Some(val) = with_prefixed_key(b':', key, |k| map.get(k) as Option<&Value>) {
                    return Some(val);
                }

                // Only attempt the "~<key>" integer-key form when the key looks like an integer.
                let is_int_like = is_int_like_key(key);
                if is_int_like {
                    if let Some(val) =
                        with_prefixed_key(b'~', key, |k| map.get(k) as Option<&Value>)
                    {
                        return Some(val);
                    }
                }

                None
            }
            Value::Forloop(_) | Value::Tablerowloop(_) => None,
            _ => None,
        }
    }

    /// Dot-property lookup matching Ruby Liquid semantics. Objects resolve
    /// key -> symbol key -> int key -> built-in property. Arrays/strings
    /// support size/first/last.
    pub fn lookup_str(&self, key: &str) -> Value {
        match self {
            Value::Object(map) => {
                if let Some(val) = map.get(key) {
                    return val.clone();
                }

                let int_like = is_int_like_key(key);

                // Stack-allocate the ":<key>" symbol form — no heap allocation for keys ≤255 bytes.
                if let Some(val) = with_prefixed_key(b':', key, |k| map.get(k).cloned()) {
                    return val;
                }

                if int_like {
                    if let Some(val) = with_prefixed_key(b'~', key, |k| map.get(k).cloned()) {
                        return val;
                    }
                }

                match key {
                    "size" => self.size(),
                    "first" => {
                        if let Some((fk, fv)) = map.iter().next() {
                            Value::String(format!("{}{}", key_to_output(fk), fv.to_output()))
                        } else {
                            Value::Nil
                        }
                    }
                    "last" => Value::Nil,
                    _ => Value::Nil,
                }
            }
            Value::Array(arr) => match key {
                "size" => self.size(),
                "first" => arr.first().cloned().unwrap_or(Value::Nil),
                "last" => arr.last().cloned().unwrap_or(Value::Nil),
                _ => Value::Nil,
            },
            Value::String(s) => match key {
                "size" => self.size(),
                "first" => match s.chars().next() {
                    Some(c) => Value::String(c.to_string()),
                    None => Value::String(String::new()),
                },
                "last" => match s.chars().last() {
                    Some(c) => Value::String(c.to_string()),
                    None => Value::String(String::new()),
                },
                _ => Value::Nil,
            },
            Value::Bytes(b) => match key {
                "size" => self.size(),
                "first" => match b.first() {
                    Some(&byte) if byte.is_ascii() => Value::String((byte as char).to_string()),
                    Some(&byte) => Value::String(String::from_utf8_lossy(&[byte]).to_string()),
                    None => Value::Nil,
                },
                "last" => match b.last() {
                    Some(&byte) if byte.is_ascii() => Value::String((byte as char).to_string()),
                    Some(&byte) => Value::String(String::from_utf8_lossy(&[byte]).to_string()),
                    None => Value::Nil,
                },
                _ => Value::Nil,
            },
            Value::Range(a, b) => match key {
                "size" => self.size(),
                "first" => Value::Int(*a),
                "last" => Value::Int(*b),
                _ => Value::Nil,
            },
            Value::Int(_) | Value::BigInt(_) => match key {
                "size" => self.size(),
                _ => Value::Nil,
            },
            Value::Float(_) => Value::Nil,
            Value::Forloop(meta) => meta.lookup_str(key),
            Value::Tablerowloop(meta) => meta.lookup_str(key),
            _ => Value::Nil,
        }
    }

    /// Generic value-keyed lookup. Dispatches to `lookup_str` for string keys
    /// and performs direct index/key resolution for other value types.
    pub fn lookup(&self, key: &Value) -> Value {
        match (self, key) {
            (_, Value::String(k)) => self.lookup_str(k),
            // --- Object ---
            (Value::Object(map), Value::Int(idx)) => {
                let key_str = idx.to_string();
                if let Some(val) = map.get(&key_str) {
                    return val.clone();
                }
                // Also try integer-encoded key ("~N")
                let int_key = format!("~{}", idx);
                if let Some(val) = map.get(&int_key) {
                    return val.clone();
                }
                Value::Nil
            }
            // Handle all other key types (but NOT Range - ranges can't be hash keys)
            (Value::Object(_), Value::Range(_, _)) => Value::Nil,
            (Value::Object(map), other_key) => {
                let key_str = other_key.to_output();
                if let Some(v) = map.get(&key_str) {
                    return v.clone();
                }
                // Try inspect format (e.g., arrays use "[1, 2]" as key)
                let key_s = other_key.to_s();
                if key_s != key_str {
                    if let Some(v) = map.get(&key_s) {
                        return v.clone();
                    }
                }
                // Try integer-encoded format for BigInt
                if let Value::BigInt(n) = other_key {
                    let int_key = format!("~{}", n);
                    if let Some(v) = map.get(&int_key) {
                        return v.clone();
                    }
                }
                Value::Nil
            }
            // --- Array ---
            (Value::Array(arr), Value::Int(idx)) => {
                let index = if *idx < 0 {
                    arr.len() as i64 + *idx
                } else {
                    *idx
                };
                if index >= 0 && (index as usize) < arr.len() {
                    arr[index as usize].clone()
                } else {
                    Value::Nil
                }
            }
            // --- String ---
            // String[int] → nil (strings are not indexable in Liquid)
            (Value::String(_), Value::Int(_)) => Value::Nil,

            _ => Value::Nil,
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Nil, Value::Nil) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::BigInt(a), Value::BigInt(b)) => a == b,
            (Value::Int(a), Value::BigInt(b)) => BigIntType::from(*a) == *b,
            (Value::BigInt(a), Value::Int(b)) => *a == BigIntType::from(*b),
            (Value::Float(a), Value::Float(b)) => a == b,
            (Value::Int(a), Value::Float(b)) => (*a as f64) == *b,
            (Value::Float(a), Value::Int(b)) => *a == (*b as f64),
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Bytes(a), Value::Bytes(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => a == b,
            (Value::Object(a), Value::Object(b)) => a == b,
            (Value::Forloop(a), Value::Forloop(b)) => {
                a.name == b.name
                    && a.index == b.index
                    && a.index0 == b.index0
                    && a.rindex == b.rindex
                    && a.rindex0 == b.rindex0
                    && a.first == b.first
                    && a.last == b.last
                    && a.length == b.length
                    && a.parentloop == b.parentloop
            }
            (Value::Tablerowloop(a), Value::Tablerowloop(b)) => {
                a.index == b.index
                    && a.index0 == b.index0
                    && a.rindex == b.rindex
                    && a.rindex0 == b.rindex0
                    && a.first == b.first
                    && a.last == b.last
                    && a.length == b.length
                    && a.col == b.col
                    && a.col0 == b.col0
                    && a.row == b.row
                    && a.col_first == b.col_first
                    && a.col_last == b.col_last
            }
            _ => false,
        }
    }
}

impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        match (self, other) {
            (Value::Int(a), Value::Int(b)) => a.partial_cmp(b),
            (Value::BigInt(a), Value::BigInt(b)) => a.partial_cmp(b),
            (Value::Int(a), Value::BigInt(b)) => BigIntType::from(*a).partial_cmp(b),
            (Value::BigInt(a), Value::Int(b)) => a.partial_cmp(&BigIntType::from(*b)),
            (Value::Float(a), Value::Float(b)) => a.partial_cmp(b),
            (Value::Int(a), Value::Float(b)) => (*a as f64).partial_cmp(b),
            (Value::Float(a), Value::Int(b)) => a.partial_cmp(&(*b as f64)),
            (Value::String(a), Value::String(b)) => a.partial_cmp(b),
            _ => None,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_output())
    }
}

fn loop_object_to_output(meta: &ForloopObject) -> String {
    let pairs: Vec<String> = loop_object_entries(meta)
        .into_iter()
        .map(|(k, v)| format!("{}=>{}", ruby_key_repr(k), ruby_inspect_value(&v)))
        .collect();
    format!("{{{}}}", pairs.join(", "))
}

fn tablerowloop_object_to_output(meta: &TablerowloopObject) -> String {
    let pairs: Vec<String> = tablerowloop_object_entries(meta)
        .into_iter()
        .map(|(k, v)| format!("{}=>{}", ruby_key_repr(k), ruby_inspect_value(&v)))
        .collect();
    format!("{{{}}}", pairs.join(", "))
}

fn loop_object_entries(meta: &ForloopObject) -> [(&'static str, Value); 9] {
    [
        ("name", Value::String(meta.name.to_string())),
        ("index", Value::Int(meta.index)),
        ("index0", Value::Int(meta.index0)),
        ("rindex", Value::Int(meta.rindex)),
        ("rindex0", Value::Int(meta.rindex0)),
        ("first", Value::Bool(meta.first)),
        ("last", Value::Bool(meta.last)),
        ("length", Value::Int(meta.length)),
        ("parentloop", meta.parentloop.clone()),
    ]
}

fn tablerowloop_object_entries(meta: &TablerowloopObject) -> [(&'static str, Value); 12] {
    [
        ("index", Value::Int(meta.index)),
        ("index0", Value::Int(meta.index0)),
        ("rindex", Value::Int(meta.rindex)),
        ("rindex0", Value::Int(meta.rindex0)),
        ("first", Value::Bool(meta.first)),
        ("last", Value::Bool(meta.last)),
        ("length", Value::Int(meta.length)),
        ("col", Value::Int(meta.col)),
        ("col0", Value::Int(meta.col0)),
        ("row", Value::Int(meta.row)),
        ("col_first", Value::Bool(meta.col_first)),
        ("col_last", Value::Bool(meta.col_last)),
    ]
}

/// Format a hash key in Ruby style for output (for hash to_s).
/// Uses encoding from convert_specs.rb:
/// - Keys starting with ":" → Ruby symbol notation: :foo
/// - Keys starting with "~" → Ruby integer notation: 1
/// - Keys that look like hash/array/object values → output as-is (unquoted)
/// - All other string keys → quoted: "foo"
fn ruby_key_repr(k: &str) -> String {
    // Symbol keys encoded with ":" prefix by convert_specs.rb
    if let Some(sym) = k.strip_prefix(':') {
        if !sym.is_empty() {
            return format!(":{}", sym);
        }
    }
    // Integer keys encoded with "~" prefix by convert_specs.rb
    if let Some(num) = k.strip_prefix('~') {
        if !num.is_empty() {
            return num.to_string();
        }
    }
    // Keys that look like hash string representations: {"foo"=>"bar"}
    // These are hash objects used as keys - output without extra quotes
    if k.starts_with('{') && k.ends_with('}') {
        return k.to_string();
    }
    // All other keys: quoted string
    format!("\"{}\"", k)
}

/// Get the output string for a hash key (for Hash#first etc.)
/// - Symbol keys ":foo" → "foo" (Ruby Symbol#to_s)
/// - Integer keys "~1" → "1" (Ruby Integer#to_s)
/// - String keys "foo" → "foo" (as-is)
pub fn key_to_output(k: &str) -> &str {
    if let Some(sym) = k.strip_prefix(':') {
        return sym;
    }
    if let Some(num) = k.strip_prefix('~') {
        return num;
    }
    k
}

/// Ruby-style inspect for values inside hash output.
/// Strings get quotes, numbers/bools/nil do not.
fn ruby_inspect_value(v: &Value) -> String {
    match v {
        Value::String(s) if s == SENTINEL_RECURSIVE => "{...}".to_string(),
        Value::String(s) => format!("\"{}\"", s),
        Value::Bytes(b) => format!("{}", String::from_utf8_lossy(b)),
        Value::Int(n) => n.to_string(),
        Value::BigInt(n) => n.to_string(),
        Value::Float(f) => format_float(*f),
        Value::Bool(b) => b.to_string(),
        Value::Nil => "nil".to_string(),
        Value::Array(arr) => {
            let items: Vec<String> = arr.iter().map(ruby_inspect_value).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Object(map) => {
            let pairs: Vec<String> = map
                .iter()
                .map(|(k, val)| format!("{}=>{}", ruby_key_repr(k), ruby_inspect_value(val)))
                .collect();
            format!("{{{}}}", pairs.join(", "))
        }
        Value::Forloop(meta) => loop_object_to_output(meta),
        Value::Tablerowloop(meta) => tablerowloop_object_to_output(meta),
        Value::Range(a, b) => format!("{}..{}", a, b),
    }
}

/// Public wrapper for Ruby-compatible float formatting.
pub fn format_float_pub(f: f64) -> String {
    format_float(f)
}

fn format_float(f: f64) -> String {
    if f.is_infinite() {
        if f.is_sign_positive() {
            "Infinity".to_string()
        } else {
            "-Infinity".to_string()
        }
    } else if f.is_nan() {
        "NaN".to_string()
    } else if f == 0.0 {
        if f.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        }
    } else {
        // Use Rust's shortest-representation float display (Ryu/Grisu algorithm)
        // which matches Ruby's Float#to_s shortest representation.
        // Then apply Ruby-specific formatting rules.
        let abs = f.abs();

        // Ruby uses scientific notation for:
        // - very small numbers (abs < 1e-4)
        // - large numbers where the decimal representation would have no fractional digits
        //   and the value is >= 1e15 (Ruby threshold for switching to scientific)
        if abs != 0.0 && abs < 1e-4 {
            // Use scientific notation (small numbers)
            let s = format!("{:e}", f);
            convert_to_ruby_exp_format(&s)
        } else {
            let s = format!("{}", f);

            if s.contains('e') || s.contains('E') {
                // Rust already chose scientific notation (e.g. for very large values)
                convert_to_ruby_exp_format(&s)
            } else if !s.contains('.') {
                // Integer-looking float (e.g. "3000000000000000")
                // Ruby uses scientific for these when abs >= 1e15
                if abs >= 1e15 {
                    // Large integer-like float: Ruby uses scientific notation
                    let s = format!("{:e}", f);
                    convert_to_ruby_exp_format(&s)
                } else {
                    format!("{}.0", s)
                }
            } else {
                // Has decimal point: use as-is (e.g. "3000000000000000.5")
                s
            }
        }
    }
}

fn convert_to_ruby_exp_format(s: &str) -> String {
    // Convert Rust's "1e15" or "1.5e15" to Ruby's "1.0e+15"
    let lower = s.to_lowercase();
    if let Some(e_pos) = lower.find('e') {
        let mantissa = &s[..e_pos];
        let exp_str = &s[e_pos + 1..];
        let exp: i32 = exp_str.parse().unwrap_or(0);

        let mantissa = if !mantissa.contains('.') {
            format!("{}.0", mantissa)
        } else {
            mantissa.to_string()
        };

        let sign = if exp >= 0 { "+" } else { "-" };
        let abs_exp = exp.unsigned_abs();
        format!("{}e{}{:02}", mantissa, sign, abs_exp)
    } else {
        s.to_string()
    }
}

/// Convert a serde_json Value into a Liquid Value.
pub fn from_json(json: &serde_json::Value) -> Value {
    match json {
        serde_json::Value::Null => Value::Nil,
        serde_json::Value::Bool(b) => Value::Bool(*b),
        serde_json::Value::Number(n) => {
            let s = n.to_string();
            if s.contains('.') || s.contains('e') || s.contains('E') {
                if let Ok(f) = s.parse::<f64>() {
                    Value::Float(f)
                } else {
                    Value::Nil
                }
            } else if let Ok(i) = s.parse::<i64>() {
                Value::Int(i)
            } else if let Ok(bi) = s.parse::<BigIntType>() {
                Value::BigInt(bi)
            } else {
                Value::Nil
            }
        }
        serde_json::Value::String(s) => Value::String(s.clone()),
        serde_json::Value::Array(arr) => {
            Value::Array(Arc::from(arr.iter().map(from_json).collect::<Vec<_>>()))
        }
        serde_json::Value::Object(map) => {
            let mut m = new_index_map();
            for (k, v) in map {
                m.insert(k.clone(), from_json(v));
            }
            Value::Object(Arc::new(m))
        }
    }
}

/// Convert a Liquid Value into a serde_json Value.
pub fn to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Nil => serde_json::Value::Null,
        Value::Bool(b) => serde_json::Value::Bool(*b),
        Value::Int(n) => serde_json::json!(*n),
        Value::BigInt(n) => {
            if let Some(i) = n.to_i64() {
                serde_json::json!(i)
            } else {
                serde_json::Value::String(n.to_string())
            }
        }
        Value::Float(f) => serde_json::json!(*f),
        Value::String(s) => serde_json::Value::String(s.to_string()),
        Value::Bytes(b) => serde_json::Value::String(String::from_utf8_lossy(b).to_string()),
        Value::Array(arr) => serde_json::Value::Array(arr.iter().map(to_json).collect()),
        Value::Object(map) => {
            let m: serde_json::Map<String, serde_json::Value> =
                map.iter().map(|(k, v)| (k.clone(), to_json(v))).collect();
            serde_json::Value::Object(m)
        }
        Value::Forloop(meta) => serde_json::Value::Object(
            loop_object_entries(meta)
                .into_iter()
                .map(|(k, v)| (k.to_string(), to_json(&v)))
                .collect(),
        ),
        Value::Tablerowloop(meta) => serde_json::Value::Object(
            tablerowloop_object_entries(meta)
                .into_iter()
                .map(|(k, v)| (k.to_string(), to_json(&v)))
                .collect(),
        ),
        Value::Range(a, b) => serde_json::Value::String(format!("{}..{}", a, b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn make_object(pairs: Vec<(&str, Value)>) -> Value {
        let mut map = new_index_map();
        for (k, v) in pairs {
            map.insert(k.to_string(), v);
        }
        Value::Object(Arc::new(map))
    }

    fn make_array(items: Vec<Value>) -> Value {
        Value::Array(Arc::from(items))
    }

    #[test]
    fn to_output_nil_is_empty_string() {
        assert_eq!(Value::Nil.to_output(), "");
    }

    #[test]
    fn to_output_bool_true() {
        assert_eq!(Value::Bool(true).to_output(), "true");
    }

    #[test]
    fn to_output_bool_false() {
        assert_eq!(Value::Bool(false).to_output(), "false");
    }

    #[test]
    fn to_output_int() {
        assert_eq!(Value::Int(42).to_output(), "42");
        assert_eq!(Value::Int(-7).to_output(), "-7");
        assert_eq!(Value::Int(0).to_output(), "0");
    }

    #[test]
    fn to_output_float_preserves_decimal() {
        assert_eq!(Value::Float(1.0).to_output(), "1.0");
        assert_eq!(Value::Float(0.0).to_output(), "0.0");
    }

    #[test]
    fn to_output_float_no_trailing_rounding() {
        let val = Value::Float(2.857142857142857);
        let out = val.to_output();
        assert!(out.starts_with("2.857142857142857"), "got: {}", out);
    }

    #[test]
    fn to_output_string_passthrough() {
        assert_eq!(Value::String("hello".to_string()).to_output(), "hello");
    }

    #[test]
    fn to_output_array_concatenation() {
        let arr = make_array(vec![
            Value::String("a".to_string()),
            Value::String("b".to_string()),
            Value::String("c".to_string()),
        ]);
        assert_eq!(arr.to_output(), "abc");
    }

    #[test]
    fn to_output_object_ruby_hash_format() {
        let obj = make_object(vec![("name", Value::String("Joe".to_string()))]);
        assert_eq!(obj.to_output(), "{\"name\"=>\"Joe\"}");
    }

    #[test]
    fn to_output_range() {
        assert_eq!(Value::Range(1, 10).to_output(), "1..10");
    }

    #[test]
    fn to_output_sentinel_blank_is_empty() {
        assert_eq!(Value::String(SENTINEL_BLANK.to_string()).to_output(), "");
    }

    #[test]
    fn to_output_sentinel_empty_is_empty() {
        assert_eq!(Value::String(SENTINEL_EMPTY.to_string()).to_output(), "");
    }

    #[test]
    fn to_s_array_inspect_format() {
        let arr = make_array(vec![Value::String("a".to_string()), Value::Int(1)]);
        assert_eq!(arr.to_s(), "[\"a\", 1]");
    }

    #[test]
    fn to_s_object_inspect_format() {
        let obj = make_object(vec![("x", Value::Int(10))]);
        assert_eq!(obj.to_s(), "{\"x\"=>10}");
    }

    #[test]
    fn to_s_nested_array() {
        let inner = make_array(vec![Value::Int(1), Value::Int(2)]);
        let outer = make_array(vec![inner, Value::String("z".to_string())]);
        assert_eq!(outer.to_s(), "[[1, 2], \"z\"]");
    }

    #[test]
    fn is_truthy_nil_is_false() {
        assert!(!Value::Nil.is_truthy());
    }

    #[test]
    fn is_truthy_false_is_false() {
        assert!(!Value::Bool(false).is_truthy());
    }

    #[test]
    fn is_truthy_zero_is_true() {
        assert!(Value::Int(0).is_truthy());
    }

    #[test]
    fn is_truthy_empty_string_is_true() {
        assert!(Value::String(String::new()).is_truthy());
    }

    #[test]
    fn is_truthy_empty_array_is_true() {
        assert!(make_array(vec![]).is_truthy());
    }

    #[test]
    fn is_truthy_true_is_true() {
        assert!(Value::Bool(true).is_truthy());
    }

    #[test]
    fn is_blank_nil() {
        assert!(Value::Nil.is_blank());
    }

    #[test]
    fn is_blank_false() {
        assert!(Value::Bool(false).is_blank());
    }

    #[test]
    fn is_blank_empty_string() {
        assert!(Value::String(String::new()).is_blank());
    }

    #[test]
    fn is_blank_whitespace_only_string() {
        assert!(Value::String("   \t\n".to_string()).is_blank());
    }

    #[test]
    fn is_blank_empty_array() {
        assert!(make_array(vec![]).is_blank());
    }

    #[test]
    fn is_blank_empty_object() {
        assert!(make_object(vec![]).is_blank());
    }

    #[test]
    fn is_blank_nonempty_string_is_not_blank() {
        assert!(!Value::String("x".to_string()).is_blank());
    }

    #[test]
    fn is_blank_zero_is_not_blank() {
        assert!(!Value::Int(0).is_blank());
    }

    #[test]
    fn is_blank_true_is_not_blank() {
        assert!(!Value::Bool(true).is_blank());
    }

    #[test]
    fn is_empty_empty_string() {
        assert!(Value::String(String::new()).is_empty());
    }

    #[test]
    fn is_empty_empty_array() {
        assert!(make_array(vec![]).is_empty());
    }

    #[test]
    fn is_empty_empty_object() {
        assert!(make_object(vec![]).is_empty());
    }

    #[test]
    fn is_empty_nil_is_not_empty() {
        assert!(!Value::Nil.is_empty());
    }

    #[test]
    fn is_empty_nonempty_string() {
        assert!(!Value::String("x".to_string()).is_empty());
    }

    #[test]
    fn to_number_integer_string() {
        assert_eq!(Value::String("42".to_string()).to_number(), Value::Int(42));
    }

    #[test]
    fn to_number_float_string() {
        assert_eq!(
            Value::String("3.15".to_string()).to_number(),
            Value::Float(3.15)
        );
    }

    #[test]
    fn to_number_non_numeric_string() {
        assert_eq!(Value::String("abc".to_string()).to_number(), Value::Int(0));
    }

    #[test]
    fn to_number_leading_numeric_prefix() {
        assert_eq!(Value::String("6-3".to_string()).to_number(), Value::Int(6));
    }

    #[test]
    fn to_number_bool_returns_zero() {
        assert_eq!(Value::Bool(true).to_number(), Value::Int(0));
        assert_eq!(Value::Bool(false).to_number(), Value::Int(0));
    }

    #[test]
    fn to_number_nil_returns_zero() {
        assert_eq!(Value::Nil.to_number(), Value::Int(0));
    }

    #[test]
    fn to_number_int_passthrough() {
        assert_eq!(Value::Int(99).to_number(), Value::Int(99));
    }

    #[test]
    fn to_number_float_passthrough() {
        assert_eq!(Value::Float(1.5).to_number(), Value::Float(1.5));
    }

    #[test]
    fn to_number_negative_string() {
        assert_eq!(
            Value::String("-10".to_string()).to_number(),
            Value::Int(-10)
        );
    }

    #[test]
    fn to_number_whitespace_trimmed() {
        assert_eq!(
            Value::String("  5  ".to_string()).to_number(),
            Value::Int(5)
        );
    }

    #[test]
    fn format_float_one_point_zero() {
        assert_eq!(format_float(1.0), "1.0");
    }

    #[test]
    fn format_float_negative_zero() {
        assert_eq!(format_float(-0.0), "-0.0");
    }

    #[test]
    fn format_float_infinity() {
        assert_eq!(format_float(f64::INFINITY), "Infinity");
        assert_eq!(format_float(f64::NEG_INFINITY), "-Infinity");
    }

    #[test]
    fn format_float_nan() {
        assert_eq!(format_float(f64::NAN), "NaN");
    }

    #[test]
    fn lookup_str_on_object_finds_key() {
        let obj = make_object(vec![("color", Value::String("red".to_string()))]);
        assert_eq!(obj.lookup_str("color"), Value::String("red".to_string()));
    }

    #[test]
    fn lookup_str_on_object_size_fallback() {
        let obj = make_object(vec![("a", Value::Int(1)), ("b", Value::Int(2))]);
        assert_eq!(obj.lookup_str("size"), Value::Int(2));
    }

    #[test]
    fn lookup_str_on_object_size_key_takes_priority() {
        let obj = make_object(vec![("size", Value::Int(999))]);
        assert_eq!(obj.lookup_str("size"), Value::Int(999));
    }

    #[test]
    fn lookup_str_on_array_size() {
        let arr = make_array(vec![Value::Int(1), Value::Int(2), Value::Int(3)]);
        assert_eq!(arr.lookup_str("size"), Value::Int(3));
    }

    #[test]
    fn lookup_str_on_array_first_and_last() {
        let arr = make_array(vec![Value::Int(10), Value::Int(20), Value::Int(30)]);
        assert_eq!(arr.lookup_str("first"), Value::Int(10));
        assert_eq!(arr.lookup_str("last"), Value::Int(30));
    }

    #[test]
    fn lookup_index_on_array_positive() {
        let arr = make_array(vec![Value::Int(10), Value::Int(20), Value::Int(30)]);
        assert_eq!(arr.lookup_index(&Value::Int(0)), Value::Int(10));
        assert_eq!(arr.lookup_index(&Value::Int(2)), Value::Int(30));
    }

    #[test]
    fn lookup_index_on_array_negative() {
        let arr = make_array(vec![Value::Int(10), Value::Int(20), Value::Int(30)]);
        assert_eq!(arr.lookup_index(&Value::Int(-1)), Value::Int(30));
        assert_eq!(arr.lookup_index(&Value::Int(-3)), Value::Int(10));
    }

    #[test]
    fn lookup_index_on_array_out_of_bounds() {
        let arr = make_array(vec![Value::Int(10)]);
        assert_eq!(arr.lookup_index(&Value::Int(5)), Value::Nil);
        assert_eq!(arr.lookup_index(&Value::Int(-5)), Value::Nil);
    }

    #[test]
    fn lookup_index_on_object_string_key() {
        let obj = make_object(vec![("x", Value::Int(42))]);
        assert_eq!(
            obj.lookup_index(&Value::String("x".to_string())),
            Value::Int(42)
        );
    }

    #[test]
    fn size_int_returns_8() {
        assert_eq!(Value::Int(42).size(), Value::Int(8));
    }

    #[test]
    fn size_nil_returns_0() {
        assert_eq!(Value::Nil.size(), Value::Int(0));
    }

    #[test]
    fn size_string_returns_byte_length() {
        assert_eq!(Value::String("hello".to_string()).size(), Value::Int(5));
    }

    #[test]
    fn size_range() {
        assert_eq!(Value::Range(1, 5).size(), Value::Int(5));
        assert_eq!(Value::Range(5, 1).size(), Value::Int(0));
    }

    #[test]
    fn symbol_key_lookup() {
        let mut map = new_index_map();
        map.insert(":color".to_string(), Value::String("blue".to_string()));
        let obj = Value::Object(Arc::new(map));
        assert_eq!(obj.lookup_str("color"), Value::String("blue".to_string()));
    }

    #[test]
    fn integer_key_lookup() {
        let mut map = new_index_map();
        map.insert("~1".to_string(), Value::String("one".to_string()));
        let obj = Value::Object(Arc::new(map));
        assert_eq!(obj.lookup_str("1"), Value::String("one".to_string()));
    }

    #[test]
    fn partial_eq_cross_type_int_float() {
        assert_eq!(Value::Int(5), Value::Float(5.0));
        assert_ne!(Value::Int(5), Value::Float(5.1));
    }

    #[test]
    fn partial_eq_nil() {
        assert_eq!(Value::Nil, Value::Nil);
        assert_ne!(Value::Nil, Value::Int(0));
        assert_ne!(Value::Nil, Value::Bool(false));
    }

    #[test]
    fn partial_ord_strings() {
        assert!(Value::String("b".to_string()) > Value::String("a".to_string()));
    }

    #[test]
    fn to_iterable_range() {
        let items = Value::Range(1, 3).to_iterable();
        assert_eq!(items, vec![Value::Int(1), Value::Int(2), Value::Int(3)]);
    }

    #[test]
    fn to_iterable_reverse_range_is_empty() {
        let items = Value::Range(5, 2).to_iterable();
        assert!(items.is_empty());
    }

    #[test]
    fn to_iterable_empty_string_is_empty() {
        let items = Value::String(String::new()).to_iterable();
        assert!(items.is_empty());
    }

    #[test]
    fn to_iterable_nil_is_empty() {
        assert!(Value::Nil.to_iterable().is_empty());
    }

    #[test]
    fn key_to_output_strips_prefixes() {
        assert_eq!(key_to_output(":foo"), "foo");
        assert_eq!(key_to_output("~42"), "42");
        assert_eq!(key_to_output("plain"), "plain");
    }

    #[test]
    fn object_first_returns_key_value_concat() {
        let obj = make_object(vec![("a", Value::Int(1))]);
        assert_eq!(obj.lookup_str("first"), Value::String("a1".to_string()));
    }

    #[test]
    fn object_last_returns_nil() {
        let obj = make_object(vec![("a", Value::Int(1))]);
        assert_eq!(obj.lookup_str("last"), Value::Nil);
    }

    #[test]
    fn from_json_roundtrip() {
        let json: serde_json::Value = serde_json::json!({
            "name": "test",
            "count": 42,
            "active": true,
            "tags": ["a", "b"],
            "meta": null
        });
        let val = from_json(&json);
        let back = to_json(&val);
        assert_eq!(json, back);
    }
}
