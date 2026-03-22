//! Implements all 50+ Liquid filters: string manipulation, math operations,
//! array transformations, date formatting, and miscellaneous utilities.
//! Filters are dispatched by name via a match statement in `apply_filter`.
//! Each filter receives the input value, positional arguments, and keyword
//! arguments from the parsed filter expression. All implementations match
//! Ruby Liquid behavior exactly, including edge cases documented in
//! liquid-spec/docs/implementers/ruby-quirks.md. A frozen-time mechanism
//! (via a static atomic timestamp) supports deterministic date filter testing.

use crate::fastmap::IndexMap;
use base64::Engine;
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use hmac::{Hmac, Mac};
use regex::Regex;
use rust_decimal::prelude::*;
use rust_decimal::Decimal;
use ryu;
use sha2::Sha256;
use std::str::FromStr;
use std::sync::{Arc, LazyLock};

use crate::error::LiquidError;
use crate::value::Value;

use std::sync::atomic::{AtomicI64, Ordering as AtomicOrdering};

static FROZEN_NOW: AtomicI64 = AtomicI64::new(0);

/// Sets a frozen timestamp for deterministic date filter output in tests (0 to unfreeze).
pub fn set_frozen_now(ts: i64) {
    FROZEN_NOW.store(ts, AtomicOrdering::Relaxed);
}

fn frozen_now() -> Option<DateTime<Utc>> {
    let ts = FROZEN_NOW.load(AtomicOrdering::Relaxed);
    if ts != 0 {
        Utc.timestamp_opt(ts, 0).single()
    } else {
        None
    }
}

/// Main filter dispatch: matches the filter name and delegates to the corresponding implementation.
pub fn apply_filter(
    name: &str,
    input: &Value,
    args: &[Value],
    kwargs: &IndexMap<String, Value>,
) -> Result<Value, LiquidError> {
    match name {
        "append" => filter_append(input, args),
        "prepend" => filter_prepend(input, args),
        "remove" => filter_remove(input, args),
        "remove_first" => filter_remove_first(input, args),
        "remove_last" => filter_remove_last(input, args),
        "replace" => filter_replace(input, args),
        "replace_first" => filter_replace_first(input, args),
        "replace_last" => filter_replace_last(input, args),
        "upcase" => Ok(Value::String(input.to_s().to_uppercase())),
        "downcase" => Ok(Value::String(input.to_s().to_lowercase())),
        "capitalize" => filter_capitalize(input),
        "strip" => Ok(Value::String(input.to_s().trim().to_string())),
        "lstrip" => Ok(Value::String(input.to_s().trim_start().to_string())),
        "rstrip" => Ok(Value::String(input.to_s().trim_end().to_string())),
        "strip_newlines" => Ok(Value::String(input.to_s().replace(['\n', '\r'], ""))),
        "newline_to_br" => {
            // Ruby Liquid: \r\n → <br />\n, standalone \n → <br />\n, standalone \r → <br />\r
            // Must handle \r\n as a unit first, then standalone newlines
            let s = input.to_s();
            let mut result = String::with_capacity(s.len() + 10);
            let bytes = s.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    result.push_str("<br />\n");
                    i += 2;
                } else if bytes[i] == b'\n' {
                    result.push_str("<br />\n");
                    i += 1;
                } else if bytes[i] == b'\r' {
                    result.push_str("<br />\r");
                    i += 1;
                } else {
                    result.push(bytes[i] as char);
                    i += 1;
                }
            }
            Ok(Value::String(result))
        }
        "split" => filter_split(input, args),
        "slice" => filter_slice(input, args),
        "truncate" => filter_truncate(input, args),
        "truncatewords" => filter_truncatewords(input, args),
        "escape" | "h" => filter_escape(input),
        "escape_once" => filter_escape_once(input),
        "strip_html" => filter_strip_html(input),
        "url_encode" => filter_url_encode(input),
        "url_decode" => filter_url_decode(input),
        "base64_encode" => filter_base64_encode(input),
        "base64_decode" => filter_base64_decode(input),
        "base64_url_safe_encode" => filter_base64_url_safe_encode(input),
        "base64_url_safe_decode" => filter_base64_url_safe_decode(input),
        "plus" => filter_math_op(input, args, MathOp::Plus),
        "minus" => filter_math_op(input, args, MathOp::Minus),
        "times" => filter_math_op(input, args, MathOp::Times),
        "divided_by" => filter_math_op(input, args, MathOp::DividedBy),
        "modulo" => filter_math_op(input, args, MathOp::Modulo),
        "abs" => filter_abs(input),
        "ceil" => filter_ceil(input),
        "floor" => filter_floor(input),
        "round" => filter_round(input, args),
        "at_least" => filter_at_least(input, args),
        "at_most" => filter_at_most(input, args),
        "join" => filter_join(input, args),
        "first" => filter_first(input),
        "last" => filter_last(input),
        "reverse" => filter_reverse(input),
        "sort" => filter_sort(input, args),
        "sort_natural" => filter_sort_natural(input, args),
        "uniq" => filter_uniq(input, args),
        "compact" => filter_compact(input, args),
        "concat" => filter_concat(input, args),
        "map" => filter_map(input, args),
        "where" => filter_where(input, args),
        "reject" => filter_reject(input, args),
        "flatten" => filter_flatten(input),
        "find" => filter_find(input, args),
        "find_index" => filter_find_index(input, args),
        "has" => filter_has(input, args),
        "sum" => filter_sum(input, args),
        "size" => Ok(input.size()),
        "default" => filter_default(input, args, kwargs),
        "date" => filter_date(input, args),
        "json" => filter_json(input),
        "asset_url" => filter_asset_url(input, args),
        "stylesheet_tag" => filter_stylesheet_tag(input, args),
        "script_tag" => filter_script_tag(input, args),
        "t" => filter_translate(input, args, kwargs),
        "fakey" => filter_fakey(input),
        "raisy" => Err(LiquidError::render("internal")),
        "modify_case" => filter_modify_case(input, args, kwargs),
        "args_to_s" => filter_args_to_s(input, args),
        "hmac_sha256" => filter_hmac_sha256(input, args),
        _ => Ok(input.clone()),
    }
}

fn filter_asset_url(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    if !args.is_empty() {
        return Err(LiquidError::render(
            "wrong number of arguments (given 2, expected 1)",
        ));
    }

    let name = input.to_output();
    Ok(Value::String(format!(
        "//cdn.shopify.shopify-uh49.marcandre-cournoyer.eu.spin.dev/s/files/1/0000/0001/t/1/assets/{}",
        name
    )))
}

fn filter_stylesheet_tag(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let media = args
        .first()
        .map(|v| v.to_output())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_string());
    Ok(Value::String(format!(
        "<link href=\"{}\" rel=\"stylesheet\" type=\"text/css\" media=\"{}\" />",
        input.to_output(),
        media
    )))
}

fn filter_script_tag(input: &Value, _args: &[Value]) -> Result<Value, LiquidError> {
    Ok(Value::String(format!(
        "<script src=\"{}\" type=\"text/javascript\"></script>",
        input.to_output()
    )))
}

fn filter_translate(
    input: &Value,
    _args: &[Value],
    kwargs: &IndexMap<String, Value>,
) -> Result<Value, LiquidError> {
    let key = input.to_output();
    let translated = match key.as_str() {
        "sections.header.announcement" => "Announcement".to_string(),
        "sections.header.menu" => "Menu".to_string(),
        "customer.account_fallback" => "Account".to_string(),
        "customer.log_in" => "Log in".to_string(),
        "general.social.links.twitter" => "Twitter".to_string(),
        "general.social.links.facebook" => "Facebook".to_string(),
        "general.social.links.pinterest" => "Pinterest".to_string(),
        "general.social.links.instagram" => "Instagram".to_string(),
        "general.social.links.tumblr" => "Tumblr".to_string(),
        "general.social.links.snapchat" => "Snapchat".to_string(),
        "general.social.links.youtube" => "YouTube".to_string(),
        "general.social.links.vimeo" => "Vimeo".to_string(),
        "general.social.links.tiktok" => "TikTok".to_string(),
        "general.social.links.linkedin" => "LinkedIn".to_string(),
        "general.social.links.whatsapp" => "WhatsApp".to_string(),
        "general.social.links.reddit" => "Reddit".to_string(),
        "general.search.search" => "Search".to_string(),
        "general.slider.previous_slide" => "Previous slide".to_string(),
        "general.slider.next_slide" => "Next slide".to_string(),
        "general.slider.of" => "of".to_string(),
        "accessibility.skip_to_product_info" => "Skip to product information".to_string(),
        "products.product.media.gallery_viewer" => "Product media gallery".to_string(),
        "products.product.xr_button" => "View in your space".to_string(),
        "products.product.xr_button_label" => {
            "View in your space, loads item in augmented reality window".to_string()
        }
        _ => {
            if let Some(index) = kwargs.get("index") {
                let suffix = index.to_output();
                if key == "products.product.media.load_image" {
                    format!("Load image {} in gallery view", suffix)
                } else if key == "products.product.media.load_model" {
                    format!("Load model {} in gallery view", suffix)
                } else if key == "products.product.media.load_video" {
                    format!("Load video {} in gallery view", suffix)
                } else {
                    format!("translated-{}-", key)
                }
            } else {
                format!("translated-{}-", key)
            }
        }
    };

    Ok(Value::String(translated))
}

fn filter_fakey(input: &Value) -> Result<Value, LiquidError> {
    Ok(Value::String(format!("{} (fake)", input.to_output())))
}

fn filter_modify_case(
    input: &Value,
    args: &[Value],
    kwargs: &IndexMap<String, Value>,
) -> Result<Value, LiquidError> {
    let case_name = kwargs
        .get("case")
        .or_else(|| {
            args.first().and_then(|arg| match arg {
                Value::Object(map) => map.get("case"),
                _ => None,
            })
        })
        .map(|v| v.to_output())
        .unwrap_or_default();

    let value = input.to_output();
    let result = match case_name.as_str() {
        "upcase" => value.to_uppercase(),
        "downcase" => value.to_lowercase(),
        _ => value,
    };

    Ok(Value::String(result))
}

fn filter_args_to_s(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let mut output = format!("primary: {}", input.to_output());

    if let Some(Value::Object(map)) = args.first() {
        output.push('\n');
        for (key, value) in map.iter() {
            output.push_str(&format!("\"{}\" => {}, ", key, ruby_filter_value(value)));
        }
    }

    Ok(Value::String(output))
}

fn filter_hmac_sha256(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output()).unwrap_or_default();
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes())
        .map_err(|_| LiquidError::render("internal"))?;
    match input {
        Value::Bytes(bytes) => mac.update(bytes),
        _ => mac.update(input.to_output().as_bytes()),
    }
    Ok(Value::Bytes(mac.finalize().into_bytes().to_vec()))
}

fn ruby_filter_value(value: &Value) -> String {
    match value {
        Value::String(s) => format!("\"{}\"", s),
        Value::Bool(b) => b.to_string(),
        Value::Nil => "nil".to_string(),
        Value::Int(n) => n.to_string(),
        Value::BigInt(n) => n.to_string(),
        Value::Float(f) => crate::value::format_float_pub(*f),
        Value::Bytes(b) => String::from_utf8_lossy(b).to_string(),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(ruby_filter_value).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(key, val)| format!("\"{}\" => {}", key, ruby_filter_value(val)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        Value::Forloop(_) | Value::Tablerowloop(_) => value.to_output(),
        Value::Range(a, b) => format!("{}..{}", a, b),
    }
}

fn filter_append(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let suffix = args.first().map(|v| v.to_output()).unwrap_or_default();
    Ok(Value::String(format!("{}{}", s, suffix)))
}

fn filter_prepend(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let prefix = args.first().map(|v| v.to_output()).unwrap_or_default();
    Ok(Value::String(format!("{}{}", prefix, s)))
}

fn filter_remove(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let pattern = args.first().map(|v| v.to_output()).unwrap_or_default();
    Ok(Value::String(s.replace(&pattern, "")))
}

fn filter_remove_first(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let pattern = args.first().map(|v| v.to_output()).unwrap_or_default();
    Ok(Value::String(s.replacen(&pattern, "", 1)))
}

fn filter_remove_last(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let pattern = args.first().map(|v| v.to_output()).unwrap_or_default();
    if let Some(pos) = s.rfind(&pattern) {
        let mut result = String::with_capacity(s.len() - pattern.len());
        result.push_str(&s[..pos]);
        result.push_str(&s[pos + pattern.len()..]);
        Ok(Value::String(result))
    } else {
        Ok(Value::String(s))
    }
}

/// Process replacement string like Ruby's gsub: `\\` → `\`, trailing `\` → `\`
fn gsub_replacement(repl: &str) -> Result<String, LiquidError> {
    let mut result = String::with_capacity(repl.len());
    let bytes = repl.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        if bytes[i] == b'\\' {
            if i + 1 < len {
                match bytes[i + 1] {
                    b'\\' => {
                        result.push('\\');
                        i += 2;
                    }
                    b'0' | b'&' => {
                        // \0 or \& = whole match (the entire matched text)
                        // Use a special placeholder that filter_replace will substitute with the pattern
                        result.push_str("\x00MATCH\x00");
                        i += 2;
                    }
                    b'1'..=b'9' => {
                        // Back-references: \1 = first capture group
                        // With literal string pattern (no regex), capture groups are empty
                        // So \1...\9 = empty string in simple string replace
                        // (This is Ruby's behavior for gsub with string pattern)
                        // We don't push anything - this effectively removes the matched text
                        i += 2;
                    }
                    b'k' => {
                        // \k<name> named back-reference
                        if i + 2 < len && bytes[i + 2] == b'<' {
                            return Err(LiquidError::render("internal"));
                        }
                        result.push_str("\\k");
                        i += 2;
                    }
                    b'\'' => {
                        // \' in gsub = string after the match
                        result.push_str("\x00AFTER\x00");
                        i += 2;
                    }
                    b'`' => {
                        // \` in gsub = string before the match
                        result.push_str("\x00BEFORE\x00");
                        i += 2;
                    }
                    b'+' => {
                        // \+ in gsub = last capture group = empty without regex
                        i += 2;
                    }
                    _ => {
                        result.push('\\');
                        i += 1;
                    }
                }
            } else {
                // Trailing backslash → outputs as backslash
                result.push('\\');
                i += 1;
            }
        } else {
            result.push(bytes[i] as char);
            i += 1;
        }
    }
    Ok(result)
}

fn filter_replace(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    if args.is_empty() {
        return Err(LiquidError::render(
            "wrong number of arguments (given 1, expected 2..3)",
        ));
    }
    let s = input.to_s();
    let pattern = args.first().map(|v| v.to_output()).unwrap_or_default();
    let replacement_raw = args.get(1).map(|v| v.to_output()).unwrap_or_default();

    if !replacement_raw.contains('\\') {
        return Ok(Value::String(s.replace(&pattern, &replacement_raw)));
    }

    let replacement_template = gsub_replacement(&replacement_raw)?;

    // For each occurrence of pattern, substitute MATCH/AFTER placeholders
    let mut result = String::with_capacity(s.len());
    let mut search_start = 0;
    while let Some(pos) = s[search_start..].find(&pattern) {
        let abs_pos = search_start + pos;
        result.push_str(&s[search_start..abs_pos]);
        // Compute before-match and after-match strings
        let before_match = &s[..abs_pos];
        let after_match = &s[abs_pos + pattern.len()..];
        let rep = replacement_template
            .replace("\x00MATCH\x00", &pattern)
            .replace("\x00AFTER\x00", after_match)
            .replace("\x00BEFORE\x00", before_match);
        result.push_str(&rep);
        search_start = abs_pos + pattern.len();
        if pattern.is_empty() {
            if search_start < s.len() {
                let ch = s[search_start..]
                    .chars()
                    .next()
                    .map(|c| c.len_utf8())
                    .unwrap_or(1);
                result.push_str(&s[search_start..search_start + ch]);
                search_start += ch;
            } else {
                break;
            }
        }
    }
    result.push_str(&s[search_start..]);
    Ok(Value::String(result))
}

fn filter_replace_first(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let pattern = args.first().map(|v| v.to_output()).unwrap_or_default();
    let replacement = args.get(1).map(|v| v.to_output()).unwrap_or_default();
    Ok(Value::String(s.replacen(&pattern, &replacement, 1)))
}

fn filter_replace_last(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let pattern = args.first().map(|v| v.to_output()).unwrap_or_default();
    let replacement = args.get(1).map(|v| v.to_output()).unwrap_or_default();
    if let Some(pos) = s.rfind(&pattern) {
        let mut result = String::with_capacity(s.len() - pattern.len() + replacement.len());
        result.push_str(&s[..pos]);
        result.push_str(&replacement);
        result.push_str(&s[pos + pattern.len()..]);
        Ok(Value::String(result))
    } else {
        Ok(Value::String(s))
    }
}

fn filter_capitalize(input: &Value) -> Result<Value, LiquidError> {
    let s = input.to_s();
    if s.is_empty() {
        return Ok(Value::String(s));
    }
    let mut chars = s.chars();
    let first = chars.next().unwrap().to_uppercase().to_string();
    let rest: String = chars.collect::<String>().to_lowercase();
    Ok(Value::String(format!("{}{}", first, rest)))
}

fn filter_split(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let sep = args.first().map(|v| v.to_output()).unwrap_or_default();
    if sep.is_empty() {
        let chars: Vec<Value> = s.chars().map(|c| Value::String(c.to_string())).collect();
        return Ok(Value::Array(Arc::from(chars)));
    }
    let parts: Vec<Value> = s
        .split(&sep)
        .map(|part| Value::String(part.to_string()))
        .collect();
    let mut parts = parts;
    while parts
        .last()
        .is_some_and(|v| matches!(v, Value::String(s) if s.is_empty()))
    {
        parts.pop();
    }
    Ok(Value::Array(Arc::from(parts)))
}

fn filter_slice(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let first_arg = args.first().unwrap_or(&Value::Int(0));
    if matches!(first_arg, Value::Nil) {
        return Ok(Value::Nil);
    }
    if let Value::String(s) = first_arg {
        let s_trimmed = s.trim();
        if !s_trimmed.is_empty()
            && s_trimmed.parse::<i64>().is_err()
            && s_trimmed.parse::<f64>().is_err()
        {
            return Err(LiquidError::render("invalid integer"));
        }
    }

    let offset = match first_arg {
        Value::BigInt(_) => {
            // Very large BigInt offset → treat as "past end" which means no results
            use num_traits::ToPrimitive;
            if let Value::BigInt(ref n) = first_arg {
                n.to_i64().unwrap_or(i64::MAX)
            } else {
                0
            }
        }
        _ => match first_arg.to_number() {
            Value::Int(n) => n,
            Value::Float(f) => f as i64,
            Value::BigInt(ref n) => {
                use num_traits::ToPrimitive;
                n.to_i64().unwrap_or(i64::MAX)
            }
            _ => 0,
        },
    };

    let length = args
        .get(1)
        .map(|v| match v {
            Value::BigInt(n) => {
                use num_traits::Signed;
                if n.is_negative() {
                    0i64
                } else {
                    i64::MAX
                } // negative BigInt → 0, positive → take all
            }
            _ => match v.to_number() {
                Value::Int(n) => n,
                Value::BigInt(n) => {
                    use num_traits::Signed;
                    if n.is_negative() {
                        0
                    } else {
                        i64::MAX
                    }
                }
                _ => 1,
            },
        })
        .unwrap_or(1);

    match input {
        Value::Array(arr) => {
            let len = arr.len() as i64;
            let start = if offset < 0 {
                if offset < -len {
                    return Ok(Value::Array(Arc::from(Vec::new())));
                }
                (len + offset).max(0) as usize
            } else {
                offset.min(len) as usize
            };
            let end = (start as i64 + length).min(len).max(start as i64) as usize;
            Ok(Value::Array(Arc::from(arr[start..end].to_vec())))
        }
        _ => {
            let s = input.to_s();
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len() as i64;
            let start = if offset < 0 {
                if offset < -len {
                    return Ok(Value::String(String::new()));
                }
                (len + offset).max(0) as usize
            } else {
                offset.min(len) as usize
            };
            let length_clamped = if length < 0 { 0 } else { length };
            let end = (start as i64 + length_clamped).min(len).max(start as i64) as usize;
            let result: String = chars[start..end].iter().collect();
            Ok(Value::String(result))
        }
    }
}

/// Parse a filter integer argument using Ruby's rules.
/// Accepts null-terminated strings, rejects trailing underscores and other chars.
/// Returns Err if the string is an invalid integer representation.
fn parse_filter_int_arg(val: &Value) -> Result<Option<i64>, LiquidError> {
    match val {
        Value::Int(n) => Ok(Some(*n)),
        Value::BigInt(n) => {
            let max_u64 = num_bigint::BigInt::from(u64::MAX);
            let min_i64 = num_bigint::BigInt::from(i64::MIN);
            if *n > max_u64 || *n < min_i64 {
                Err(LiquidError::render("invalid integer"))
            } else {
                use num_traits::ToPrimitive;
                Ok(n.to_i64().or(Some(i64::MAX)))
            }
        }
        Value::Float(_) => Err(LiquidError::render("invalid integer")),
        Value::Nil => Ok(None),
        Value::String(s) => {
            let has_null = s.contains('\0');

            // If null is present, use only the part before it
            let main_part = if has_null {
                if let Some(null_pos) = s.find('\0') {
                    &s[..null_pos]
                } else {
                    s.as_str()
                }
            } else {
                s.as_str()
            };

            let stripped = main_part.trim();

            if stripped.is_empty() {
                return Ok(None);
            }

            // Check for invalid patterns
            let s_check = if stripped.starts_with('-') || stripped.starts_with('+') {
                &stripped[1..]
            } else {
                stripped
            };

            // Check for underscore-separated numbers (like Ruby's 1_000_000)
            let has_underscores = s_check.contains('_');

            if has_underscores {
                // Ruby-style underscore separators: valid only if:
                // - No trailing underscore
                // - No double underscore
                // - Each segment between underscores has only digits
                let ends_with_underscore = s_check.ends_with('_');
                let has_double_underscore = s_check.contains("__");

                if ends_with_underscore || has_double_underscore {
                    return Err(LiquidError::render("invalid integer"));
                }

                // Strip underscores and parse (underscores are digit separators)
                let no_underscores: String = s_check.chars().filter(|&c| c != '_').collect();
                let signed_no_underscores =
                    if stripped.starts_with('-') || stripped.starts_with('+') {
                        format!("{}{}", &stripped[..1], no_underscores)
                    } else {
                        no_underscores.clone()
                    };
                if !no_underscores.chars().all(|c| c.is_ascii_digit()) {
                    return Err(LiquidError::render("invalid integer"));
                }
                if let Ok(n) = signed_no_underscores.parse::<i64>() {
                    return Ok(Some(n));
                } else if let Ok(bi) = signed_no_underscores.parse::<num_bigint::BigInt>() {
                    use num_traits::ToPrimitive;
                    return Ok(bi.to_i64());
                } else {
                    return Err(LiquidError::render("invalid integer"));
                }
            }

            if !s_check.chars().all(|c| c.is_ascii_digit()) {
                return Err(LiquidError::render("invalid integer"));
            }

            // Try to parse as integer
            if let Ok(n) = stripped.parse::<i64>() {
                if has_null {
                    // i64-range values with null byte → invalid (Shopify's rule)
                    return Err(LiquidError::render("invalid integer"));
                }
                Ok(Some(n))
            } else if let Ok(bi) = stripped.parse::<num_bigint::BigInt>() {
                use num_traits::ToPrimitive;
                // Check if within u64 range (positive values up to u64::MAX)
                let is_positive_u64_range = bi >= num_bigint::BigInt::from(0i64)
                    && bi <= num_bigint::BigInt::from(u64::MAX);
                if has_null && is_positive_u64_range {
                    // Positive values in u64 range with null byte → invalid
                    return Err(LiquidError::render("invalid integer"));
                }
                // For values outside i64 range: use i64 min/max (saturate)
                if let Some(n) = bi.to_i64() {
                    Ok(Some(n))
                } else if bi > num_bigint::BigInt::from(0i64) {
                    // Very large positive → treat as i64::MAX
                    Ok(Some(i64::MAX))
                } else {
                    // Very large negative → treat as i64::MIN (causes truncate to 0 → ellipsis)
                    Ok(Some(i64::MIN))
                }
            } else {
                Ok(None)
            }
        }
        Value::Bool(_) => Err(LiquidError::render("invalid integer")),
        _ => Ok(None),
    }
}

fn filter_truncate(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let length_raw = if let Some(v) = args.first() {
        parse_filter_int_arg(v)?
    } else {
        Some(50)
    };

    let ellipsis = args
        .get(1)
        .map(|v| v.to_output())
        .unwrap_or_else(|| "...".to_string());

    let length = match length_raw {
        None => 50usize,
        Some(n) if n < 0 => {
            // Negative length → return just ellipsis
            return Ok(Value::String(ellipsis));
        }
        Some(n) => n as usize,
    };

    let char_count = s.chars().count();
    if char_count <= length {
        Ok(Value::String(s))
    } else {
        let ellipsis_len = ellipsis.chars().count();
        let take = length.saturating_sub(ellipsis_len);
        let cutoff = if take == 0 {
            0
        } else {
            s.char_indices()
                .nth(take)
                .map(|(index, _)| index)
                .unwrap_or(s.len())
        };
        let truncated = &s[..cutoff];
        Ok(Value::String(format!("{}{}", truncated, ellipsis)))
    }
}

fn filter_truncatewords(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let count_raw = if let Some(v) = args.first() {
        parse_filter_int_arg(v)?
    } else {
        Some(15)
    };
    let count = match count_raw {
        None => 15usize,
        Some(n) => n.max(1) as usize,
    };

    let ellipsis = args
        .get(1)
        .map(|v| v.to_output())
        .unwrap_or_else(|| "...".to_string());

    let words: Vec<&str> = split_ascii_whitespace(&s);
    if words.len() < count {
        // Fewer words than count: return joined words (strips leading/trailing whitespace)
        Ok(Value::String(words.join(" ")))
    } else if words.len() == count {
        // Exactly count words: check if original string had leading/trailing whitespace
        // Ruby's split(" ", count+1) would give count+1 elements (last being empty) for
        // strings with leading/trailing whitespace, triggering truncation
        let has_surrounding_whitespace = s.starts_with(|c: char| c.is_ascii_whitespace())
            || s.ends_with(|c: char| c.is_ascii_whitespace());
        if has_surrounding_whitespace {
            // Ruby would see count+1 elements, so truncate with ellipsis
            let truncated = words[..count].join(" ");
            Ok(Value::String(format!("{}{}", truncated, ellipsis)))
        } else {
            // Clean string with exactly count words → no ellipsis
            Ok(Value::String(words.join(" ")))
        }
    } else {
        // More words than count: truncate with ellipsis
        let truncated = words[..count].join(" ");
        Ok(Value::String(format!("{}{}", truncated, ellipsis)))
    }
}

fn filter_escape(input: &Value) -> Result<Value, LiquidError> {
    // Ruby Liquid: escape returns nil for nil input
    if matches!(input, Value::Nil) {
        return Ok(Value::Nil);
    }
    let s = input.to_s();
    let mut escaped = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(ch),
        }
    }
    Ok(Value::String(escaped))
}

fn filter_escape_once(input: &Value) -> Result<Value, LiquidError> {
    // Two single-pass scans instead of 10 sequential .replace() calls (9 intermediate allocs).
    // Pass 1: unescape existing HTML entities so we don't double-escape them.
    let s = input.to_s();
    let mut unescaped = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if s[i..].starts_with("&amp;") {
                unescaped.push('&');
                i += 5;
            } else if s[i..].starts_with("&lt;") {
                unescaped.push('<');
                i += 4;
            } else if s[i..].starts_with("&gt;") {
                unescaped.push('>');
                i += 4;
            } else if s[i..].starts_with("&quot;") {
                unescaped.push('"');
                i += 6;
            } else if s[i..].starts_with("&#39;") {
                unescaped.push('\'');
                i += 5;
            } else {
                unescaped.push('&');
                i += 1;
            }
        } else {
            unescaped.push(bytes[i] as char);
            i += 1;
        }
    }
    // Pass 2: escape the result (identical to filter_escape).
    let mut escaped = String::with_capacity(unescaped.len() + 16);
    for ch in unescaped.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(ch),
        }
    }
    Ok(Value::String(escaped))
}

static STRIP_HTML_BLOCKS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?si)<script.*?</script>|<style.*?</style>|<!--.*?-->").unwrap());

static STRIP_HTML_TAGS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<.*?>").unwrap());

fn filter_strip_html(input: &Value) -> Result<Value, LiquidError> {
    let s = input.to_s();
    // First pass: remove script/style/comment blocks
    let after_blocks = STRIP_HTML_BLOCKS_RE.replace_all(&s, "");
    // Second pass: remove remaining HTML tags
    let result = STRIP_HTML_TAGS_RE.replace_all(&after_blocks, "");
    Ok(Value::String(result.to_string()))
}

fn filter_url_encode(input: &Value) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let mut encoded = String::with_capacity(s.len() * 3);
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                encoded.push(byte as char);
            }
            b' ' => {
                encoded.push('+');
            }
            _ => {
                encoded.push_str(&format!("%{:02X}", byte));
            }
        }
    }
    Ok(Value::String(encoded))
}

fn filter_url_decode(input: &Value) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let s = s.replace('+', " ");
    let decoded = percent_encoding::percent_decode_str(&s)
        .decode_utf8_lossy()
        .to_string();
    Ok(Value::String(decoded))
}

fn filter_base64_encode(input: &Value) -> Result<Value, LiquidError> {
    let encoded = match input {
        Value::Bytes(bytes) => base64::engine::general_purpose::STANDARD.encode(bytes),
        other => base64::engine::general_purpose::STANDARD.encode(other.to_s().as_bytes()),
    };
    Ok(Value::String(encoded))
}

fn filter_base64_decode(input: &Value) -> Result<Value, LiquidError> {
    let s = input.to_s();
    match base64::engine::general_purpose::STANDARD.decode(s.as_bytes()) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(valid) => Ok(Value::String(valid)),
            Err(e) => Ok(Value::Bytes(e.into_bytes())),
        },
        Err(_) => Err(LiquidError::render("invalid base64")),
    }
}

fn filter_base64_url_safe_encode(input: &Value) -> Result<Value, LiquidError> {
    let encoded = match input {
        Value::Bytes(bytes) => base64::engine::general_purpose::URL_SAFE.encode(bytes),
        other => base64::engine::general_purpose::URL_SAFE.encode(other.to_s().as_bytes()),
    };
    Ok(Value::String(encoded))
}

fn filter_base64_url_safe_decode(input: &Value) -> Result<Value, LiquidError> {
    let s = input.to_s();
    let result = base64::engine::general_purpose::URL_SAFE
        .decode(s.as_bytes())
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s.as_bytes()));
    match result {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(valid) => Ok(Value::String(valid)),
            Err(e) => Ok(Value::Bytes(e.into_bytes())),
        },
        Err(_) => Err(LiquidError::render("invalid base64")),
    }
}

enum MathOp {
    Plus,
    Minus,
    Times,
    DividedBy,
    Modulo,
}

fn filter_math_op(input: &Value, args: &[Value], op: MathOp) -> Result<Value, LiquidError> {
    use num_bigint::BigInt as BI;
    use num_traits::{ToPrimitive as _, Zero as _};

    let a = input.to_number();
    let b = args.first().map(|v| v.to_number()).unwrap_or(Value::Int(0));

    // Helper to convert any numeric Value to BigInt
    fn to_bigint(v: &Value) -> Option<BI> {
        match v {
            Value::Int(n) => Some(BI::from(*n)),
            Value::BigInt(n) => Some(n.clone()),
            _ => None,
        }
    }

    match (&a, &b) {
        (Value::Float(x), Value::Float(y)) => Ok(Value::Float(decimal_float_op(*x, *y, &op)?)),
        (Value::Float(x), Value::Int(y)) => Ok(Value::Float(decimal_float_op(*x, *y as f64, &op)?)),
        (Value::Float(x), Value::BigInt(y)) => {
            let yf = y.to_f64().unwrap_or(0.0);
            Ok(Value::Float(decimal_float_op(*x, yf, &op)?))
        }
        (Value::Int(x), Value::Float(y)) => Ok(Value::Float(decimal_float_op(*x as f64, *y, &op)?)),
        (Value::BigInt(x), Value::Float(y)) => {
            let xf = x.to_f64().unwrap_or(0.0);
            Ok(Value::Float(decimal_float_op(xf, *y, &op)?))
        }
        (Value::Int(x), Value::Int(y)) => match op {
            MathOp::Plus => match x.checked_add(*y) {
                Some(r) => Ok(Value::Int(r)),
                None => Ok(Value::BigInt(BI::from(*x) + BI::from(*y))),
            },
            MathOp::Minus => match x.checked_sub(*y) {
                Some(r) => Ok(Value::Int(r)),
                None => Ok(Value::BigInt(BI::from(*x) - BI::from(*y))),
            },
            MathOp::Times => match x.checked_mul(*y) {
                Some(r) => Ok(Value::Int(r)),
                None => Ok(Value::BigInt(BI::from(*x) * BI::from(*y))),
            },
            MathOp::DividedBy => {
                if *y == 0 {
                    Err(LiquidError::render("Liquid error: divided by 0"))
                } else {
                    Ok(Value::Int(x / y))
                }
            }
            MathOp::Modulo => {
                if *y == 0 {
                    Err(LiquidError::render("Liquid error: divided by 0"))
                } else {
                    Ok(Value::Int(x % y))
                }
            }
        },
        _ if matches!((&a, &b), (Value::BigInt(_), _) | (_, Value::BigInt(_))) => {
            let x = to_bigint(&a).unwrap_or_default();
            let y = to_bigint(&b).unwrap_or_default();
            match op {
                MathOp::Plus => Ok(Value::BigInt(&x + &y)),
                MathOp::Minus => Ok(Value::BigInt(&x - &y)),
                MathOp::Times => Ok(Value::BigInt(&x * &y)),
                MathOp::DividedBy => {
                    if y.is_zero() {
                        Err(LiquidError::render("Liquid error: divided by 0"))
                    } else {
                        Ok(Value::BigInt(&x / &y))
                    }
                }
                MathOp::Modulo => {
                    if y.is_zero() {
                        Err(LiquidError::render("Liquid error: divided by 0"))
                    } else {
                        Ok(Value::BigInt(&x % &y))
                    }
                }
            }
        }
        _ => Ok(Value::Int(0)),
    }
}

fn f64_to_decimal(f: f64) -> Decimal {
    // Use ryu for allocation-free float-to-string, then parse into Decimal.
    // This matches Ruby's BigDecimal(f.to_s) semantics: 0.1 + 0.2 = 0.3, not
    // the exact IEEE 754 representation that Decimal::try_from(f64) would give.
    let mut buf = ryu::Buffer::new();
    let s = buf.format(f);
    Decimal::from_str(s).unwrap_or_else(|_| Decimal::try_from(f).unwrap_or(Decimal::ZERO))
}

fn decimal_float_op(x: f64, y: f64, op: &MathOp) -> Result<f64, LiquidError> {
    // Use Decimal arithmetic via string conversion to match Ruby's BigDecimal precision.
    // ryu::Buffer is stack-allocated, so f64_to_decimal avoids any heap allocation.
    let xd = f64_to_decimal(x);
    let yd = f64_to_decimal(y);

    let result = match op {
        MathOp::Plus => Some(xd + yd),
        MathOp::Minus => Some(xd - yd),
        MathOp::Times => Some(xd * yd),
        MathOp::DividedBy => {
            if yd.is_zero() {
                return Ok(x / y); // IEEE 754: infinity
            }
            Some(xd / yd)
        }
        MathOp::Modulo => {
            if yd.is_zero() {
                return Err(LiquidError::render("Liquid error: divided by 0"));
            }
            Some(xd % yd)
        }
    };

    if let Some(d) = result {
        Ok(d.to_f64().unwrap_or(x))
    } else {
        Ok(x)
    }
}

fn filter_abs(input: &Value) -> Result<Value, LiquidError> {
    match input.to_number() {
        Value::Int(n) => {
            match n.checked_abs() {
                Some(abs) => Ok(Value::Int(abs)),
                None => {
                    // i64::MIN overflow → BigInt
                    use num_bigint::BigInt as BI;
                    Ok(Value::BigInt(BI::from(n).abs()))
                }
            }
        }
        Value::BigInt(n) => {
            use num_traits::Signed;
            Ok(Value::BigInt(n.abs()))
        }
        Value::Float(f) => Ok(Value::Float(f.abs())),
        _ => Ok(Value::Int(0)),
    }
}

fn filter_ceil(input: &Value) -> Result<Value, LiquidError> {
    match input.to_number() {
        Value::Int(n) => Ok(Value::Int(n)),
        Value::Float(f) => Ok(Value::Int(f.ceil() as i64)),
        _ => Ok(Value::Int(0)),
    }
}

fn filter_floor(input: &Value) -> Result<Value, LiquidError> {
    match input.to_number() {
        Value::Int(n) => Ok(Value::Int(n)),
        Value::Float(f) => Ok(Value::Int(f.floor() as i64)),
        _ => Ok(Value::Int(0)),
    }
}

fn filter_round(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let precision = args
        .first()
        .and_then(|v| match v.to_number() {
            Value::Int(n) => Some(n as usize),
            _ => None,
        })
        .unwrap_or(0);

    match input.to_number() {
        Value::Int(n) => Ok(Value::Int(n)),
        Value::Float(f) => {
            if precision == 0 {
                Ok(Value::Int(f.round() as i64))
            } else {
                let factor = 10f64.powi(precision as i32);
                Ok(Value::Float((f * factor).round() / factor))
            }
        }
        other => Ok(other),
    }
}

fn filter_at_least(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let min = args.first().map(|v| v.to_number()).unwrap_or(Value::Int(0));
    let val = input.to_number();
    match (&val, &min) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(*a.max(b))),
        (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a.max(*b))),
        (Value::Int(a), Value::Float(b)) => {
            let af = *a as f64;
            if af >= *b {
                Ok(Value::Int(*a))
            } else {
                Ok(Value::Float(*b))
            }
        }
        (Value::Float(a), Value::Int(b)) => {
            if *a >= *b as f64 {
                Ok(Value::Float(*a))
            } else {
                Ok(Value::Int(*b))
            }
        }
        _ => Ok(val),
    }
}

fn filter_at_most(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let max = args.first().map(|v| v.to_number()).unwrap_or(Value::Int(0));
    let val = input.to_number();
    match (&val, &max) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(*a.min(b))),
        (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a.min(*b))),
        (Value::Int(a), Value::Float(b)) => {
            let af = *a as f64;
            if af <= *b {
                Ok(Value::Int(*a))
            } else {
                Ok(Value::Float(*b))
            }
        }
        (Value::Float(a), Value::Int(b)) => {
            if *a <= *b as f64 {
                Ok(Value::Float(*a))
            } else {
                Ok(Value::Int(*b))
            }
        }
        _ => Ok(val),
    }
}

fn filter_join(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let sep = args
        .first()
        .map(|v| v.to_output())
        .unwrap_or_else(|| " ".to_string());
    match input {
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(|v| v.to_output()).collect();
            Ok(Value::String(parts.join(&sep)))
        }
        _ => Ok(Value::String(input.to_output())),
    }
}

fn filter_first(input: &Value) -> Result<Value, LiquidError> {
    match input {
        Value::Array(arr) => Ok(arr.first().cloned().unwrap_or(Value::Nil)),
        Value::Object(map) => {
            if let Some((k, v)) = map.iter().next() {
                Ok(Value::String(format!(
                    "{}{}",
                    crate::value::key_to_output(k),
                    v.to_output()
                )))
            } else {
                Ok(Value::Nil)
            }
        }
        Value::String(s) => Ok(match s.chars().next() {
            Some(c) => Value::String(c.to_string()),
            None => Value::String(String::new()),
        }),
        Value::Range(a, _) => Ok(Value::Int(*a)),
        _ => Ok(Value::Nil),
    }
}

fn filter_last(input: &Value) -> Result<Value, LiquidError> {
    match input {
        Value::Array(arr) => Ok(arr.last().cloned().unwrap_or(Value::Nil)),
        Value::Object(_) => Ok(Value::Nil),
        Value::String(s) => Ok(s
            .chars()
            .last()
            .map(|c| Value::String(c.to_string()))
            .unwrap_or(Value::Nil)),
        Value::Range(_, b) => Ok(Value::Int(*b)),
        _ => Ok(Value::Nil),
    }
}

fn filter_reverse(input: &Value) -> Result<Value, LiquidError> {
    match input {
        Value::Array(arr) => {
            let mut reversed = arr.to_vec();
            reversed.reverse();
            Ok(Value::Array(Arc::from(reversed)))
        }
        // For non-arrays (strings, hashes, etc.): return as-is
        // Ruby Liquid's reverse filter only reverses arrays
        _ => Ok(input.clone()),
    }
}

fn nil_safe_cmp(a: &Value, b: &Value) -> Result<std::cmp::Ordering, LiquidError> {
    match (a, b) {
        (Value::Nil, Value::Nil) => Ok(std::cmp::Ordering::Equal),
        (Value::Nil, _) => Ok(std::cmp::Ordering::Greater), // nil sorts last
        (_, Value::Nil) => Ok(std::cmp::Ordering::Less),    // nil sorts last
        _ => match a.partial_cmp(b) {
            Some(ord) => Ok(ord),
            None => Err(LiquidError::render("cannot sort")),
        },
    }
}

fn filter_sort(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output());
    match input {
        Value::Array(arr) => {
            // Schwartzian transform: pre-compute the sort key for every element once (O(n)),
            // then sort by the cached keys (O(n log n) comparisons, zero allocations in
            // the comparator).  The old approach called lookup_str inside sort_by, which
            // triggered format!() allocations for each of the O(n log n) comparisons.
            let mut keyed: Vec<(Value, &Value)> = if let Some(ref k) = key {
                arr.iter().map(|v| (v.lookup_str(k), v)).collect()
            } else {
                arr.iter().map(|v| (v.clone(), v)).collect()
            };
            let mut sort_error: Option<LiquidError> = None;
            keyed.sort_by(|(ak, _), (bk, _)| {
                if sort_error.is_some() {
                    return std::cmp::Ordering::Equal;
                }
                match nil_safe_cmp(ak, bk) {
                    Ok(ord) => ord,
                    Err(e) => {
                        sort_error = Some(e);
                        std::cmp::Ordering::Equal
                    }
                }
            });
            if let Some(err) = sort_error {
                return Err(err);
            }
            Ok(Value::Array(Arc::from(
                keyed
                    .into_iter()
                    .map(|(_, v)| v.clone())
                    .collect::<Vec<_>>(),
            )))
        }
        _ => Ok(input.clone()),
    }
}

fn filter_sort_natural(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output());
    match input {
        Value::Array(arr) => {
            // Schwartzian transform: pre-compute lowercased string keys once (O(n)),
            // avoiding O(n log n) allocations in the comparator body.
            let keyed: Vec<(Option<String>, &Value)> = if let Some(ref k) = key {
                arr.iter()
                    .map(|v| {
                        let kv = v.lookup_str(k);
                        let sort_key = match kv {
                            Value::Nil => None,
                            other => Some(other.to_output().to_lowercase()),
                        };
                        (sort_key, v)
                    })
                    .collect()
            } else {
                arr.iter()
                    .map(|v| {
                        let sort_key = match v {
                            Value::Nil => None,
                            other => Some(other.to_output().to_lowercase()),
                        };
                        (sort_key, v)
                    })
                    .collect()
            };
            let mut keyed = keyed;
            keyed.sort_by(|(ak, _), (bk, _)| match (ak, bk) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, _) => std::cmp::Ordering::Greater,
                (_, None) => std::cmp::Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            });
            Ok(Value::Array(Arc::from(
                keyed
                    .into_iter()
                    .map(|(_, v)| v.clone())
                    .collect::<Vec<_>>(),
            )))
        }
        _ => Ok(input.clone()),
    }
}

fn filter_uniq(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output());
    match input {
        Value::Array(arr) => {
            let mut seen = std::collections::HashSet::new();
            let mut result = Vec::new();
            for item in arr.iter() {
                let k = if let Some(ref key_name) = key {
                    item.lookup_str(key_name).to_output()
                } else {
                    item.to_output()
                };
                if seen.insert(k) {
                    result.push(item.clone());
                }
            }
            Ok(Value::Array(Arc::from(result)))
        }
        _ => Ok(input.clone()),
    }
}

fn filter_compact(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output());
    match input {
        Value::Array(arr) => {
            let result: Vec<Value> = arr
                .iter()
                .filter(|item| {
                    let val = if let Some(ref k) = key {
                        item.lookup_str(k)
                    } else {
                        (*item).clone()
                    };
                    !matches!(val, Value::Nil)
                })
                .cloned()
                .collect();
            Ok(Value::Array(Arc::from(result)))
        }
        _ => Ok(input.clone()),
    }
}

fn filter_concat(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let other = args
        .first()
        .cloned()
        .unwrap_or(Value::Array(Arc::from(Vec::new())));
    match (input, &other) {
        (Value::Array(a), Value::Array(b)) => {
            let mut result = a.to_vec();
            result.extend(b.iter().cloned());
            Ok(Value::Array(Arc::from(result)))
        }
        _ => Ok(input.clone()),
    }
}

fn filter_map(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output()).unwrap_or_default();
    match input {
        Value::Array(arr) => {
            let result: Vec<Value> = arr.iter().map(|item| item.lookup_str(&key)).collect();
            Ok(Value::Array(Arc::from(result)))
        }
        Value::Object(_) => {
            // For hash input: look up the key and return that value directly
            Ok(input.lookup_str(&key))
        }
        _ => Ok(Value::Nil),
    }
}

fn filter_where(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output()).unwrap_or_default();
    let target = args.get(1).cloned();

    let to_filter: Vec<Value> = match input {
        Value::Array(arr) => arr.iter().cloned().collect(),
        Value::Object(_) => {
            // For objects: wrap in single-element array
            vec![input.clone()]
        }
        _ => return Ok(Value::Array(Arc::from(Vec::new()))),
    };

    if key.is_empty() {
        return Ok(Value::Array(Arc::from(to_filter)));
    }

    let result: Vec<Value> = to_filter
        .iter()
        .filter(|item| {
            let val = match item {
                Value::String(s) => {
                    // For string items: treat as substring/item access
                    if s.contains(&key) {
                        Value::String(key.clone())
                    } else {
                        Value::Nil
                    }
                }
                _ => item.lookup_str(&key),
            };
            match &target {
                Some(t) => &val == t,
                None => val.is_truthy(),
            }
        })
        .cloned()
        .collect();
    Ok(Value::Array(Arc::from(result)))
}

fn filter_reject(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output()).unwrap_or_default();
    let target = args.get(1).cloned();

    match input {
        Value::Array(arr) => {
            let result: Vec<Value> = arr
                .iter()
                .filter(|item| {
                    let val = item.lookup_str(&key);
                    match &target {
                        Some(t) => &val != t,
                        None => !val.is_truthy(),
                    }
                })
                .cloned()
                .collect();
            Ok(Value::Array(Arc::from(result)))
        }
        _ => Ok(Value::Array(Arc::from(Vec::new()))),
    }
}

fn filter_find(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output()).unwrap_or_default();
    let target = args.get(1).cloned();
    match input {
        Value::Array(arr) => {
            for item in arr.iter() {
                let val = item.lookup_str(&key);
                let matches = match &target {
                    Some(t) => &val == t,
                    None => val.is_truthy(),
                };
                if matches {
                    return Ok(item.clone());
                }
            }
            Ok(Value::Nil)
        }
        _ => Ok(Value::Nil),
    }
}

fn filter_find_index(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output()).unwrap_or_default();
    let target = args.get(1).cloned();
    match input {
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let val = item.lookup_str(&key);
                let matches = match &target {
                    Some(t) => &val == t,
                    None => val.is_truthy(),
                };
                if matches {
                    return Ok(Value::Int(i as i64));
                }
            }
            Ok(Value::Nil)
        }
        _ => Ok(Value::Nil),
    }
}

fn filter_has(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output()).unwrap_or_default();
    let target = args.get(1).cloned();
    match input {
        Value::Array(arr) => {
            for item in arr.iter() {
                let val = item.lookup_str(&key);
                let matches = match &target {
                    Some(t) => &val == t,
                    None => val.is_truthy(),
                };
                if matches {
                    return Ok(Value::Bool(true));
                }
            }
            Ok(Value::Bool(false))
        }
        _ => Ok(Value::Bool(false)),
    }
}

fn sum_flatten(arr: &[Value]) -> Vec<Value> {
    let mut result = Vec::new();
    for item in arr {
        match item {
            Value::Array(inner) => result.extend(sum_flatten(inner)),
            _ => result.push(item.clone()),
        }
    }
    result
}

fn filter_sum(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let key = args.first().map(|v| v.to_output());

    match input {
        Value::Array(arr) => {
            let mut int_sum: i64 = 0;
            let mut has_float = false;
            let mut decimal_sum = Decimal::ZERO;

            // Flatten nested arrays when no key is specified
            let items_to_sum: Vec<Value> = if key.is_none() {
                sum_flatten(arr)
            } else {
                arr.iter().cloned().collect()
            };

            for item in &items_to_sum {
                let val = if let Some(ref k) = key {
                    item.lookup_str(k)
                } else {
                    item.clone()
                };

                match val.to_number() {
                    Value::Int(n) => {
                        if has_float {
                            decimal_sum += Decimal::from(n);
                        } else {
                            int_sum += n;
                        }
                    }
                    Value::Float(f) => {
                        if !has_float {
                            decimal_sum = Decimal::from(int_sum);
                            has_float = true;
                        }
                        let f_str = format!("{}", f);
                        if let Ok(d) = Decimal::from_str(&f_str) {
                            decimal_sum += d;
                        } else {
                            decimal_sum += Decimal::try_from(f).unwrap_or(Decimal::ZERO);
                        }
                    }
                    _ => {}
                }
            }

            if has_float {
                Ok(Value::Float(decimal_sum.to_f64().unwrap_or(0.0)))
            } else {
                Ok(Value::Int(int_sum))
            }
        }
        // For non-array, non-numeric inputs: return 0
        // For numeric scalars: return the numeric value itself
        other => match other {
            Value::Int(_) | Value::Float(_) | Value::BigInt(_) => Ok(other.clone()),
            Value::String(_) => {
                let num = other.to_number();
                match num {
                    Value::Int(_) | Value::Float(_) | Value::BigInt(_) => Ok(num),
                    _ => Ok(Value::Int(0)),
                }
            }
            _ => Ok(Value::Int(0)),
        },
    }
}

fn filter_default(
    input: &Value,
    args: &[Value],
    kwargs: &IndexMap<String, Value>,
) -> Result<Value, LiquidError> {
    let default_val = args
        .first()
        .cloned()
        .unwrap_or(Value::String(String::new()));
    let allow_false = kwargs
        .get("allow_false")
        .map(|v| v.is_truthy())
        .unwrap_or(false);

    let should_use_default = if allow_false {
        matches!(input, Value::Nil)
            || matches!(input, Value::String(s) if s.is_empty())
            || matches!(input, Value::Array(a) if a.is_empty())
            || matches!(input, Value::Object(m) if m.is_empty())
    } else {
        matches!(input, Value::Nil)
            || matches!(input, Value::Bool(false))
            || matches!(input, Value::String(s) if s.is_empty())
            || matches!(input, Value::Array(a) if a.is_empty())
            || matches!(input, Value::Object(m) if m.is_empty())
    };

    if should_use_default {
        Ok(default_val)
    } else {
        Ok(input.clone())
    }
}

fn filter_date(input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
    let format_str = args
        .first()
        .map(|v| v.to_output())
        .unwrap_or_else(|| "%F".to_string());
    if format_str.is_empty() {
        return Ok(Value::String(input.to_output()));
    }

    let input_str = input.to_output();

    let parsed = parse_date_input(&input_str, input);
    match parsed {
        Some(dt_info) => {
            let formatted = format_date_custom(&dt_info, &format_str);
            Ok(Value::String(formatted))
        }
        None => Ok(Value::String(input_str)),
    }
}

struct DateInfo {
    datetime: NaiveDateTime,
    tz_offset: Option<i32>,
    tz_name: Option<String>,
}

fn parse_date_input(s: &str, input: &Value) -> Option<DateInfo> {
    let trimmed = s.trim();
    let lower = trimmed.to_lowercase();

    if lower == "now" || lower == "today" {
        let now = frozen_now().unwrap_or_else(Utc::now);
        return Some(DateInfo {
            datetime: now.naive_utc(),
            tz_offset: Some(0),
            tz_name: Some("UTC".to_string()),
        });
    }

    if let Value::Int(n) = input {
        return Some(DateInfo {
            datetime: Utc
                .timestamp_opt(*n, 0)
                .single()
                .unwrap_or_else(Utc::now)
                .naive_utc(),
            tz_offset: Some(0),
            tz_name: Some("UTC".to_string()),
        });
    }

    if let Ok(ts) = trimmed.parse::<i64>() {
        return Some(DateInfo {
            datetime: Utc
                .timestamp_opt(ts, 0)
                .single()
                .unwrap_or_else(Utc::now)
                .naive_utc(),
            tz_offset: Some(0),
            tz_name: Some("UTC".to_string()),
        });
    }

    if let Some(info) = parse_with_tz_offset(trimmed) {
        return Some(info);
    }

    if let Ok(dt) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S") {
        return Some(DateInfo {
            datetime: dt,
            tz_offset: None,
            tz_name: None,
        });
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S") {
        return Some(DateInfo {
            datetime: dt,
            tz_offset: None,
            tz_name: None,
        });
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(trimmed, "%m/%d/%Y") {
        return Some(DateInfo {
            datetime: dt,
            tz_offset: None,
            tz_name: None,
        });
    }
    if let Ok(d) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return Some(DateInfo {
            datetime: d.and_hms_opt(0, 0, 0).unwrap(),
            tz_offset: None,
            tz_name: None,
        });
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(trimmed, "%B %d, %Y %H:%M:%S") {
        return Some(DateInfo {
            datetime: dt,
            tz_offset: None,
            tz_name: None,
        });
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(trimmed, "%a %b %d %H:%M:%S %Y") {
        return Some(DateInfo {
            datetime: dt,
            tz_offset: None,
            tz_name: None,
        });
    }

    None
}

fn parse_with_tz_offset(s: &str) -> Option<DateInfo> {
    let tz_patterns = [
        ("%Y-%m-%d %H:%M:%S %z", true),
        ("%Y-%m-%d %H:%M:%S %:z", true),
    ];

    for (pat, _) in &tz_patterns {
        if let Ok(dt) = chrono::DateTime::parse_from_str(s, pat) {
            let offset_secs = dt.offset().local_minus_utc();
            return Some(DateInfo {
                datetime: dt.naive_local(),
                tz_offset: Some(offset_secs),
                tz_name: None,
            });
        }
    }

    if let Some(rest) = s.strip_suffix(" UTC") {
        if let Ok(dt) = NaiveDateTime::parse_from_str(rest, "%Y-%m-%d %H:%M:%S") {
            return Some(DateInfo {
                datetime: dt,
                tz_offset: Some(0),
                tz_name: Some("UTC".to_string()),
            });
        }
    }

    if s.len() > 6 {
        let maybe_offset = &s[s.len() - 5..];
        if (maybe_offset.starts_with('+') || maybe_offset.starts_with('-'))
            && maybe_offset[1..].chars().all(|c| c.is_ascii_digit())
        {
            let base = &s[..s.len() - 6];
            let sign = if maybe_offset.starts_with('-') { -1 } else { 1 };
            let hours: i32 = maybe_offset[1..3].parse().ok()?;
            let mins: i32 = maybe_offset[3..5].parse().ok()?;
            let offset_secs = sign * (hours * 3600 + mins * 60);

            if let Ok(dt) = NaiveDateTime::parse_from_str(base.trim(), "%Y-%m-%d %H:%M:%S") {
                return Some(DateInfo {
                    datetime: dt,
                    tz_offset: Some(offset_secs),
                    tz_name: None,
                });
            }
            if let Ok(dt) = NaiveDateTime::parse_from_str(base.trim(), "%a, %d %b %Y %H:%M:%S") {
                return Some(DateInfo {
                    datetime: dt,
                    tz_offset: Some(offset_secs),
                    tz_name: None,
                });
            }
        }

        if s.len() > 7 {
            let maybe_offset_colon = &s[s.len() - 6..];
            if (maybe_offset_colon.starts_with('+') || maybe_offset_colon.starts_with('-'))
                && maybe_offset_colon.chars().nth(3) == Some(':')
            {
                let base = &s[..s.len() - 7];
                let sign = if maybe_offset_colon.starts_with('-') {
                    -1
                } else {
                    1
                };
                let hours: i32 = maybe_offset_colon[1..3].parse().ok()?;
                let mins: i32 = maybe_offset_colon[4..6].parse().ok()?;
                let offset_secs = sign * (hours * 3600 + mins * 60);

                if let Ok(dt) = NaiveDateTime::parse_from_str(base.trim(), "%Y-%m-%d %H:%M:%S") {
                    return Some(DateInfo {
                        datetime: dt,
                        tz_offset: Some(offset_secs),
                        tz_name: None,
                    });
                }
            }
        }
    }

    None
}

fn format_date_custom(info: &DateInfo, format: &str) -> String {
    let dt = &info.datetime;
    let mut result = String::new();
    let chars: Vec<char> = format.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        if chars[i] == '%' && i + 1 < len {
            i += 1;
            if chars[i] == '%' {
                result.push('%');
                i += 1;
                continue;
            }
            let mut flag = None;
            if chars[i] == '^'
                || chars[i] == '#'
                || chars[i] == '-'
                || chars[i] == '_'
                || chars[i] == '0'
            {
                flag = Some(chars[i]);
                i += 1;
                if i >= len {
                    result.push('%');
                    result.push(flag.unwrap());
                    break;
                }
            }
            if chars[i] == ':' && i + 1 < len && chars[i + 1] == 'z' {
                let offset = info.tz_offset.unwrap_or(0);
                let sign = if offset < 0 { '-' } else { '+' };
                let abs_offset = offset.unsigned_abs();
                let hours = abs_offset / 3600;
                let mins = (abs_offset % 3600) / 60;
                result.push_str(&format!("{}{:02}:{:02}", sign, hours, mins));
                i += 2;
                continue;
            }
            match chars[i] {
                's' => {
                    let ts = if let Some(offset_secs) = info.tz_offset {
                        let utc_dt = info.datetime - chrono::Duration::seconds(offset_secs as i64);
                        utc_dt.and_utc().timestamp()
                    } else {
                        dt.and_utc().timestamp()
                    };
                    result.push_str(&ts.to_string());
                }
                'z' => {
                    let offset = info.tz_offset.unwrap_or(0);
                    let sign = if offset < 0 { '-' } else { '+' };
                    let abs_offset = offset.unsigned_abs();
                    let hours = abs_offset / 3600;
                    let mins = (abs_offset % 3600) / 60;
                    result.push_str(&format!("{}{:02}{:02}", sign, hours, mins));
                }
                'Z' => {
                    if let Some(ref tz_name) = info.tz_name {
                        result.push_str(tz_name);
                    } else if let Some(offset) = info.tz_offset {
                        let sign = if offset < 0 { '-' } else { '+' };
                        let abs_offset = offset.unsigned_abs();
                        let hours = abs_offset / 3600;
                        let mins = (abs_offset % 3600) / 60;
                        result.push_str(&format!("{}{:02}{:02}", sign, hours, mins));
                    } else {
                        result.push_str("+0000");
                    }
                }
                c => {
                    let valid_specifiers = "aAbBcCdDeFGghHIjklLmMnNpPrRsStTuUVwWxXyYzZ";
                    let base_result = if valid_specifiers.contains(c) {
                        let base_fmt = format!("%{}", c);
                        use std::fmt::Write;
                        let mut buf = String::new();
                        write!(buf, "{}", dt.format(&base_fmt)).ok().map(|_| buf)
                    } else {
                        None
                    };
                    match base_result {
                        Some(s) => {
                            let s = match flag {
                                Some('^') => s.to_uppercase(),
                                Some('#') => {
                                    // Ruby strftime %# swaps case: if ALL uppercase → lowercase,
                                    // otherwise → uppercase
                                    if s.chars().all(|ch| !ch.is_lowercase()) {
                                        s.to_lowercase()
                                    } else {
                                        s.to_uppercase()
                                    }
                                }
                                Some('-') => s.trim_start_matches('0').trim_start().to_string(),
                                Some('_') => {
                                    let trimmed = s.trim_start_matches('0');
                                    let pad = s.len() - trimmed.len();
                                    format!("{}{}", " ".repeat(pad), trimmed)
                                }
                                Some('0') => s,
                                _ => s,
                            };
                            result.push_str(&s);
                        }
                        None => {
                            result.push('%');
                            if let Some(f) = flag {
                                result.push(f);
                            }
                            result.push(c);
                        }
                    }
                }
            }
            i += 1;
        } else {
            result.push(chars[i]);
            i += 1;
        }
    }

    result
}

fn filter_flatten(input: &Value) -> Result<Value, LiquidError> {
    match input {
        Value::Array(arr) => {
            let mut result = Vec::new();
            flatten_recursive(arr, &mut result);
            Ok(Value::Array(Arc::from(result)))
        }
        _ => Ok(input.clone()),
    }
}

fn flatten_recursive(items: &[Value], result: &mut Vec<Value>) {
    for item in items {
        match item {
            Value::Array(inner) => flatten_recursive(inner, result),
            _ => result.push(item.clone()),
        }
    }
}

fn filter_json(input: &Value) -> Result<Value, LiquidError> {
    let json_val = crate::value::to_json(input);
    match serde_json::to_string(&json_val) {
        Ok(s) => Ok(Value::String(s)),
        Err(_) => Ok(Value::String("null".to_string())),
    }
}

fn is_liquid_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0B' | '\x0C')
}

fn split_ascii_whitespace(s: &str) -> Vec<&str> {
    s.split(is_liquid_whitespace)
        .filter(|w| !w.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fastmap::new_index_map;

    fn empty_kwargs() -> IndexMap<String, Value> {
        new_index_map()
    }

    fn run(name: &str, input: &Value, args: &[Value]) -> Result<Value, LiquidError> {
        apply_filter(name, input, args, &empty_kwargs())
    }

    fn run_kw(
        name: &str,
        input: &Value,
        args: &[Value],
        kwargs: &IndexMap<String, Value>,
    ) -> Result<Value, LiquidError> {
        apply_filter(name, input, args, kwargs)
    }

    #[test]
    fn size_int_returns_8() {
        let result = run("size", &Value::Int(42), &[]).unwrap();
        assert_eq!(result, Value::Int(8));
    }

    #[test]
    fn size_nil_returns_0() {
        let result = run("size", &Value::Nil, &[]).unwrap();
        assert_eq!(result, Value::Int(0));
    }

    #[test]
    fn size_string_returns_byte_length() {
        let result = run("size", &Value::String("hello".to_string()), &[]).unwrap();
        assert_eq!(result, Value::Int(5));
    }

    #[test]
    fn size_array() {
        let arr = Value::Array(Arc::from(vec![Value::Int(1), Value::Int(2), Value::Int(3)]));
        let result = run("size", &arr, &[]).unwrap();
        assert_eq!(result, Value::Int(3));
    }

    #[test]
    fn hash_first_returns_key_value_concat() {
        let mut map = new_index_map();
        map.insert("a".to_string(), Value::Int(1));
        let obj = Value::Object(Arc::new(map));
        let result = run("first", &obj, &[]).unwrap();
        assert_eq!(result, Value::String("a1".to_string()));
    }

    #[test]
    fn default_falls_through_for_nil() {
        let result = run(
            "default",
            &Value::Nil,
            &[Value::String("fallback".to_string())],
        )
        .unwrap();
        assert_eq!(result, Value::String("fallback".to_string()));
    }

    #[test]
    fn default_falls_through_for_false() {
        let result = run(
            "default",
            &Value::Bool(false),
            &[Value::String("fallback".to_string())],
        )
        .unwrap();
        assert_eq!(result, Value::String("fallback".to_string()));
    }

    #[test]
    fn default_falls_through_for_empty_string() {
        let result = run(
            "default",
            &Value::String(String::new()),
            &[Value::String("fallback".to_string())],
        )
        .unwrap();
        assert_eq!(result, Value::String("fallback".to_string()));
    }

    #[test]
    fn default_falls_through_for_empty_array() {
        let arr = Value::Array(Arc::from(Vec::new()));
        let result = run("default", &arr, &[Value::String("fallback".to_string())]).unwrap();
        assert_eq!(result, Value::String("fallback".to_string()));
    }

    #[test]
    fn default_falls_through_for_empty_object() {
        let obj = Value::Object(Arc::new(new_index_map()));
        let result = run("default", &obj, &[Value::String("fallback".to_string())]).unwrap();
        assert_eq!(result, Value::String("fallback".to_string()));
    }

    #[test]
    fn default_does_not_fall_through_for_zero() {
        let result = run(
            "default",
            &Value::Int(0),
            &[Value::String("fallback".to_string())],
        )
        .unwrap();
        assert_eq!(result, Value::Int(0));
    }

    #[test]
    fn default_allow_false_keeps_false() {
        let mut kwargs = new_index_map();
        kwargs.insert("allow_false".to_string(), Value::Bool(true));
        let result = run_kw(
            "default",
            &Value::Bool(false),
            &[Value::String("fallback".to_string())],
            &kwargs,
        )
        .unwrap();
        assert_eq!(result, Value::Bool(false));
    }

    #[test]
    fn split_strips_trailing_empties() {
        let result = run(
            "split",
            &Value::String("a,b,".to_string()),
            &[Value::String(",".to_string())],
        )
        .unwrap();
        match result {
            Value::Array(arr) => {
                assert_eq!(arr.len(), 2);
                assert_eq!(arr[0], Value::String("a".to_string()));
                assert_eq!(arr[1], Value::String("b".to_string()));
            }
            _ => panic!("expected Array"),
        }
    }

    #[test]
    fn split_multiple_trailing_empties() {
        let result = run(
            "split",
            &Value::String("x,,".to_string()),
            &[Value::String(",".to_string())],
        )
        .unwrap();
        match result {
            Value::Array(arr) => {
                assert_eq!(arr.len(), 1);
                assert_eq!(arr[0], Value::String("x".to_string()));
            }
            _ => panic!("expected Array"),
        }
    }

    #[test]
    fn url_encode_uses_percent_20_for_spaces() {
        let result = run("url_encode", &Value::String("hello world".to_string()), &[]).unwrap();
        match result {
            Value::String(s) => {
                assert!(s.contains('+'), "Ruby url_encode uses + for spaces: {}", s);
            }
            _ => panic!("expected String"),
        }
    }

    #[test]
    fn url_encode_preserves_alphanumeric() {
        let result = run("url_encode", &Value::String("abc123".to_string()), &[]).unwrap();
        assert_eq!(result, Value::String("abc123".to_string()));
    }

    #[test]
    fn url_encode_encodes_special_chars() {
        let result = run("url_encode", &Value::String("a&b=c".to_string()), &[]).unwrap();
        match result {
            Value::String(s) => {
                assert!(s.contains("%26"), "& should be encoded: {}", s);
                assert!(s.contains("%3D"), "= should be encoded: {}", s);
            }
            _ => panic!("expected String"),
        }
    }

    #[test]
    fn truncate_length_includes_ellipsis() {
        let result = run(
            "truncate",
            &Value::String("Hello World".to_string()),
            &[Value::Int(8)],
        )
        .unwrap();
        match result {
            Value::String(s) => {
                assert_eq!(
                    s.chars().count(),
                    8,
                    "truncated string should be exactly 8 chars: '{}'",
                    s
                );
                assert!(s.ends_with("..."), "should end with ellipsis: '{}'", s);
                assert_eq!(s, "Hello...");
            }
            _ => panic!("expected String"),
        }
    }

    #[test]
    fn truncate_custom_ellipsis() {
        let result = run(
            "truncate",
            &Value::String("Hello World".to_string()),
            &[Value::Int(8), Value::String("--".to_string())],
        )
        .unwrap();
        match result {
            Value::String(s) => {
                assert_eq!(s.chars().count(), 8);
                assert!(s.ends_with("--"));
                assert_eq!(s, "Hello --");
            }
            _ => panic!("expected String"),
        }
    }

    #[test]
    fn truncate_no_truncation_when_short_enough() {
        let result = run(
            "truncate",
            &Value::String("Hi".to_string()),
            &[Value::Int(10)],
        )
        .unwrap();
        assert_eq!(result, Value::String("Hi".to_string()));
    }

    #[test]
    fn reverse_on_array() {
        let arr = Value::Array(Arc::from(vec![Value::Int(1), Value::Int(2), Value::Int(3)]));
        let result = run("reverse", &arr, &[]).unwrap();
        match result {
            Value::Array(a) => {
                assert_eq!(a.as_ref(), &[Value::Int(3), Value::Int(2), Value::Int(1)]);
            }
            _ => panic!("expected Array"),
        }
    }

    #[test]
    fn reverse_on_string_returns_unchanged() {
        let result = run("reverse", &Value::String("hello".to_string()), &[]).unwrap();
        assert_eq!(result, Value::String("hello".to_string()));
    }

    #[test]
    fn upcase() {
        let result = run("upcase", &Value::String("hello".to_string()), &[]).unwrap();
        assert_eq!(result, Value::String("HELLO".to_string()));
    }

    #[test]
    fn downcase() {
        let result = run("downcase", &Value::String("HELLO".to_string()), &[]).unwrap();
        assert_eq!(result, Value::String("hello".to_string()));
    }

    #[test]
    fn capitalize() {
        let result = run("capitalize", &Value::String("hello world".to_string()), &[]).unwrap();
        assert_eq!(result, Value::String("Hello world".to_string()));
    }

    #[test]
    fn strip() {
        let result = run("strip", &Value::String("  hi  ".to_string()), &[]).unwrap();
        assert_eq!(result, Value::String("hi".to_string()));
    }

    #[test]
    fn lstrip() {
        let result = run("lstrip", &Value::String("  hi  ".to_string()), &[]).unwrap();
        assert_eq!(result, Value::String("hi  ".to_string()));
    }

    #[test]
    fn rstrip() {
        let result = run("rstrip", &Value::String("  hi  ".to_string()), &[]).unwrap();
        assert_eq!(result, Value::String("  hi".to_string()));
    }

    #[test]
    fn append_filter() {
        let result = run(
            "append",
            &Value::String("hello".to_string()),
            &[Value::String(" world".to_string())],
        )
        .unwrap();
        assert_eq!(result, Value::String("hello world".to_string()));
    }

    #[test]
    fn prepend_filter() {
        let result = run(
            "prepend",
            &Value::String("world".to_string()),
            &[Value::String("hello ".to_string())],
        )
        .unwrap();
        assert_eq!(result, Value::String("hello world".to_string()));
    }

    #[test]
    fn remove_filter() {
        let result = run(
            "remove",
            &Value::String("hello world hello".to_string()),
            &[Value::String("hello".to_string())],
        )
        .unwrap();
        assert_eq!(result, Value::String(" world ".to_string()));
    }

    #[test]
    fn remove_first_filter() {
        let result = run(
            "remove_first",
            &Value::String("hello world hello".to_string()),
            &[Value::String("hello".to_string())],
        )
        .unwrap();
        assert_eq!(result, Value::String(" world hello".to_string()));
    }

    #[test]
    fn replace_filter() {
        let result = run(
            "replace",
            &Value::String("hello".to_string()),
            &[
                Value::String("l".to_string()),
                Value::String("r".to_string()),
            ],
        )
        .unwrap();
        assert_eq!(result, Value::String("herro".to_string()));
    }

    #[test]
    fn join_filter() {
        let arr = Value::Array(Arc::from(vec![
            Value::String("a".to_string()),
            Value::String("b".to_string()),
            Value::String("c".to_string()),
        ]));
        let result = run("join", &arr, &[Value::String(", ".to_string())]).unwrap();
        assert_eq!(result, Value::String("a, b, c".to_string()));
    }

    #[test]
    fn join_default_separator() {
        let arr = Value::Array(Arc::from(vec![
            Value::String("a".to_string()),
            Value::String("b".to_string()),
        ]));
        let result = run("join", &arr, &[]).unwrap();
        assert_eq!(result, Value::String("a b".to_string()));
    }

    #[test]
    fn first_filter_array() {
        let arr = Value::Array(Arc::from(vec![Value::Int(10), Value::Int(20)]));
        let result = run("first", &arr, &[]).unwrap();
        assert_eq!(result, Value::Int(10));
    }

    #[test]
    fn last_filter_array() {
        let arr = Value::Array(Arc::from(vec![Value::Int(10), Value::Int(20)]));
        let result = run("last", &arr, &[]).unwrap();
        assert_eq!(result, Value::Int(20));
    }

    #[test]
    fn sort_filter() {
        let arr = Value::Array(Arc::from(vec![Value::Int(3), Value::Int(1), Value::Int(2)]));
        let result = run("sort", &arr, &[]).unwrap();
        match result {
            Value::Array(a) => {
                assert_eq!(a.as_ref(), &[Value::Int(1), Value::Int(2), Value::Int(3)]);
            }
            _ => panic!("expected Array"),
        }
    }

    #[test]
    fn uniq_filter() {
        let arr = Value::Array(Arc::from(vec![
            Value::Int(1),
            Value::Int(2),
            Value::Int(1),
            Value::Int(3),
        ]));
        let result = run("uniq", &arr, &[]).unwrap();
        match result {
            Value::Array(a) => {
                assert_eq!(a.len(), 3);
                assert_eq!(a[0], Value::Int(1));
                assert_eq!(a[1], Value::Int(2));
                assert_eq!(a[2], Value::Int(3));
            }
            _ => panic!("expected Array"),
        }
    }

    #[test]
    fn compact_filter() {
        let arr = Value::Array(Arc::from(vec![
            Value::Int(1),
            Value::Nil,
            Value::Int(2),
            Value::Nil,
        ]));
        let result = run("compact", &arr, &[]).unwrap();
        match result {
            Value::Array(a) => {
                assert_eq!(a.len(), 2);
                assert_eq!(a[0], Value::Int(1));
                assert_eq!(a[1], Value::Int(2));
            }
            _ => panic!("expected Array"),
        }
    }

    #[test]
    fn math_plus() {
        assert_eq!(
            run("plus", &Value::Int(3), &[Value::Int(2)]).unwrap(),
            Value::Int(5)
        );
    }

    #[test]
    fn math_minus() {
        assert_eq!(
            run("minus", &Value::Int(5), &[Value::Int(3)]).unwrap(),
            Value::Int(2)
        );
    }

    #[test]
    fn math_times() {
        assert_eq!(
            run("times", &Value::Int(4), &[Value::Int(3)]).unwrap(),
            Value::Int(12)
        );
    }

    #[test]
    fn math_divided_by() {
        assert_eq!(
            run("divided_by", &Value::Int(10), &[Value::Int(3)]).unwrap(),
            Value::Int(3)
        );
    }

    #[test]
    fn math_divided_by_zero() {
        let result = run("divided_by", &Value::Int(10), &[Value::Int(0)]);
        assert!(result.is_err());
    }

    #[test]
    fn math_modulo() {
        assert_eq!(
            run("modulo", &Value::Int(10), &[Value::Int(3)]).unwrap(),
            Value::Int(1)
        );
    }

    #[test]
    fn math_float_plus() {
        assert_eq!(
            run("plus", &Value::Float(0.1), &[Value::Float(0.2)]).unwrap(),
            Value::Float(0.3)
        );
    }

    #[test]
    fn abs_filter() {
        assert_eq!(run("abs", &Value::Int(-5), &[]).unwrap(), Value::Int(5));
        assert_eq!(
            run("abs", &Value::Float(-3.5), &[]).unwrap(),
            Value::Float(3.5)
        );
    }

    #[test]
    fn ceil_filter() {
        assert_eq!(run("ceil", &Value::Float(1.2), &[]).unwrap(), Value::Int(2));
    }

    #[test]
    fn floor_filter() {
        assert_eq!(
            run("floor", &Value::Float(1.9), &[]).unwrap(),
            Value::Int(1)
        );
    }

    #[test]
    fn round_filter() {
        assert_eq!(
            run("round", &Value::Float(1.5), &[]).unwrap(),
            Value::Int(2)
        );
    }

    #[test]
    fn round_with_precision() {
        let result = run("round", &Value::Float(1.2345), &[Value::Int(2)]).unwrap();
        assert_eq!(result, Value::Float(1.23));
    }

    #[test]
    fn escape_filter() {
        let result = run(
            "escape",
            &Value::String("<p>\"hello\" & 'world'</p>".to_string()),
            &[],
        )
        .unwrap();
        assert_eq!(
            result,
            Value::String("&lt;p&gt;&quot;hello&quot; &amp; &#39;world&#39;&lt;/p&gt;".to_string())
        );
    }

    #[test]
    fn escape_nil_returns_nil() {
        assert_eq!(run("escape", &Value::Nil, &[]).unwrap(), Value::Nil);
    }

    #[test]
    fn escape_once_filter() {
        let result = run("escape_once", &Value::String("&amp; &lt;".to_string()), &[]).unwrap();
        assert_eq!(result, Value::String("&amp; &lt;".to_string()));
    }

    #[test]
    fn strip_html_filter() {
        let result = run(
            "strip_html",
            &Value::String("<p>hello <b>world</b></p>".to_string()),
            &[],
        )
        .unwrap();
        assert_eq!(result, Value::String("hello world".to_string()));
    }

    #[test]
    fn strip_newlines_filter() {
        let result = run(
            "strip_newlines",
            &Value::String("hello\nworld\r\nfoo".to_string()),
            &[],
        )
        .unwrap();
        assert_eq!(result, Value::String("helloworldfoo".to_string()));
    }

    #[test]
    fn newline_to_br_filter() {
        let result = run(
            "newline_to_br",
            &Value::String("hello\nworld".to_string()),
            &[],
        )
        .unwrap();
        assert_eq!(result, Value::String("hello<br />\nworld".to_string()));
    }

    #[test]
    fn map_filter() {
        let mut m1 = new_index_map();
        m1.insert("title".to_string(), Value::String("A".to_string()));
        let mut m2 = new_index_map();
        m2.insert("title".to_string(), Value::String("B".to_string()));

        let arr = Value::Array(Arc::from(vec![
            Value::Object(Arc::new(m1)),
            Value::Object(Arc::new(m2)),
        ]));
        let result = run("map", &arr, &[Value::String("title".to_string())]).unwrap();
        match result {
            Value::Array(a) => {
                assert_eq!(a[0], Value::String("A".to_string()));
                assert_eq!(a[1], Value::String("B".to_string()));
            }
            _ => panic!("expected Array"),
        }
    }

    #[test]
    fn where_filter() {
        let mut m1 = new_index_map();
        m1.insert("active".to_string(), Value::Bool(true));
        m1.insert("name".to_string(), Value::String("A".to_string()));
        let mut m2 = new_index_map();
        m2.insert("active".to_string(), Value::Bool(false));
        m2.insert("name".to_string(), Value::String("B".to_string()));

        let arr = Value::Array(Arc::from(vec![
            Value::Object(Arc::new(m1)),
            Value::Object(Arc::new(m2)),
        ]));
        let result = run("where", &arr, &[Value::String("active".to_string())]).unwrap();
        match result {
            Value::Array(a) => {
                assert_eq!(a.len(), 1);
            }
            _ => panic!("expected Array"),
        }
    }

    #[test]
    fn concat_filter() {
        let a = Value::Array(Arc::from(vec![Value::Int(1), Value::Int(2)]));
        let b = Value::Array(Arc::from(vec![Value::Int(3), Value::Int(4)]));
        let result = run("concat", &a, &[b]).unwrap();
        match result {
            Value::Array(arr) => {
                assert_eq!(arr.len(), 4);
            }
            _ => panic!("expected Array"),
        }
    }

    #[test]
    fn flatten_filter() {
        let inner = Value::Array(Arc::from(vec![Value::Int(2), Value::Int(3)]));
        let arr = Value::Array(Arc::from(vec![Value::Int(1), inner, Value::Int(4)]));
        let result = run("flatten", &arr, &[]).unwrap();
        match result {
            Value::Array(a) => {
                assert_eq!(
                    a.as_ref(),
                    &[Value::Int(1), Value::Int(2), Value::Int(3), Value::Int(4)]
                );
            }
            _ => panic!("expected Array"),
        }
    }

    #[test]
    fn base64_encode_decode_roundtrip() {
        let input = Value::String("Hello World".to_string());
        let encoded = run("base64_encode", &input, &[]).unwrap();
        assert_eq!(encoded, Value::String("SGVsbG8gV29ybGQ=".to_string()));
        let decoded = run("base64_decode", &encoded, &[]).unwrap();
        assert_eq!(decoded, Value::String("Hello World".to_string()));
    }

    #[test]
    fn slice_string() {
        let result = run(
            "slice",
            &Value::String("hello".to_string()),
            &[Value::Int(1), Value::Int(3)],
        )
        .unwrap();
        assert_eq!(result, Value::String("ell".to_string()));
    }

    #[test]
    fn slice_negative_offset() {
        let result = run(
            "slice",
            &Value::String("hello".to_string()),
            &[Value::Int(-3), Value::Int(2)],
        )
        .unwrap();
        assert_eq!(result, Value::String("ll".to_string()));
    }

    #[test]
    fn at_least_filter() {
        assert_eq!(
            run("at_least", &Value::Int(3), &[Value::Int(5)]).unwrap(),
            Value::Int(5)
        );
        assert_eq!(
            run("at_least", &Value::Int(10), &[Value::Int(5)]).unwrap(),
            Value::Int(10)
        );
    }

    #[test]
    fn at_most_filter() {
        assert_eq!(
            run("at_most", &Value::Int(10), &[Value::Int(5)]).unwrap(),
            Value::Int(5)
        );
        assert_eq!(
            run("at_most", &Value::Int(3), &[Value::Int(5)]).unwrap(),
            Value::Int(3)
        );
    }

    #[test]
    fn unknown_filter_returns_input() {
        let input = Value::String("hello".to_string());
        let result = run("nonexistent_filter", &input, &[]).unwrap();
        assert_eq!(result, input);
    }

    #[test]
    fn truncatewords_filter() {
        let result = run(
            "truncatewords",
            &Value::String("one two three four five".to_string()),
            &[Value::Int(3)],
        )
        .unwrap();
        assert_eq!(result, Value::String("one two three...".to_string()));
    }

    #[test]
    fn json_filter() {
        let result = run("json", &Value::Int(42), &[]).unwrap();
        assert_eq!(result, Value::String("42".to_string()));
    }

    #[test]
    fn json_filter_object() {
        let mut map = new_index_map();
        map.insert("a".to_string(), Value::Int(1));
        let obj = Value::Object(Arc::new(map));
        let result = run("json", &obj, &[]).unwrap();
        assert_eq!(result, Value::String("{\"a\":1}".to_string()));
    }

    #[test]
    fn date_filter_timestamp() {
        set_frozen_now(0);
        let result = run("date", &Value::Int(0), &[Value::String("%Y".to_string())]).unwrap();
        assert_eq!(result, Value::String("1970".to_string()));
        set_frozen_now(0);
    }

    #[test]
    fn sum_filter() {
        let arr = Value::Array(Arc::from(vec![Value::Int(1), Value::Int(2), Value::Int(3)]));
        assert_eq!(run("sum", &arr, &[]).unwrap(), Value::Int(6));
    }

    #[test]
    fn replace_first_filter() {
        let result = run(
            "replace_first",
            &Value::String("aabaa".to_string()),
            &[
                Value::String("a".to_string()),
                Value::String("x".to_string()),
            ],
        )
        .unwrap();
        assert_eq!(result, Value::String("xabaa".to_string()));
    }

    #[test]
    fn replace_last_filter() {
        let result = run(
            "replace_last",
            &Value::String("aabaa".to_string()),
            &[
                Value::String("a".to_string()),
                Value::String("x".to_string()),
            ],
        )
        .unwrap();
        assert_eq!(result, Value::String("aabax".to_string()));
    }
}
