# Architecture

LiquidRs is a Shopify Liquid template engine implemented in Rust, bridged to Elixir/Erlang via a [Rustler](https://github.com/rustler-packages/rustler) NIF. This document describes the internal architecture, key design decisions, and the rationale behind them.

## Pipeline

Template processing follows a four-stage pipeline:

```
source string
    |
    v
[Lexer]        lexer.rs       Zero-copy template segmentation + expression tokenization
    |
    v
[Parser]       parser.rs      Recursive descent -> typed AST
    |
    v
[AST]          ast.rs         Node tree with parse-time optimizations
    |
    v
[Evaluator]    evaluator.rs   Stack-based AST walker -> output bytes
```

Each stage is a separate module. There is no intermediate representation or bytecode -- the AST is directly evaluated. This keeps the architecture simple and avoids a second optimization pass, while still achieving strong performance through parse-time analysis.

## Module map

```
native/liquid_nif/src/
  lib.rs              NIF entry points, Erlang term <-> Rust Value marshaling
  lexer.rs            Two-stage tokenizer
  parser.rs           Recursive descent parser
  ast.rs              AST node types, parse-time analysis
  value.rs            Value type system, Ruby-compatible coercion
  error.rs            Error types
  fastmap.rs          FxHash-backed collection type aliases
  runtime/
    mod.rs            Runtime module root
    context.rs        Scope stack, variable resolution, filesystem trait
    evaluator.rs      AST walker / renderer
    filters.rs        All 50+ filter implementations
    interrupts.rs     Break/continue signal mechanism
  bin/
    profile.rs        Standalone profiling binary
```

## Lexer (lexer.rs)

Two-stage design matching the Liquid grammar specification.

**Stage 1 -- Template segmentation.** Scans the source string byte-by-byte, producing a flat list of `Segment` variants: `Raw` (static text), `Object` ({{ }}), and `Tag` ({% %}). Segments borrow from the source string via `&str` references -- no copies until AST construction. Trim markers (`{{-`, `-}}`, `{%-`, `-%}`) are tracked per-segment and applied in a second pass.

Raw blocks (`{% raw %}...{% endraw %}`) and comment blocks (`{% comment %}...{% endcomment %}`) are resolved at this stage, including proper nesting tracking.

**Stage 2 -- Expression tokenization.** Takes the `body` of an Object or Tag segment and produces typed tokens (identifiers, string literals, numbers, operators, keywords). Notable Liquid-specific behavior: hyphens are part of identifiers unless surrounded by whitespace, keywords are case-insensitive, and there are no escape sequences in string literals.

## Parser (parser.rs)

Recursive descent parser producing a typed AST. Key Liquid-specific parsing rules:

- **Right-associative `and`/`or`**: Unlike most languages, `a and b or c` parses as `a and (b or c)`. Implemented with right-recursion in the grammar.
- **Keywords-as-variables**: `empty`, `blank`, `nil`, `true`, `false` are treated as variable names (not literals) when followed by `.` or `[`.
- **`{% liquid %}` tag**: Multi-statement tag where each line is parsed as a tag body without delimiters.

The parser also drives parse-time analysis: `BodyInfo` (blank detection for output suppression), `LoopUsage` (whether loop bodies reference their variable or metadata), and `offset_slot` hashing (O(1) offset:continue state lookups).

## AST (ast.rs)

The AST is a tree of `Node` variants covering all Liquid tags, output expressions, and static text. Parse-time optimizations stored in the AST:

- **`BodyInfo::is_blank`**: Precomputed flag indicating whether a block body produces only whitespace. Enables Ruby Liquid's blank-body output suppression without runtime scanning.
- **`LoopUsage`**: Flags indicating whether a for-loop body references its loop variable or metadata. When unused, the evaluator skips scope assignment for that iteration.
- **`offset_slot`**: A `u32` hash of the for-loop's identity (`(var, iterable)`), computed at parse time. The evaluator uses this for O(1) `offset:continue` state lookups instead of formatting a string key per render.

## Value System (value.rs)

The `Value` enum is the core type flowing through the entire engine. It matches Ruby Liquid's type system:

```
Nil | Bool | Int(i64) | BigInt | Float(f64) | String | Bytes | Array | Object | Range | Forloop | Tablerowloop
```

Key design choices:

- **`Arc<[Value]>` for arrays, `Arc<IndexMap>` for objects**: Makes cloning cheap (refcount bump) while keeping parsed data immutable. Critical for `render` tag scope isolation where the parent context's data must be readable but not modifiable.
- **`IndexMap` preserves insertion order**: Matches Ruby Hash semantics. Uses FxHash for fast lookups on short keys.
- **Prefix-encoded object keys**: Keys use a prefix encoding (`:key` for symbols, `~key` for integers, bare `key` for strings) to preserve Ruby type information from the spec converter. This is transparent to template authors.

The five core coercion functions (`to_output`, `to_s`, `to_iterable`, `is_truthy`, `is_blank`) centralize all type conversion. Every tag and filter calls through these -- no inline coercion.

## Evaluator (runtime/evaluator.rs)

Stack-based AST walker that produces output bytes. Key mechanisms:

- **Three-layer scope resolution**: Variables are resolved through scopes (pushed by for/tablerow, written by assign), then counters (increment/decrement, which are separate from assigns), then environments (caller-provided assigns), then static environments (inherited across render boundaries).
- **Interrupt-based break/continue**: `break` and `continue` push signals onto a stack. After each node renders, the evaluator checks for interrupts. Loops consume them; `render` tag creates a fresh stack (containment); `include` shares the parent stack (propagation).
- **Render depth limiting**: Maximum 99 nested `render`/`include` calls to prevent unbounded recursion.
- **Resource limiting**: A monotonic step counter prevents pathological templates from consuming unbounded CPU.

## Filters (runtime/filters.rs)

All 50+ Liquid filters, dispatched by name via a match statement. Notable Ruby-compatibility requirements:

- `int | size` returns 8 (Ruby's Integer byte size on 64-bit)
- `hash | first` returns first key+value concatenated as a string
- `default` falls through for nil, false, "", [], {} -- but NOT for 0 or " "
- `split` strips trailing empties (matching Ruby's `String#split`)
- `url_encode` uses `%20` not `+`
- `truncate` length includes the ellipsis in the character count
- `date` supports integer timestamps, "now"/"today" keywords, and multiple date string formats

## NIF Bridge (lib.rs)

The NIF layer handles:

- **Term marshaling**: Converts Erlang terms to/from Rust `Value` types. Maps, lists, atoms, integers, floats, and binaries are all handled. Object key ordering is preserved via a `__keys__` metadata field.
- **ResourceArc templates**: Compiled templates are wrapped in `Arc` and returned as Erlang references via `ResourceArc`. They are immutable and safe to share across processes.
- **Thread isolation**: Every NIF call spawns a dedicated thread with an 8MB stack. This serves two purposes: (1) prevents deep template recursion from overflowing the BEAM scheduler stack, and (2) isolates Rust panics from the VM via `.join()`.
- **Dirty schedulers**: All NIF functions are marked `schedule = "DirtyCpu"` to avoid blocking the normal BEAM scheduler pool during CPU-intensive renders.

## Performance philosophy

The implementation prioritizes:

1. **Correct first, then fast**: The spec suite is the ground truth. Performance work starts only after correctness is established.
2. **Parse-time over render-time**: Anything that can be computed once at parse time (blank detection, loop usage, offset slots) is moved out of the render hot path.
3. **Minimize allocations in loops**: Hot paths use `Arc` clones (refcount bump), index-based scope updates, and append-to-buffer output instead of string concatenation.
4. **FxHash for internal maps**: Template keys are short and non-adversarial. FxHash is measurably faster than SipHash for this workload.
5. **Profile-driven changes**: Major performance work uses `samply` and targeted Benchee cases. The `native/liquid_nif/src/bin/profile.rs` binary enables standalone Rust profiling without NIF overhead.
