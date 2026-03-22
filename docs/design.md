# Design Specification

> **Note:** This is the original implementation specification written before development began. It served as the design blueprint for the project. Some details (file layout, spec counts, crate names) have evolved since this was written. For the current architecture, see the [README](../README.md).

# liquid_rs -- Rust Liquid Renderer for Elixir

Implementation spec for a Shopify Liquid-compatible renderer in Rust, exposed to Elixir via Rustler NIF. Correctness is validated against the `Shopify/liquid-spec` test suite. Performance target: sub-millisecond renders for typical templates, significantly faster than Ruby Liquid.

**Repo dependency:** `https://github.com/Shopify/liquid-spec` (cloned, used as a test oracle)

---

## 1. Architecture Overview

```
┌─────────────────────────────────────────────────────────┐
│                   Elixir Application                    │
│                                                         │
│   LiquidRs.compile(source) -> {:ok, ref}                │
│   LiquidRs.render(ref, assigns) -> {:ok, string}        │
│   LiquidRs.compile_and_render(source, assigns) -> ...   │
├─────────────────────────────────────────────────────────┤
│                  Rustler NIF Layer                       │
│   ResourceArc<CompiledTemplate> for parsed templates     │
│   JSON serde for assigns (Elixir map → Rust Value)       │
├─────────────────────────────────────────────────────────┤
│                    liquid_rs core                        │
│                                                         │
│   source ──► Lexer ──► Parser ──► AST ──► Renderer      │
│              (zero-copy  (recursive     (stack-based     │
│               tokenizer)  descent)       evaluator)      │
└─────────────────────────────────────────────────────────┘
```

### Crate Layout

```
liquid_rs/
├── Cargo.toml
├── src/
│   ├── lib.rs              # Public API + NIF exports
│   ├── lexer.rs            # Two-stage tokenizer
│   ├── parser.rs           # Recursive descent → AST
│   ├── ast.rs              # Node types
│   ├── runtime/
│   │   ├── mod.rs
│   │   ├── value.rs        # Value enum + coercion
│   │   ├── context.rs      # Scope stack + variable resolution
│   │   ├── evaluator.rs    # AST walker / renderer
│   │   ├── filters.rs      # Filter dispatch + implementations
│   │   └── interrupts.rs   # break/continue mechanism
│   ├── tags/               # One file per tag family
│   │   ├── control_flow.rs # if/unless/case/when
│   │   ├── iteration.rs    # for/tablerow/cycle
│   │   ├── variable.rs     # assign/capture/increment/decrement
│   │   ├── partials.rs     # render/include
│   │   └── misc.rs         # raw/comment/echo/liquid
│   └── error.rs            # LiquidError type
├── native/                 # Rustler NIF bridge
│   └── liquid_nif/
│       ├── Cargo.toml
│       └── src/lib.rs
└── tests/
    ├── spec_runner.rs      # YAML spec loader + harness
    └── spec_tests.rs       # Generated tests from liquid-spec
```

---

## 2. Value System

The `Value` enum is the core type. Every variable, literal, filter input/output, and environment value is a `Value`.

```rust
#[derive(Clone, Debug)]
pub enum Value {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(LiquidString),   // See §2.1
    Array(Vec<Value>),
    Object(IndexMap<String, Value>),  // Preserve insertion order
    Range(i64, i64),        // Lazy — only expanded in to_iterable
}
```

### 2.1 String Representation

Use a small-string-optimized type (either `compact_str::CompactString` or a custom 24-byte inline struct) to avoid heap allocation for short strings. Most Liquid filter outputs are short.

### 2.2 Core Coercion Functions

These five functions centralize all type weirdness. Every tag and filter calls through these — never coerce inline.

#### `to_output(value) → String`

| Input | Output |
|---|---|
| `Nil` | `""` |
| `Bool(true)` | `"true"` |
| `Bool(false)` | `"false"` |
| `Int(n)` | decimal string (no leading zeros) |
| `Float(f)` | `format!("{}", f)` — must match Ruby's `to_s` (no trailing zeros beyond what Ruby emits; `2.857142857142857` not `2.86`) |
| `String(s)` | `s` verbatim |
| `Range(a, b)` | `"{a}..{b}"` (NOT expanded) |
| `Array(items)` | recursive concatenation: `items.iter().map(to_output).collect::<String>()` |
| `Object(map)` | Ruby 2.x inspect format: `{"key"=>"value"}` |

#### `to_iterable(value) → Vec<Value>`

| Input | Result |
|---|---|
| `Nil` | `[]` |
| `Bool(_)` | `[]` |
| `Int(_)` | `[]` |
| `Float(_)` | `[]` |
| `String("")` | `[]` |
| `String(s)` | `[String(s)]` — one iteration, the whole string |
| `Range(a, b)` | expand `[Int(a), Int(a+1), ..., Int(b)]` |
| `Array(v)` | `v` |
| `Object(m)` | `m.iter().map(|(k,v)| Array(vec![String(k), v]))` |

#### `is_truthy(value) → bool`

Only `Nil` and `Bool(false)` are falsy. Everything else (including `0`, `""`, `[]`) is truthy.

#### `is_empty(value) → bool`

True for: `String("")`, `Array([])`, `Object({})`. False for everything else — including `Nil`.

#### `is_blank(value) → bool`

True for: `Nil`, `Bool(false)`, `String("")`, whitespace-only strings, `Array([])`, `Object({})`.

### 2.3 Numeric Coercion (for filters)

```rust
fn to_number(value: &Value) -> Value {
    match value {
        Int(_) | Float(_) => value.clone(),
        String(s) => {
            if let Ok(i) = s.parse::<i64>() { Int(i) }
            else if let Ok(f) = s.parse::<f64>() { Float(f) }
            else { Int(0) }
        }
        Bool(true) => Int(0),  // Not commonly used, but match Ruby
        _ => Int(0),
    }
}
```

Arithmetic: if either operand is `Float`, result is `Float`. Integer division truncates toward zero. Division by zero in strict mode → error; lax mode → implementation-defined.

---

## 3. Lexer

Two-stage design per the Liquid grammar spec.

### 3.1 Stage 1: Template Lexer

Scans the source string producing a flat list of segments:

```rust
enum Segment<'src> {
    Raw(&'src str),                     // Static text
    Object { body: &'src str, trim_left: bool, trim_right: bool },
    Tag { body: &'src str, trim_left: bool, trim_right: bool },
}
```

**Key rules:**

- Delimiters: `{{` / `}}` for objects, `{%` / `%}` for tags
- Trim markers: `{{-` / `-}}` and `{%-` / `-%}` strip adjacent whitespace from the neighboring `Raw` segment
- Edge case: `{{-}}` — the single `-` is both content and dual-trim signal
- `{% raw %}...{% endraw %}` must be handled at this stage — everything between is emitted as `Raw`
- `{% comment %}...{% endcomment %}` nesting must be tracked (including `{% raw %}` depth within comments)
- Zero-copy: segments borrow from source via `&'src str`

**Implementation:** scan byte-by-byte with a state machine. Use a lookup table for `{` to switch into delimiter detection mode. After extracting all segments, do a second pass to apply trim markers (strip trailing whitespace from preceding `Raw`, leading whitespace from following `Raw`).

### 3.2 Stage 2: Expression Lexer

Tokenizes the `body` string within `Object` and `Tag` segments:

```rust
enum Token<'src> {
    Ident(&'src str),       // [a-zA-Z_][a-zA-Z0-9_-]*'?'?
    StringLit(&'src str),   // Single or double quoted, no escapes
    IntLit(i64),
    FloatLit(f64),
    Dot, DotDot, Pipe, Colon, Comma,
    LBracket, RBracket, LParen, RParen,
    Eq, Neq, Lt, LtEq, Gt, GtEq,
    FatArrow,               // => (lax mode)
    // Keywords (case-insensitive)
    And, Or, Contains, True, False, Nil, Null, Empty, Blank,
}
```

**Irregularities to handle:**

- Hyphens in identifiers: `my-variable` is a valid ident — only treat `-` as subtraction if surrounded by whitespace
- `.5` as a float literal (leading decimal)
- Strings have NO escape sequences: `'it\'s'` is invalid, use `"it's"`
- Keywords are case-insensitive: `TRUE`, `Nil`, `NULL` all valid
- `<>` is an alternate not-equals operator

---

## 4. Parser

Recursive descent producing an AST. No separate IR/IL — the AST is directly evaluated.

### 4.1 AST Nodes

```rust
enum Node {
    Text(String),
    Output { expr: FilteredExpr },
    Assign { name: String, value: FilteredExpr },
    Capture { name: String, body: Vec<Node> },
    If { branches: Vec<(Expr, Vec<Node>)>, else_body: Option<Vec<Node>> },
    Unless { condition: Expr, body: Vec<Node>, 
             elsif_branches: Vec<(Expr, Vec<Node>)>,
             else_body: Option<Vec<Node>> },
    Case { expr: Expr, whens: Vec<(Vec<Expr>, Vec<Node>)>, else_body: Option<Vec<Node>> },
    For { var: String, iterable: Expr, body: Vec<Node>, else_body: Option<Vec<Node>>,
          limit: Option<Expr>, offset: Option<ForOffset>, reversed: bool },
    Tablerow { var: String, iterable: Expr, body: Vec<Node>,
               cols: Option<Expr>, limit: Option<Expr>, offset: Option<Expr> },
    Cycle { name: Option<Expr>, values: Vec<Expr> },
    Increment { name: String },
    Decrement { name: String },
    Comment,
    Raw(String),
    Echo { expr: FilteredExpr },
    Liquid { body: Vec<Node> },
    Break,
    Continue,
    Render { partial: String, with: Option<RenderBinding>, 
             for_: Option<Expr>, as_: Option<String>,
             kwargs: Vec<(String, Expr)> },
    Include { partial: Expr, with: Option<Expr>,
              for_: Option<Expr>, as_: Option<String>,
              kwargs: Vec<(String, Expr)> },
}

enum ForOffset { Expr(Expr), Continue }

struct FilteredExpr { base: Expr, filters: Vec<Filter> }
struct Filter { name: String, args: Vec<Expr>, kwargs: Vec<(String, Expr)> }

enum Expr {
    Literal(Value),
    Variable(VariablePath),
    Range(Box<Expr>, Box<Expr>),
    Comparison { left: Box<Expr>, op: CompOp, right: Box<Expr> },
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

// Variable with property chain: foo.bar[0]["baz"]
struct VariablePath {
    root: String,
    lookups: Vec<Lookup>,
}
enum Lookup { Dot(String), Index(Expr) }
```

### 4.2 Expression Parsing Rules

**Critical: `and`/`or` are right-associative** (unlike most languages).

```
a and b or c   →   a and (b or c)
a or b and c   →   a or (b and c)
```

Implement with right-recursion:

```
logical_expr = comparison_expr ( ('and' | 'or') logical_expr )?
```

**Keywords-as-variables:** When `empty`, `blank`, `nil`, `true`, `false` are followed by `.` or `[`, treat them as variable names, not literals. Peek ahead before committing.

**Filter argument parsing:**
1. Parse positional args first
2. Parse keyword args (identified by `IDENT ':'` pattern)
3. In the compiled form, positional args come first, then a hash of keyword args
4. The filter receives `(input, positional_args, keyword_args)`

### 4.3 Tag Parsing

`case/when` — content between `{% case %}` and the first `{% when %}` is discarded. Multiple `{% else %}` clauses are allowed (each runs if no prior `when` matched). `when` values can be separated by `,` or `or`.

`unless` — supports `{% elsif %}` (yes, elsif inside unless) and `{% else %}`.

`{% liquid %}` tag — parse line-by-line, each line is a tag without `{% %}` delimiters. Track block depth for nested structures. `#` starts a comment line.

---

## 5. Runtime / Evaluator

### 5.1 Context (Scope Stack)

Three-layer lookup, searched in order:

```
1. scopes[]              ← Stack of local scopes (assign, for loop vars)
2. environments[]        ← Render-time data (template assigns from Elixir)  
3. static_environments[] ← Global/shared data
```

```rust
pub struct Context {
    scopes: Vec<IndexMap<String, Value>>,
    environments: Vec<IndexMap<String, Value>>,
    static_environments: Vec<IndexMap<String, Value>>,
    registers: Registers,
    counters: HashMap<String, i64>,   // increment/decrement (separate namespace!)
    interrupts: Vec<Interrupt>,
    depth: usize,                     // For recursion limiting
}
```

**Variable lookup:** search scopes top-to-bottom, then environments, then static_environments. First match wins. Return `Nil` if not found anywhere.

**Variable assignment** (`{% assign %}`): always writes to `scopes[0]` (top of stack).

**Scope push/pop:** `for`, `tablerow` push a new scope on entry, pop on exit. `capture` renders its body with the current scope, stores result.

**Depth limiting:** `MAX_DEPTH = 100`. Track across `render` tag boundaries via `base_scope_depth`.

**Squash on init:** when building context, if a key exists in both outer_scope and environments, the environment value wins.

### 5.2 Increment/Decrement

These are **independent from assign variables**, even with the same name.

```rust
// increment: outputs current, then increments
fn tag_increment(ctx: &mut Context, name: &str, out: &mut String) {
    let val = ctx.counters.entry(name.to_string()).or_insert(0);
    write!(out, "{}", val);
    *val += 1;
}
// decrement: decrements first, then outputs
fn tag_decrement(ctx: &mut Context, name: &str, out: &mut String) {
    let val = ctx.counters.entry(name.to_string()).or_insert(0);
    *val -= 1;
    write!(out, "{}", val);
}
```

### 5.3 Interrupts (break/continue)

Stack-based signal propagation:

```rust
enum Interrupt { Break, Continue }
```

- `{% break %}` and `{% continue %}` push onto `ctx.interrupts` and immediately return from the current block body
- After rendering each node in a block body, check `ctx.interrupts.is_empty()` — if not, stop rendering and propagate up
- **Loops** (`for`, `tablerow`) are the consumers: after each iteration body renders, pop the interrupt. `Break` → exit loop. `Continue` → next iteration
- **`render` tag:** creates a fresh interrupt stack (breaks/continues are contained)
- **`include` tag:** shares the parent interrupt stack (breaks/continues propagate to caller)

### 5.4 Partials (render vs include)

| Aspect | `render` | `include` |
|---|---|---|
| Partial name | String literal only (static) | Can be a variable (dynamic) |
| Variable scope | Isolated (fresh scope, only kwargs visible) | Shared (outer scope visible) |
| Interrupts | Isolated (fresh stack) | Shared (propagate to caller) |
| Counters | Isolated (fresh counters) | Shared (same counter namespace) |
| `include` inside | Prohibited — error | Allowed |
| `forloop` with `for` | Provided | Not provided |
| Registers | Copy-on-write wrapper | Same registers |

**Template resolution:** A `FileSystem` trait that maps partial names to source strings. For the NIF layer, the Elixir caller provides a map of `{name → source}` at render time (or uses a callback).

```rust
pub trait FileSystem {
    fn read_template(&self, name: &str) -> Result<String, LiquidError>;
}
```

Parsed partials should be cached in `registers.cached_partials: HashMap<String, Vec<Node>>`.

### 5.5 For Loop

Full loop state machine:

1. Evaluate iterable expression
2. Call `to_iterable()` to get `Vec<Value>`
3. Apply `offset` (skip N items, or resume from `offset:continue` position)
4. Apply `limit` (take at most N items)
5. If `reversed`, reverse the slice
6. If slice is empty and `else_body` exists, render `else_body` and return
7. Push new scope
8. For each item:
   - Set loop variable: `ctx.assign(var, item)`
   - Set `forloop` object (see below)
   - Render body
   - Check interrupts: `Break` → exit, `Continue` → next
9. Pop scope
10. Store final offset position in registers for `offset:continue`

**`forloop` object properties:**

| Property | Value |
|---|---|
| `index` | 1-based (starts at 1) |
| `index0` | 0-based (starts at 0) |
| `rindex` | 1-based from end |
| `rindex0` | 0-based from end |
| `first` | `true` on first iteration |
| `last` | `true` on last iteration |
| `length` | total items (constant) |
| `parentloop` | outer for loop's forloop object, or `nil` |

Implement `forloop` as an `Object` value in the scope. `parentloop` chains via a `forloop_stack` in registers — push on loop entry, pop on exit, and set `parentloop` to the stack top.

**`offset:continue`:** keyed by `"varname-collection_expr_string"`. Store the position after each loop in `registers[:for]`.

### 5.6 Tablerow

Not a for loop — it's an HTML generator. Produces `<tr>` and `<td>` tags with class names and specific whitespace.

**Output format** (for items `[a, b, c, d, e]` with `cols:2`):

```html
<tr class="row1">
<td class="col1">a</td><td class="col2">b</td></tr>
<tr class="row2"><td class="col1">c</td><td class="col2">d</td></tr>
<tr class="row3"><td class="col1">e</td></tr>
```

Whitespace rules: newline after FIRST `<tr class="row1">` only. No spaces between `</td>` and `<td>`. Empty collections still emit `<tr class="row1">\n</tr>`.

Provides `tablerowloop` (NOT `forloop`) with all forloop properties plus: `col`, `col0`, `row`, `col_first`, `col_last`. `col_last` is true at the `cols` position, NOT at the last item.

### 5.7 Cycle

```liquid
{% cycle 'a', 'b', 'c' %}       → unnamed cycle
{% cycle 'grp': 'a', 'b', 'c' %} → named cycle
```

State tracked in `registers[:cycle]` as `HashMap<CycleKey, usize>`. The key is either the group name (if named) or a hash of the values (if unnamed). Unnamed cycles with different values are different cycles.

---

## 6. Filters

Implement as a dispatch table: `HashMap<&str, FilterFn>` where `FilterFn = fn(&Value, &[Value], &HashMap<String, Value>) -> Result<Value, LiquidError>`.

### 6.1 Complete Filter List

**String filters:**
`append`, `prepend`, `remove`, `remove_first`, `remove_last`, `replace`, `replace_first`, `replace_last`, `upcase`, `downcase`, `capitalize`, `strip`, `lstrip`, `rstrip`, `strip_newlines`, `newline_to_br`, `split`, `slice`, `truncate`, `truncatewords`, `escape` (`h` alias), `escape_once`, `strip_html`, `url_encode`, `url_decode`, `base64_encode`, `base64_decode`, `base64_url_safe_encode`, `base64_url_safe_decode`

**Math filters:**
`plus`, `minus`, `times`, `divided_by`, `modulo`, `abs`, `ceil`, `floor`, `round`, `at_least`, `at_most`

**Array filters:**
`join`, `first`, `last`, `reverse`, `sort`, `sort_natural`, `uniq`, `compact`, `concat`, `map`, `where`, `find`, `sum`, `size`

**Misc filters:**
`default`, `date`, `json`, `echo`

### 6.2 Filter Edge Cases / Ruby Quirks

These are mandatory for correctness against the spec:

| Quirk | Behavior |
|---|---|
| `int \| size` | Always returns `8` (Ruby's Integer byte size on 64-bit) |
| `float \| size` | Returns `0` (filter) or `nil` (property access) |
| `bool \| size` | Returns `0` |
| `nil \| size` | Returns `0` |
| `hash \| first` | Returns first key+value concatenated: `"foobar"` for `{foo: "bar"}` |
| `hash \| last` | Returns `nil` / empty |
| `string \| first` | Returns first character |
| `string \| last` | Returns last character |
| `int \| first/last` | Returns `nil` |
| `reverse` on string | Returns the string unchanged (only works on arrays) |
| `default` | Falls through for `nil`, `false`, `""`, `[]`, `{}` — but NOT `0` or `" "` |
| `default` with `allow_false: true` | Only falls through for `nil` and `""` |
| `truncate` length | Includes the ellipsis in the count |
| `split` trailing empties | Stripped (matches Ruby's `String#split`) |
| `url_encode` spaces | Encodes as `%20` (not `+`) |
| `newline_to_br` | Inserts `<br />\n` (preserves the newline) |
| `date` with `"now"` / `"today"` | Special keywords → current time |

### 6.3 `date` Filter

Accepts: integer timestamps, numeric strings (as timestamps), ISO 8601 strings, `"now"`, `"today"` (case-insensitive), and verbose date strings.

Format directives: full strftime compat (`%Y`, `%m`, `%d`, `%H`, `%M`, `%S`, `%B`, `%b`, `%A`, `%a`, `%p`, `%Z`, `%s`, `%%`, etc.). Use the `chrono` crate.

---

## 7. Error Handling

Two modes:

| Mode | Behavior |
|---|---|
| **Strict** | Undefined variables → error. Syntax errors → error. Division by zero → error. |
| **Lax** | Undefined variables → `nil`. Syntax errors → best-effort or ignore. Division by zero → `Infinity` or empty. |

```rust
pub enum LiquidError {
    Syntax { message: String, line: usize, col: usize },
    Render { message: String },
    FileNotFound { name: String },
    StackOverflow,
    MemoryLimit,
}
```

In lax mode, render errors are written inline as `Liquid error: {message}` (matching Ruby's behavior). In strict mode, they propagate as `Err`.

---

## 8. NIF Interface (Rustler)

### 8.1 Elixir API

```elixir
defmodule LiquidRs do
  use Rustler, otp_app: :my_app, crate: "liquid_nif"

  @spec compile(binary()) :: {:ok, reference()} | {:error, binary()}
  def compile(_source), do: :erlang.nif_error(:not_loaded)

  @spec render(reference(), map()) :: {:ok, binary()} | {:error, binary()}
  def render(_template_ref, _assigns), do: :erlang.nif_error(:not_loaded)

  @spec compile_and_render(binary(), map()) :: {:ok, binary()} | {:error, binary()}
  def compile_and_render(_source, _assigns), do: :erlang.nif_error(:not_loaded)

  @spec render_with_filesystem(reference(), map(), map()) :: {:ok, binary()} | {:error, binary()}
  def render_with_filesystem(_template_ref, _assigns, _partials), do: :erlang.nif_error(:not_loaded)
end
```

### 8.2 Rust NIF Side

```rust
use rustler::{Env, ResourceArc, Term, NifResult};

struct CompiledTemplate(Vec<Node>);  // Wrapped in ResourceArc

#[rustler::nif]
fn compile(source: String) -> NifResult<(rustler::Atom, ResourceArc<CompiledTemplate>)> { ... }

#[rustler::nif(schedule = "DirtyCpu")]  // Rendering may be CPU-intensive
fn render(template: ResourceArc<CompiledTemplate>, assigns: Term) -> NifResult<(rustler::Atom, String)> { ... }
```

**Data marshaling:** Use `serde_rustler` or manual `Term` decoding to convert Elixir maps to `Value::Object`. Elixir strings → `Value::String`, integers → `Value::Int`, floats → `Value::Float`, lists → `Value::Array`, `nil` → `Value::Nil`, booleans → `Value::Bool`.

**Compiled template caching:** The `ResourceArc<CompiledTemplate>` lets Elixir hold a reference to a parsed AST across NIF calls. Store these in `persistent_term` or ETS on the Elixir side for cross-process reuse.

### 8.3 Filesystem for Partials

Option A (simple): pass a `%{name => source}` map with every render call. Partials are looked up in this map.

Option B (callback): register an Elixir function as the filesystem resolver. This requires dirty scheduler or threaded NIF to call back into the BEAM safely. More complex but enables lazy loading.

Recommend Option A for v1.

---

## 9. Performance Considerations

### 9.1 Memory

- **Zero-copy lexing:** Segments borrow from the source string. Only materialize strings when needed during AST construction.
- **Small-string optimization:** Most filter outputs and variable names are < 24 bytes. Use `CompactString` or `SmallVec<[u8; 24]>`.
- **Arena allocation:** Consider a bump allocator (`bumpalo`) for AST nodes within a single parse — they all share the template's lifetime.
- **Output buffer:** Pre-allocate the output `String` with estimated capacity (e.g., `source.len() * 1.2`).

### 9.2 CPU

- **Avoid cloning Values in the hot path.** Pass `&Value` through filters where possible; only clone when mutation is needed.
- **Filter dispatch:** Use a perfect hash map or a `match` on interned filter names rather than `HashMap` lookup.
- **For-loop optimization:** Pre-compute `forloop.length`, `forloop.last` before entering the loop. Avoid rebuilding the forloop object each iteration — mutate in place.
- **String output:** Use `write!` into a `String` buffer rather than concatenation.

### 9.3 Benchmarking

Run the `specs/benchmarks/` suite from liquid-spec. These are iteration-timed specs designed to stress-test implementations. Key benchmarks to beat:

- The existing `liquid-rust` (cobalt-org) crate: 4.38ms on Big Table benchmark
- Ruby liquid: should be trivially faster than Ruby
- Target: < 500μs on Big Table, < 10μs on simple templates

---

## 10. Test Strategy

### 10.1 Spec Runner

Build a test harness that:

1. Reads YAML spec files from `liquid-spec/specs/basics/*.yml`
2. For each spec: parse `template`, build `environment` as `Value::Object`, render, compare with `expected`
3. Support `filesystem` field for partial tests
4. Support `errors` field for error-expectation tests
5. Respect `complexity` ordering — run low-complexity first for incremental development

```rust
#[derive(Deserialize)]
struct Spec {
    name: String,
    template: String,
    expected: Option<String>,
    environment: Option<serde_yaml::Value>,
    filesystem: Option<HashMap<String, String>>,
    errors: Option<HashMap<String, Vec<String>>>,
    complexity: Option<u32>,
    error_mode: Option<String>,
}
```

### 10.2 Milestone Order

Follow the complexity ramp from the spec. Each milestone should be a PR that passes all specs at that complexity level.

| Milestone | Complexity | Specs | Features |
|---|---|---|---|
| **M0: Passthrough** | 0–10 | ~10 | Empty template, raw text, whitespace/newline preservation, special characters |
| **M1: Literals** | 11–25 | ~20 | `{{ 'string' }}`, `{{ 42 }}`, `{{ 3.14 }}`, `{{ true }}`, `{{ false }}`, `{{ nil }}` |
| **M2: Variables & Basic Filters** | 26–50 | ~40 | Variable lookup, environment, `upcase`, `downcase`, `capitalize`, `size`, `strip`, `default`, `append`, `assign` |
| **M3: Whitespace & Control Flow** | 51–70 | ~30 | `{{- -}}`, `{%- -%}`, `if`/`else`/`unless`, `for` (basic), ranges |
| **M4: Operators & Loop Features** | 71–100 | ~60 | `==`, `!=`, `<`, `>`, `<=`, `>=`, `and`, `or`, `contains`, `limit`, `offset`, `reversed`, `break`, `continue`, filter chains, `forloop.*`, `capture`, `case`/`when`, `cycle`, `elsif`, math filters (`plus`, `minus`, `times`, `divided_by`, `modulo`, `abs`, `ceil`, `floor`, `round`, `at_least`, `at_most`) |
| **M5: String Filters** | 101–130 | ~60 | `split`, `slice`, `truncate`, `truncatewords`, `escape`, `url_encode`, `url_decode`, `strip_html`, `strip_newlines`, `newline_to_br`, `remove*`, `replace*`, `lstrip`, `rstrip`, `increment`, `decrement`, `comment`, `raw`, `echo`, `liquid` tag |
| **M6: Array Filters & Property Access** | 131–180 | ~50 | `first`, `last`, `join`, `reverse`, `sort`, `sort_natural`, `uniq`, `compact`, `concat`, `map`, `where`, dot/bracket notation, truthy/falsy, `empty`/`blank`, `tablerow` |
| **M7: Advanced** | 181–400 | ~60 | `offset:continue`, `parentloop`, `render`/`include` with all variants (`with`, `for`, `as`, kwargs), filter chains, complex transformations, error handling |
| **M8: Ruby Quirks & Edge Cases** | 400+ | ~100 | All quirks from QUIRKS.md, date filters, base64 filters, `json` filter, `sum`, `find`, `escape_once`, lax mode specs |
| **M9: Production Recordings** | 1000 | ~4,500 | `liquid_ruby/`, `shopify_production_recordings/`, `shopify_theme_dawn/` suites |

### 10.3 CI Integration

```yaml
# In CI pipeline
- cargo test                     # Unit tests
- cargo test --test spec_tests   # All spec tests
- cargo bench                    # Performance regression detection
```

---

## 11. Elixir Integration Patterns

### 11.1 Template Cache (Elixir side)

```elixir
defmodule LiquidRs.Cache do
  @table :liquid_template_cache

  def compile_cached(source) do
    key = :erlang.phash2(source)
    case :persistent_term.get({@table, key}, nil) do
      nil ->
        {:ok, ref} = LiquidRs.compile(source)
        :persistent_term.put({@table, key}, ref)
        {:ok, ref}
      ref -> {:ok, ref}
    end
  end
end
```

### 11.2 Rendering in a Plug/Phoenix Pipeline

```elixir
def render_liquid(conn, template_source, assigns, partials \\ %{}) do
  {:ok, ref} = LiquidRs.Cache.compile_cached(template_source)
  {:ok, html} = LiquidRs.render_with_filesystem(ref, assigns, partials)
  send_resp(conn, 200, html)
end
```

### 11.3 Error Mode Configuration

```elixir
# Application config
config :my_app, :liquid_error_mode, :strict  # or :lax
```

Pass through to the NIF as an option on `render/3`.

---

## 12. Scope / Non-Goals

### In Scope (v1)

- Full `basics` suite pass (752 specs)
- Full `liquid_ruby` suite pass (additional ~2,100 specs, excluding instantiate-dependent specs)
- `render` and `include` with filesystem map
- Strict and lax error modes
- NIF bridge with `compile/render/compile_and_render`
- Template caching via ResourceArc

### Not in Scope (v1)

- Shopify-specific extensions (theme Dawn filters, `content_for_header`, etc.)
- Custom tag/filter registration from Elixir (v2)
- Streaming render (v2)
- Drop protocol / lazy value evaluation from Elixir callbacks (v2)
- `instantiate:ClassName` support from specs (Ruby-specific, requires class registry)
- Lax mode specs (`liquid_ruby_lax/` suite) — deprioritized as these are deprecated parsing behaviors

---

## 13. Dependencies

### Rust (liquid_rs core)

| Crate | Purpose | Notes |
|---|---|---|
| `indexmap` | Ordered HashMap for Object values | Preserves insertion order like Ruby |
| `chrono` | Date filter implementation | strftime formatting |
| `compact_str` | Small-string optimization | Optional — can use std String initially |
| `serde` + `serde_yaml` | Test harness spec loading | Dev dependency only |
| `base64` | Base64 encode/decode filters | |
| `percent-encoding` | URL encode/decode filters | |
| `regex` | `strip_html` filter | Lazy-compiled static regex |

### Rust (NIF bridge)

| Crate | Purpose |
|---|---|
| `rustler` | Erlang NIF bindings |
| `serde_rustler` | Elixir term ↔ Rust serde (optional) |

### Elixir

| Dep | Purpose |
|---|---|
| `rustler` | NIF compilation + loading |

---

## 14. Appendices

### A. Operator Precedence (right-associative)

```
(highest)
  comparison:  ==  !=  <>  <  <=  >  >=  contains
  logical:     and  or     (RIGHT-ASSOCIATIVE, flat precedence between and/or)
(lowest)
```

`a or b and c` parses as `a or (b and c)`. This is unusual — most languages give `and` higher precedence than `or`. Liquid does not.

### B. Truthiness Quick Reference

| Value | `if` truthy? | `default` uses it? | `== empty` | `== blank` |
|---|---|---|---|---|
| `nil` | ✗ | ✗ | ✗ | ✓ |
| `false` | ✗ | ✗ | ✗ | ✓ |
| `true` | ✓ | ✓ | ✗ | ✗ |
| `0` | ✓ | ✓ | ✗ | ✗ |
| `""` | ✓ | ✗ | ✓ | ✓ |
| `"  "` | ✓ | ✓ | ✗ | ✓ |
| `"hello"` | ✓ | ✓ | ✗ | ✗ |
| `[]` | ✓ | ✗ | ✓ | ✓ |
| `[1,2]` | ✓ | ✓ | ✗ | ✗ |
| `{}` | ✓ | ✗ | ✓ | ✓ |

### C. Float Output Format

Must match Ruby's `Float#to_s` behavior:

| Value | Output |
|---|---|
| `3.14` | `"3.14"` |
| `20.0 / 7.0` | `"2.857142857142857"` |
| `1.0` | `"1.0"` |
| `0.0` | `"0.0"` |
| `-0.0` | `"-0.0"` |

Use Rust's default `format!("{}", f)` and verify against Ruby for edge cases. Consider using the `ryu` crate for fast float-to-string if precision matching is an issue.

### D. Reference Materials

- `liquid-spec/docs/implementers/core-abstractions.md` — the five core functions
- `liquid-spec/docs/implementers/grammar.md` — full grammar with irregularities
- `liquid-spec/docs/implementers/scopes.md` — three-layer variable resolution
- `liquid-spec/docs/implementers/partials.md` — render vs include semantics
- `liquid-spec/docs/implementers/interrupts.md` — break/continue propagation
- `liquid-spec/docs/implementers/for-loops.md` — for loop state machine
- `liquid-spec/docs/implementers/tablerow.md` — tablerow HTML generation
- `liquid-spec/docs/implementers/filters.md` — filter edge cases
- `liquid-spec/docs/implementers/ruby-quirks.md` — mandatory Ruby-compat behaviors
- `liquid-spec/QUIRKS.md` — catalog of surprising behaviors
- `liquid-spec/SPECS.md` — how to read and write specs

