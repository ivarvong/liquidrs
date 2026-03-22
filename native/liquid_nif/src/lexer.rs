//! Two-stage tokenizer for Liquid templates.
//!
//! Stage 1 ([`tokenize_template`]) segments the source string into raw text,
//! `{{ }}` object outputs, and `{% %}` tag blocks. It handles `{% raw %}` /
//! `{% comment %}` nesting, whitespace trim markers (`-`), and produces
//! zero-copy segments that borrow from the source string.
//!
//! Stage 2 ([`tokenize_expression`]) tokenizes the body of an object or tag
//! segment into typed tokens: identifiers, string/int/float literals, operators,
//! and keywords. It handles Liquid-specific lexical quirks like hyphens in
//! identifiers, `.5` float syntax, and case-insensitive keywords.

use crate::error::LiquidError;

/// A segment of the template source produced by stage-1 tokenization.
#[derive(Debug, Clone, PartialEq)]
pub enum Segment<'src> {
    Raw(&'src str),
    Object {
        body: &'src str,
        trim_left: bool,
        trim_right: bool,
    },
    Tag {
        body: &'src str,
        trim_left: bool,
        trim_right: bool,
    },
}

/// Stage 1: Segment the template source into raw text, object outputs, and tag blocks.
/// Handles `{% raw %}`, `{% comment %}`, and whitespace trim markers.
pub fn tokenize_template(source: &str) -> Result<Vec<Segment<'_>>, LiquidError> {
    let mut segments = Vec::new();
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut pos = 0;
    let mut raw_depth: usize = 0;
    let mut comment_depth: usize = 0;

    while pos < len {
        if bytes[pos] == b'{' && pos + 1 < len {
            let next = bytes[pos + 1];

            // Inside raw/comment blocks, only look for {% (tags) not {{ (objects)
            if (raw_depth > 0 || comment_depth > 0) && next != b'%' {
                // Not a tag delimiter. Don't try to parse {{ }}.
                // Advance past the { so the raw text scanner picks it up.
                let start = pos;
                pos += 1; // skip past first {
                          // Scan to next { (let raw text scanner handle from there)
                while pos < len && bytes[pos] != b'{' {
                    pos += 1;
                }
                if start < pos {
                    segments.push(Segment::Raw(&source[start..pos]));
                }
                continue;
            }

            if next == b'{' || next == b'%' {
                let is_tag = next == b'%';

                // Inside raw blocks: scan for endraw tag only.
                // Treat everything else (including malformed {%) as raw text.
                if is_tag && raw_depth > 0 && comment_depth == 0 {
                    // Try to find a valid closing %} for this {%
                    // But be careful: {% invalid {% endraw %} should treat
                    // the first {% as raw text and find the real {% endraw %}
                    let trim_left = pos + 2 < len && bytes[pos + 2] == b'-';
                    let start_body = if trim_left { pos + 3 } else { pos + 2 };

                    // Simple scan: find the next %} without crossing another {%
                    if let Some((end_body, end_delim, trim_right)) =
                        find_tag_close_no_nesting(bytes, start_body)
                    {
                        let body = source[start_body..end_body].trim();
                        if body == "endraw" {
                            // Ruby Liquid does NOT track nested raw depth.
                            // The first {% endraw %} closes the raw block regardless of nesting.
                            raw_depth -= 1;
                            if raw_depth == 0 {
                                segments.push(Segment::Tag {
                                    body,
                                    trim_left,
                                    trim_right,
                                });
                                pos = end_delim;
                                continue;
                            }
                        }
                        // Note: {% raw %} inside raw is treated as raw text (no nesting)
                        let raw_text = &source[pos..end_delim];
                        segments.push(Segment::Raw(raw_text));
                        pos = end_delim;
                        continue;
                    } else {
                        // No valid %} found: treat {% as raw text
                        let start = pos;
                        pos += 2;
                        while pos < len
                            && !(bytes[pos] == b'{' && pos + 1 < len && bytes[pos + 1] == b'%')
                        {
                            pos += 1;
                        }
                        segments.push(Segment::Raw(&source[start..pos]));
                        continue;
                    }
                }

                let trim_left = pos + 2 < len && bytes[pos + 2] == b'-';
                let start_body = if trim_left { pos + 3 } else { pos + 2 };

                let (end_body, end_delim, mut trim_right) = if is_tag {
                    // Inside comment/raw blocks, use simple scan that ignores string literals
                    if comment_depth > 0 || raw_depth > 0 {
                        find_tag_close_simple(bytes, start_body)?
                    } else {
                        find_tag_close(bytes, start_body)?
                    }
                } else {
                    find_object_close(bytes, start_body)?
                };

                // Ruby Liquid: token[-3] determines trim_right (equivalent to checking if the
                // char 3 positions before end_delim is '-').
                // This makes {{-}} trim both left AND right (the '-' at pos+2 serves both roles).
                if !trim_right && end_delim >= 3 && bytes[end_delim - 3] == b'-' {
                    trim_right = true;
                }

                let body = &source[start_body..end_body];
                let body = body.trim();

                if is_tag {
                    if comment_depth > 0 {
                        let first_word = body.split_whitespace().next().unwrap_or("");
                        // Inside comments, track raw nesting to handle {% endcomment %} inside raw blocks
                        if first_word == "raw" {
                            raw_depth += 1;
                        } else if first_word == "endraw" {
                            raw_depth = raw_depth.saturating_sub(1);
                        } else if raw_depth == 0 {
                            // Only track comment/endcomment when NOT inside a raw block
                            if first_word == "comment" || first_word == "doc" {
                                comment_depth += 1;
                            } else if first_word == "endcomment" || first_word == "enddoc" {
                                comment_depth -= 1;
                                if comment_depth == 0 {
                                    segments.push(Segment::Tag {
                                        body,
                                        trim_left,
                                        trim_right,
                                    });
                                    pos = end_delim;
                                    continue;
                                }
                            }
                        }
                        pos = end_delim;
                        continue;
                    }

                    if body == "raw" {
                        raw_depth += 1;
                        segments.push(Segment::Tag {
                            body,
                            trim_left,
                            trim_right,
                        });
                        pos = end_delim;
                        continue;
                    }

                    let first_word_outer = body.split_whitespace().next().unwrap_or("");
                    // Handle malformed comment tags like {%comment} (body = "comment}...")
                    let effective_first_word = if first_word_outer.starts_with("comment")
                        && first_word_outer.len() > "comment".len()
                        && !first_word_outer["comment".len()..]
                            .chars()
                            .next()
                            .is_none_or(|c| c.is_alphanumeric() || c == '_')
                    {
                        "comment"
                    } else if first_word_outer.starts_with("endcomment")
                        && first_word_outer.len() > "endcomment".len()
                        && !first_word_outer["endcomment".len()..]
                            .chars()
                            .next()
                            .is_none_or(|c| c.is_alphanumeric() || c == '_')
                    {
                        "endcomment"
                    } else {
                        first_word_outer
                    };
                    if effective_first_word == "comment" || effective_first_word == "doc" {
                        comment_depth += 1;
                        segments.push(Segment::Tag {
                            body,
                            trim_left,
                            trim_right,
                        });
                        pos = end_delim;
                        continue;
                    }
                }

                if raw_depth > 0 {
                    let raw_text = &source[pos..end_delim];
                    segments.push(Segment::Raw(raw_text));
                    pos = end_delim;
                    continue;
                }

                if is_tag {
                    segments.push(Segment::Tag {
                        body,
                        trim_left,
                        trim_right,
                    });
                } else {
                    segments.push(Segment::Object {
                        body,
                        trim_left,
                        trim_right,
                    });
                }

                pos = end_delim;
                continue;
            }
        }

        let start = pos;
        while pos < len {
            if bytes[pos] == b'{' && pos + 1 < len {
                let next = bytes[pos + 1];
                if next == b'{' || next == b'%' {
                    break;
                }
            }
            pos += 1;
        }

        if start < pos {
            segments.push(Segment::Raw(&source[start..pos]));
        }
    }

    apply_trim_whitespace(&mut segments);
    Ok(segments)
}

/// Find tag close %} without crossing another {% delimiter.
/// Returns None if another {% is found before %}.
/// Simple tag close finder that ignores string literals (for use inside comment blocks)
fn find_tag_close_simple(bytes: &[u8], start: usize) -> Result<(usize, usize, bool), LiquidError> {
    let len = bytes.len();
    let mut pos = start;
    while pos < len {
        if bytes[pos] == b'%' && pos + 1 < len && bytes[pos + 1] == b'}' {
            return Ok((pos, pos + 2, false));
        }
        if bytes[pos] == b'-'
            && pos + 1 < len
            && bytes[pos + 1] == b'%'
            && pos + 2 < len
            && bytes[pos + 2] == b'}'
        {
            return Ok((pos, pos + 3, true));
        }
        pos += 1;
    }
    Err(LiquidError::Syntax {
        message: "Unclosed tag".to_string(),
        line: 0,
        col: start,
    })
}

fn find_tag_close_no_nesting(bytes: &[u8], start: usize) -> Option<(usize, usize, bool)> {
    let len = bytes.len();
    let mut pos = start;

    while pos < len {
        // Found another {% before %} — this tag is malformed
        if bytes[pos] == b'{' && pos + 1 < len && bytes[pos + 1] == b'%' {
            return None;
        }
        if bytes[pos] == b'%' && pos + 1 < len && bytes[pos + 1] == b'}' {
            return Some((pos, pos + 2, false));
        }
        if bytes[pos] == b'-'
            && pos + 1 < len
            && bytes[pos + 1] == b'%'
            && pos + 2 < len
            && bytes[pos + 2] == b'}'
        {
            return Some((pos, pos + 3, true));
        }
        if bytes[pos] == b'\'' || bytes[pos] == b'"' {
            let quote = bytes[pos];
            pos += 1;
            while pos < len && bytes[pos] != quote {
                pos += 1;
            }
            if pos < len {
                pos += 1;
            }
        } else {
            pos += 1;
        }
    }

    None
}

fn find_tag_close(bytes: &[u8], start: usize) -> Result<(usize, usize, bool), LiquidError> {
    let len = bytes.len();
    let mut pos = start;
    // When we encounter '#' outside of a string, treat the rest of the tag body as a
    // comment (skip string literal parsing). The %} closer is still recognized.
    let mut in_comment = false;

    while pos < len {
        if bytes[pos] == b'%' && pos + 1 < len && bytes[pos + 1] == b'}' {
            return Ok((pos, pos + 2, false));
        }
        if bytes[pos] == b'-'
            && pos + 1 < len
            && bytes[pos + 1] == b'%'
            && pos + 2 < len
            && bytes[pos + 2] == b'}'
        {
            return Ok((pos, pos + 3, true));
        }
        if in_comment {
            pos += 1;
        } else if bytes[pos] == b'#' {
            in_comment = true;
            pos += 1;
        } else if bytes[pos] == b'\'' || bytes[pos] == b'"' {
            pos = skip_string(bytes, pos)?;
        } else {
            pos += 1;
        }
    }

    Err(LiquidError::Syntax {
        message: "Unclosed tag".to_string(),
        line: 0,
        col: start,
    })
}

fn find_object_close(bytes: &[u8], start: usize) -> Result<(usize, usize, bool), LiquidError> {
    let len = bytes.len();
    let mut pos = start;

    while pos < len {
        if bytes[pos] == b'}' && pos + 1 < len && bytes[pos + 1] == b'}' {
            return Ok((pos, pos + 2, false));
        }
        if bytes[pos] == b'-'
            && pos + 1 < len
            && bytes[pos + 1] == b'}'
            && pos + 2 < len
            && bytes[pos + 2] == b'}'
        {
            return Ok((pos, pos + 3, true));
        }
        if bytes[pos] == b'\'' || bytes[pos] == b'"' {
            // Try to skip the string; if unclosed (lax mode), just advance past the quote
            match skip_string(bytes, pos) {
                Ok(new_pos) => pos = new_pos,
                Err(_) => pos += 1, // lax: ignore unclosed string, continue scanning
            }
        } else {
            pos += 1;
        }
    }

    let line = bytes[..start].iter().filter(|&&b| b == b'\n').count() + 1;
    Err(LiquidError::Syntax {
        message: "Variable '{{' was not properly terminated with regexp: /\\}\\}/".to_string(),
        line,
        col: start,
    })
}

fn skip_string(bytes: &[u8], start: usize) -> Result<usize, LiquidError> {
    let quote = bytes[start];
    let mut pos = start + 1;
    let len = bytes.len();

    while pos < len {
        if bytes[pos] == quote {
            return Ok(pos + 1);
        }
        pos += 1;
    }

    Err(LiquidError::Syntax {
        message: "Unclosed string literal".to_string(),
        line: 0,
        col: start,
    })
}

fn apply_trim_whitespace(segments: &mut [Segment<'_>]) {
    let len = segments.len();

    // Precompute which segments are inside raw blocks
    let mut in_raw = vec![false; len];
    let mut raw_depth: i32 = 0;
    for i in 0..len {
        if let Segment::Tag { body, .. } = &segments[i] {
            let tag = body.split_whitespace().next().unwrap_or("");
            if tag == "raw" {
                raw_depth += 1;
                in_raw[i] = false; // The raw tag itself is NOT inside
            } else if tag == "endraw" {
                raw_depth = (raw_depth - 1).max(0);
                in_raw[i] = false; // The endraw tag itself is NOT inside
            } else {
                in_raw[i] = raw_depth > 0;
            }
        } else {
            in_raw[i] = raw_depth > 0;
        }
    }

    for i in 0..len {
        let should_trim_right = match &segments[i] {
            Segment::Object { trim_left, .. } | Segment::Tag { trim_left, .. } => *trim_left,
            _ => false,
        };

        if should_trim_right && i > 0 && !in_raw[i - 1] {
            if let Segment::Raw(text) = &segments[i - 1] {
                let trimmed = text.trim_end();
                if trimmed.is_empty() {
                    segments[i - 1] = Segment::Raw("");
                } else {
                    let end = trimmed.len();
                    segments[i - 1] = Segment::Raw(&text[..end]);
                }
            }
        }
    }

    let mut trim_leading = false;
    for i in 0..len {
        if trim_leading && !in_raw[i] {
            if let Segment::Raw(text) = &segments[i] {
                let trimmed = text.trim_start();
                if trimmed.is_empty() {
                    segments[i] = Segment::Raw("");
                } else {
                    let start = text.len() - trimmed.len();
                    segments[i] = Segment::Raw(&text[start..]);
                }
            }
            trim_leading = false;
        } else if trim_leading {
            trim_leading = false;
        }

        match &segments[i] {
            Segment::Object { trim_right, .. } | Segment::Tag { trim_right, .. } => {
                trim_leading = *trim_right;
            }
            _ => {}
        }
    }
}

/// A token produced by stage-2 expression tokenization.
#[derive(Debug, Clone, PartialEq)]
pub enum Token<'src> {
    Ident(&'src str),
    StringLit(&'src str),
    IntLit(i64),
    BigIntLit(num_bigint::BigInt),
    FloatLit(f64),
    Dot,
    DotDot,
    Pipe,
    Colon,
    Comma,
    LBracket,
    RBracket,
    LParen,
    RParen,
    Eq,
    Assign, // Single = (not ==), treated as unknown operator in conditions
    Neq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    FatArrow,
    And,
    Or,
    Contains,
    True,
    False,
    Nil,
    Null,
    Empty,
    Blank,
    Question,
    Minus,
    BadQuote,
}

/// Stage 2: Tokenize an expression body (the content between `{{ }}` or `{% %}`)
/// into typed tokens for the parser.
pub fn tokenize_expression(source: &str) -> Result<Vec<Token<'_>>, LiquidError> {
    let mut tokens = Vec::new();
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut pos = 0;

    while pos < len {
        let b = bytes[pos];

        if b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
            pos += 1;
            continue;
        }

        if b == b'\'' || b == b'"' {
            let start = pos + 1;
            pos += 1;
            let scan_start = pos;
            let mut cursor = pos;
            let mut closing_quote = None;
            let mut bad_quote = false;

            while cursor < len {
                if bytes[cursor] == b {
                    closing_quote = Some(cursor);
                    break;
                }
                if bytes[cursor] == b'|'
                    && source[scan_start..cursor].trim().is_empty()
                    && !(cursor + 1 < len && bytes[cursor + 1] == b)
                {
                    bad_quote = true;
                    break;
                }
                cursor += 1;
            }

            if let Some(end_pos) = closing_quote {
                tokens.push(Token::StringLit(&source[start..end_pos]));
                pos = end_pos + 1;
            } else {
                if bad_quote || cursor >= len {
                    tokens.push(Token::BadQuote);
                }
                pos = scan_start;
            }
            continue;
        }

        if b == b'.' {
            if pos + 1 < len && bytes[pos + 1] == b'.' {
                tokens.push(Token::DotDot);
                pos += 2;
            } else if pos + 1 < len && bytes[pos + 1].is_ascii_digit() {
                // Ruby Liquid: ".5" is a VariableLookup with name "5" (dot strips leading dot)
                // Skip the dot, treat the digits as an identifier
                pos += 1; // skip '.'
                let start = pos;
                while pos < len && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
                // Check if there's a decimal part (making it truly a float like ".5.2" which doesn't exist)
                // For ".5", we treat as Ident("5")
                let ident_str = &source[start..pos];
                tokens.push(Token::Ident(ident_str));
            } else {
                tokens.push(Token::Dot);
                pos += 1;
            }
            continue;
        }

        if b.is_ascii_digit()
            || (b == b'-'
                && pos + 1 < len
                && bytes[pos + 1].is_ascii_digit()
                && is_minus_sign_context(&tokens))
        {
            let start = pos;
            if b == b'-' {
                pos += 1;
            }
            while pos < len && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            let is_float =
                pos < len && bytes[pos] == b'.' && pos + 1 < len && bytes[pos + 1] != b'.';
            if is_float {
                pos += 1;
                while pos < len && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
                let s = &source[start..pos];
                if let Ok(f) = s.parse::<f64>() {
                    tokens.push(Token::FloatLit(f));
                }
            } else {
                // Check if next char is alphabetic/underscore → digit-prefixed ident like "123foo"
                let has_alpha_suffix =
                    pos < len && (bytes[pos].is_ascii_alphabetic() || bytes[pos] == b'_');
                if has_alpha_suffix {
                    // Scan remaining ident chars
                    while pos < len && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                        pos += 1;
                    }
                    let s = &source[start..pos];
                    tokens.push(Token::Ident(s));
                } else {
                    let s = &source[start..pos];
                    if let Ok(i) = s.parse::<i64>() {
                        tokens.push(Token::IntLit(i));
                    } else if let Ok(bi) = s.parse::<num_bigint::BigInt>() {
                        tokens.push(Token::BigIntLit(bi));
                    }
                }
            }
            continue;
        }

        if b == b'|' {
            tokens.push(Token::Pipe);
            pos += 1;
            continue;
        }
        if b == b':' {
            tokens.push(Token::Colon);
            pos += 1;
            continue;
        }
        if b == b',' {
            tokens.push(Token::Comma);
            pos += 1;
            continue;
        }
        if b == b'[' {
            tokens.push(Token::LBracket);
            pos += 1;
            continue;
        }
        if b == b']' {
            tokens.push(Token::RBracket);
            pos += 1;
            continue;
        }
        if b == b'(' {
            tokens.push(Token::LParen);
            pos += 1;
            continue;
        }
        if b == b')' {
            tokens.push(Token::RParen);
            pos += 1;
            continue;
        }
        if b == b'?' {
            tokens.push(Token::Question);
            pos += 1;
            continue;
        }

        if b == b'=' {
            if pos + 1 < len && bytes[pos + 1] == b'=' {
                tokens.push(Token::Eq);
                pos += 2;
            } else if pos + 1 < len && bytes[pos + 1] == b'>' {
                tokens.push(Token::FatArrow);
                pos += 2;
            } else {
                tokens.push(Token::Assign);
                pos += 1;
            }
            continue;
        }
        if b == b'!' && pos + 1 < len && bytes[pos + 1] == b'=' {
            tokens.push(Token::Neq);
            pos += 2;
            continue;
        }
        if b == b'<' {
            if pos + 1 < len && bytes[pos + 1] == b'=' {
                tokens.push(Token::LtEq);
                pos += 2;
            } else if pos + 1 < len && bytes[pos + 1] == b'>' {
                tokens.push(Token::Neq);
                pos += 2;
            } else {
                tokens.push(Token::Lt);
                pos += 1;
            }
            continue;
        }
        if b == b'>' {
            if pos + 1 < len && bytes[pos + 1] == b'=' {
                tokens.push(Token::GtEq);
                pos += 2;
            } else {
                tokens.push(Token::Gt);
                pos += 1;
            }
            continue;
        }

        if b == b'-' {
            let has_space_before = pos > 0 && (bytes[pos - 1] == b' ' || bytes[pos - 1] == b'\t');
            let has_space_after =
                pos + 1 < len && (bytes[pos + 1] == b' ' || bytes[pos + 1] == b'\t');

            if (!has_space_before || !has_space_after)
                && (is_ident_start(b) || (pos + 1 < len && is_ident_start(bytes[pos + 1])))
            {
                let start = pos;
                pos += 1;
                while pos < len && is_ident_continue(bytes[pos]) {
                    pos += 1;
                }
                let word = &source[start..pos];
                tokens.push(classify_word(word));
                continue;
            }

            // Standalone '-': emit as Minus token for parser to handle
            tokens.push(Token::Minus);
            pos += 1;
            continue;
        }

        if is_ident_start(b) {
            let start = pos;
            pos += 1;
            while pos < len && is_ident_continue(bytes[pos]) {
                pos += 1;
            }
            if pos < len && bytes[pos] == b'?' {
                pos += 1;
            }
            let word = &source[start..pos];
            tokens.push(classify_word(word));
            continue;
        }

        pos += 1;
    }

    Ok(tokens)
}

fn is_minus_sign_context(tokens: &[Token]) -> bool {
    matches!(
        tokens.last(),
        None | Some(Token::Pipe)
            | Some(Token::Colon)
            | Some(Token::Comma)
            | Some(Token::LParen)
            | Some(Token::LBracket)
            | Some(Token::Eq)
            | Some(Token::Neq)
            | Some(Token::Lt)
            | Some(Token::LtEq)
            | Some(Token::Gt)
            | Some(Token::GtEq)
            | Some(Token::And)
            | Some(Token::Or)
            | Some(Token::DotDot)
    )
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn classify_word<'src>(word: &'src str) -> Token<'src> {
    // Use eq_ignore_ascii_case per keyword to avoid the to_ascii_lowercase()
    // heap allocation that the original match word.to_ascii_lowercase().as_str()
    // pattern triggered on every identifier in every expression.
    if word.eq_ignore_ascii_case("and") {
        Token::And
    } else if word.eq_ignore_ascii_case("or") {
        Token::Or
    } else if word.eq_ignore_ascii_case("contains") {
        Token::Contains
    } else if word.eq_ignore_ascii_case("true") {
        Token::True
    } else if word.eq_ignore_ascii_case("false") {
        Token::False
    } else if word.eq_ignore_ascii_case("nil") {
        Token::Nil
    } else if word.eq_ignore_ascii_case("null") {
        Token::Null
    } else if word.eq_ignore_ascii_case("empty") {
        Token::Empty
    } else if word.eq_ignore_ascii_case("blank") {
        Token::Blank
    } else {
        Token::Ident(word)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_raw_text_only() {
        let segs = tokenize_template("Hello world").unwrap();
        assert_eq!(segs, vec![Segment::Raw("Hello world")]);
    }

    #[test]
    fn segment_object_output() {
        let segs = tokenize_template("{{ name }}").unwrap();
        assert_eq!(
            segs,
            vec![Segment::Object {
                body: "name",
                trim_left: false,
                trim_right: false,
            }]
        );
    }

    #[test]
    fn segment_tag() {
        let segs = tokenize_template("{% if true %}yes{% endif %}").unwrap();
        assert_eq!(segs.len(), 3);
        assert!(matches!(
            segs[0],
            Segment::Tag {
                body: "if true",
                ..
            }
        ));
        assert_eq!(segs[1], Segment::Raw("yes"));
        assert!(matches!(segs[2], Segment::Tag { body: "endif", .. }));
    }

    #[test]
    fn segment_mixed_text_and_objects() {
        let segs = tokenize_template("Hello {{ name }}!").unwrap();
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0], Segment::Raw("Hello "));
        assert!(matches!(segs[1], Segment::Object { body: "name", .. }));
        assert_eq!(segs[2], Segment::Raw("!"));
    }

    #[test]
    fn trim_left_object() {
        let segs = tokenize_template("  {{- x }}").unwrap();
        let obj_seg = segs.iter().find(|s| matches!(s, Segment::Object { .. }));
        match obj_seg {
            Some(Segment::Object {
                body, trim_left, ..
            }) => {
                assert_eq!(*body, "x");
                assert!(*trim_left);
            }
            _ => panic!("expected Object segment"),
        }
        let leading_ws = segs.iter().any(|s| match s {
            Segment::Raw(t) => t.contains("  "),
            _ => false,
        });
        assert!(
            !leading_ws,
            "leading whitespace should be trimmed by trim_left"
        );
    }

    #[test]
    fn trim_right_object() {
        let segs = tokenize_template("{{ x -}}  ").unwrap();
        let obj_seg = segs.iter().find(|s| matches!(s, Segment::Object { .. }));
        match obj_seg {
            Some(Segment::Object { trim_right, .. }) => {
                assert!(*trim_right);
            }
            _ => panic!("expected Object segment"),
        }
    }

    #[test]
    fn trim_both_tag() {
        let segs = tokenize_template("  {%- assign x = 1 -%}  next").unwrap();
        let tag_seg = segs.iter().find(|s| matches!(s, Segment::Tag { .. }));
        match tag_seg {
            Some(Segment::Tag {
                trim_left,
                trim_right,
                ..
            }) => {
                assert!(*trim_left);
                assert!(*trim_right);
            }
            _ => panic!("expected Tag segment"),
        }
    }

    #[test]
    fn raw_block_preserves_content() {
        let segs = tokenize_template("{% raw %}{{ not_parsed }}{% endraw %}").unwrap();
        let has_raw_content = segs.iter().any(|s| match s {
            Segment::Raw(t) => t.contains("not_parsed"),
            Segment::Object { body, .. } => body.contains("not_parsed"),
            _ => false,
        });
        assert!(
            has_raw_content,
            "raw block content should be preserved: {:?}",
            segs
        );
    }

    #[test]
    fn comment_block_structure() {
        let segs = tokenize_template("{% comment %}ignored{% endcomment %}").unwrap();
        let has_comment_tag = segs.iter().any(|s| match s {
            Segment::Tag { body, .. } => body.contains("comment") || body.contains("endcomment"),
            _ => false,
        });
        assert!(
            has_comment_tag,
            "comment produces Tag segments for parser to handle"
        );
    }

    #[test]
    fn nested_comment_block() {
        let result =
            tokenize_template("{% comment %}{% comment %}inner{% endcomment %}{% endcomment %}");
        assert!(result.is_ok(), "nested comments should parse without error");
    }

    #[test]
    fn expr_tokenize_identifiers() {
        let tokens = tokenize_expression("foo bar_baz").unwrap();
        assert_eq!(tokens, vec![Token::Ident("foo"), Token::Ident("bar_baz")]);
    }

    #[test]
    fn expr_tokenize_string_literals() {
        let tokens = tokenize_expression("'hello' \"world\"").unwrap();
        assert_eq!(
            tokens,
            vec![Token::StringLit("hello"), Token::StringLit("world")]
        );
    }

    #[test]
    fn expr_tokenize_numbers() {
        let tokens = tokenize_expression("42 3.15").unwrap();
        assert_eq!(tokens, vec![Token::IntLit(42), Token::FloatLit(3.15)]);
    }

    #[test]
    fn expr_tokenize_negative_number() {
        let tokens = tokenize_expression("-5").unwrap();
        assert_eq!(tokens, vec![Token::IntLit(-5)]);
    }

    #[test]
    fn expr_tokenize_operators() {
        let tokens = tokenize_expression("== != < <= > >=").unwrap();
        assert_eq!(
            tokens,
            vec![
                Token::Eq,
                Token::Neq,
                Token::Lt,
                Token::LtEq,
                Token::Gt,
                Token::GtEq
            ]
        );
    }

    #[test]
    fn expr_tokenize_pipe_and_colon() {
        let tokens = tokenize_expression("x | upcase | append: 'y'").unwrap();
        assert_eq!(
            tokens,
            vec![
                Token::Ident("x"),
                Token::Pipe,
                Token::Ident("upcase"),
                Token::Pipe,
                Token::Ident("append"),
                Token::Colon,
                Token::StringLit("y"),
            ]
        );
    }

    #[test]
    fn expr_tokenize_dot_and_dotdot() {
        let tokens = tokenize_expression("a.b 1..10").unwrap();
        assert_eq!(
            tokens,
            vec![
                Token::Ident("a"),
                Token::Dot,
                Token::Ident("b"),
                Token::IntLit(1),
                Token::DotDot,
                Token::IntLit(10),
            ]
        );
    }

    #[test]
    fn expr_tokenize_brackets_and_parens() {
        let tokens = tokenize_expression("a[0] (1..5)").unwrap();
        assert_eq!(
            tokens,
            vec![
                Token::Ident("a"),
                Token::LBracket,
                Token::IntLit(0),
                Token::RBracket,
                Token::LParen,
                Token::IntLit(1),
                Token::DotDot,
                Token::IntLit(5),
                Token::RParen,
            ]
        );
    }

    #[test]
    fn expr_tokenize_hyphenated_identifier() {
        let tokens = tokenize_expression("my-variable").unwrap();
        assert_eq!(tokens, vec![Token::Ident("my-variable")]);
    }

    #[test]
    fn expr_keywords_case_insensitive_true() {
        let tokens = tokenize_expression("TRUE True true").unwrap();
        assert_eq!(tokens, vec![Token::True, Token::True, Token::True]);
    }

    #[test]
    fn expr_keywords_case_insensitive_nil_null() {
        let tokens = tokenize_expression("NIL Nil nil NULL Null null").unwrap();
        assert_eq!(
            tokens,
            vec![
                Token::Nil,
                Token::Nil,
                Token::Nil,
                Token::Null,
                Token::Null,
                Token::Null,
            ]
        );
    }

    #[test]
    fn expr_keywords_and_or_contains() {
        let tokens = tokenize_expression("AND Or CONTAINS").unwrap();
        assert_eq!(tokens, vec![Token::And, Token::Or, Token::Contains]);
    }

    #[test]
    fn expr_keywords_empty_blank() {
        let tokens = tokenize_expression("empty blank EMPTY BLANK").unwrap();
        assert_eq!(
            tokens,
            vec![Token::Empty, Token::Blank, Token::Empty, Token::Blank]
        );
    }

    #[test]
    fn expr_assign_operator() {
        let tokens = tokenize_expression("x = 1").unwrap();
        assert_eq!(
            tokens,
            vec![Token::Ident("x"), Token::Assign, Token::IntLit(1)]
        );
    }

    #[test]
    fn expr_fat_arrow() {
        let tokens = tokenize_expression("a => b").unwrap();
        assert_eq!(
            tokens,
            vec![Token::Ident("a"), Token::FatArrow, Token::Ident("b")]
        );
    }

    #[test]
    fn expr_neq_diamond() {
        let tokens = tokenize_expression("a <> b").unwrap();
        assert_eq!(
            tokens,
            vec![Token::Ident("a"), Token::Neq, Token::Ident("b")]
        );
    }

    #[test]
    fn trim_dash_object_both_sides() {
        let segs = tokenize_template("{{-}}").unwrap();
        if let Segment::Object {
            trim_left,
            trim_right,
            ..
        } = &segs[0]
        {
            assert!(*trim_left, "{{-}} should trim left");
            assert!(*trim_right, "{{-}} should also trim right");
        } else {
            panic!("expected Object segment");
        }
    }

    #[test]
    fn unclosed_object_returns_error() {
        let result = tokenize_template("{{ unclosed");
        assert!(result.is_err());
    }

    #[test]
    fn whitespace_trim_removes_adjacent_whitespace() {
        let segs = tokenize_template("  {{- x -}}  ").unwrap();
        let raw_segs: Vec<&str> = segs
            .iter()
            .filter_map(|s| match s {
                Segment::Raw(t) => Some(*t),
                _ => None,
            })
            .filter(|t| !t.is_empty())
            .collect();
        assert!(raw_segs.is_empty(), "all whitespace should be trimmed");
    }

    #[test]
    fn expr_comma() {
        let tokens = tokenize_expression("a, b").unwrap();
        assert_eq!(
            tokens,
            vec![Token::Ident("a"), Token::Comma, Token::Ident("b")]
        );
    }

    #[test]
    fn expr_question_mark() {
        let tokens = tokenize_expression("truthy?").unwrap();
        assert_eq!(tokens, vec![Token::Ident("truthy?")]);
    }

    #[test]
    fn expr_minus_as_subtraction_context() {
        let tokens = tokenize_expression("a - b").unwrap();
        assert_eq!(
            tokens,
            vec![Token::Ident("a"), Token::Minus, Token::Ident("b")]
        );
    }
}
