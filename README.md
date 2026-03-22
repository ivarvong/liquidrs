# LiquidRs

A Shopify [Liquid](https://shopify.github.io/liquid/) template engine written in Rust, exposed to Elixir via [Rustler](https://github.com/rustler-packages/rustler) NIF.

LiquidRs targets exact behavioral compatibility with Ruby Liquid, validated against the official [Shopify/liquid-spec](https://github.com/Shopify/liquid-spec) test suite -- the same suite Shopify uses to verify Ruby Liquid itself.

## Why

Liquid is Shopify's template language. Existing implementations are either Ruby (correct but slow) or alternative-language ports (fast but incomplete). LiquidRs aims to be both: a from-scratch Rust implementation that passes the full Shopify spec suite while running significantly faster than Ruby for complex templates.

The Rust core is exposed to Elixir/Erlang via a Rustler NIF, making it usable from any BEAM application. Compiled templates are held as immutable `ResourceArc` references, safe to share across processes and schedulers.

## Spec Conformance

Correctness is validated against the [Shopify/liquid-spec](https://github.com/Shopify/liquid-spec) test suite:

| Suite | Pass Rate | Notes |
|---|---|---|
| `basics` | 751/751 (100.0%) | Core language features |
| `liquid_ruby` | 1539/1539 (100.0%) | Ruby Liquid behavioral compatibility |
| `liquid_ruby_lax` | 102/102 (100.0%) | Lax/deprecated parsing modes |
| `shopify_production_recordings` | 2249/2254 (99.8%) | Real Shopify production templates |
| `shopify_theme_dawn` | 0/26 (0.0%) | Requires Shopify-specific tags |

**4641 of 4672 specs pass** (99.3%). The remaining 31 failures are:

- **5 in `shopify_production_recordings`**: require runtime drop callbacks (bidirectional Rust-to-Elixir calls for lazy object resolution). This is a planned v2 feature.
- **26 in `shopify_theme_dawn`**: require Shopify-proprietary tags (`schema`, `section`, `style`, `javascript`) and objects (`content_for_header`, `content_for_layout`) that are not part of the core Liquid specification.

All three core suites (`basics`, `liquid_ruby`, `liquid_ruby_lax`) pass at 100%.

## Performance

LiquidRs is a Rust NIF, so every call crosses the Erlang NIF boundary (~20-25 microseconds of fixed overhead). For trivial templates, this overhead dominates. For real-world templates with loops, filters, and partials, the Rust engine is significantly faster than Ruby Liquid:

| Template | Ruby Liquid | LiquidRs | Speedup |
|---|---|---|---|
| Nested for loops (10x10) | ~236 microseconds | ~36 microseconds | **6.5x** |
| For loop (100 iterations) | ~109 microseconds | ~28 microseconds | **3.9x** |
| Filter chains | ~5 microseconds | ~23 microseconds | NIF overhead dominates |
| Complex production template | ~900 microseconds | ~250 microseconds | **3.6x** |

The performance advantage increases with template complexity. Benchmarks are reproducible:

```bash
mix run test/bench.exs        # LiquidRs benchmarks
ruby test/bench_ruby.rb       # Ruby Liquid comparison
mix run test/bench_compare.exs # Side-by-side vs Solid (pure Elixir)
```

Benchmarks measured on Apple M-series silicon. The Ruby comparison uses `liquid` gem 5.11.0.

## Installation

Add `liquidrs` to your dependencies in `mix.exs`:

```elixir
def deps do
  [
    {:liquidrs, "~> 0.1.0"}
  ]
end
```

Requires a working Rust toolchain (1.75+). Install via [rustup](https://rustup.rs/) if needed.

## Usage

### Compile and render in one step

```elixir
{:ok, output} = LiquidRs.compile_and_render(
  "Hello {{ name | upcase }}!",
  %{"name" => "world"}
)
# => "Hello WORLD!"
```

### Separate compile and render (for template reuse)

```elixir
{:ok, template} = LiquidRs.compile("Hello {{ name }}!")
{:ok, output} = LiquidRs.render(template, %{"name" => "Alice"})
# => "Hello Alice!"
```

Compiled templates are immutable, reference-counted, and safe to share across processes. Store them in `persistent_term` or ETS for cross-process reuse.

### With partials (include/render tags)

```elixir
{:ok, template} = LiquidRs.compile("{% render 'header' %} Content")
{:ok, output} = LiquidRs.render_with_filesystem(
  template,
  %{"title" => "Home"},
  %{"header" => "<h1>{{ title }}</h1>"}
)
# => "<h1>Home</h1> Content"
```

### Error modes

```elixir
# Strict mode: undefined variables and syntax issues raise errors
{:ok, output} = LiquidRs.compile_and_render_strict(template, assigns)

# Lax mode: errors render inline as "Liquid error: ..."
{:ok, output} = LiquidRs.compile_and_render_lax(template, assigns)
```

## Architecture

```
source --> Lexer --> Parser --> AST --> Evaluator --> output
           (zero-copy  (recursive     (stack-based
            tokenizer)  descent)       renderer)
```

The Rust core (`native/liquid_nif/src/`) implements a four-stage pipeline:

- **Lexer** (`lexer.rs`): Two-stage tokenizer. Stage 1 segments the template into raw text, `{{ }}` objects, and `{% %}` tags using zero-copy borrows from the source string. Stage 2 tokenizes expression bodies into typed tokens.

- **Parser** (`parser.rs`): Recursive descent parser producing a typed AST. Handles Liquid's right-associative `and`/`or` operators, keywords-as-variables, and the `{% liquid %}` multi-statement tag.

- **AST** (`ast.rs`): Typed node tree with parse-time optimizations: precomputed blank-body flags, loop variable usage analysis, and `offset:continue` slot hashing for O(1) state lookups.

- **Evaluator** (`runtime/evaluator.rs`): Stack-based AST walker. Three-layer scope resolution (local, environment, static), interrupt-based `break`/`continue`, isolated `render` tag contexts, and Ruby-compatible type coercion.

Supporting modules:

- **Value** (`value.rs`): Tagged union matching Ruby Liquid's type system (`Nil`, `Bool`, `Int`, `BigInt`, `Float`, `String`, `Bytes`, `Array`, `Object`, `Range`, plus loop metadata). Implements `to_output`, `to_s`, `to_iterable`, `is_truthy`, `is_empty`, and `is_blank` with exact Ruby semantics.

- **Filters** (`runtime/filters.rs`): All 50+ Liquid filters, including Ruby-specific edge cases (`int | size` returns 8, `hash | first` returns first key+value, `default` falls through for `nil`/`false`/`""`/`[]`/`{}` but not `0`).

- **Context** (`runtime/context.rs`): Three-layer scope stack, `offset:continue` state, cycle registers, partial caching, and render-depth limiting (max 99 nested renders).

The Elixir NIF bridge (`lib.rs`) marshals Erlang terms to/from the Rust `Value` type and manages compiled template references via `ResourceArc`. All NIF calls spawn dedicated 8MB-stack threads to isolate Rust panics from the BEAM VM and prevent scheduler stack overflow on deep templates.

### Key design decisions

- **FxHash everywhere**: All internal hash maps use `rustc-hash` (FxHash) instead of SipHash. Template keys are short and non-adversarial, so the faster hash function is a measurable win.

- **Arc-wrapped collections**: `Value::Array` and `Value::Object` use `Arc<[Value]>` and `Arc<IndexMap>` respectively. This makes cloning cheap (reference count bump) while keeping parsed data immutable and shareable across `render` tag boundaries.

- **Parse-time analysis**: The parser precomputes blank-body flags (`BodyInfo`), loop variable usage (`LoopUsage`), and `offset:continue` slot hashes. This eliminates repeated runtime analysis that showed up in profiling as ~13% of render time.

- **Panic isolation**: Every NIF call spawns a dedicated thread. The `.join()` call catches any Rust panic, converting it to an Erlang error tuple instead of crashing the BEAM VM.

## Development

### Prerequisites

- Elixir 1.17+ / Erlang/OTP 27+
- Rust 1.75+ (via [rustup](https://rustup.rs/))
- Ruby 3.3+ (for spec conversion and Ruby Liquid comparison benchmarks)

### Getting started

```bash
git clone --recurse-submodules https://github.com/ivarvong/liquidrs.git
cd liquidrs
make setup
```

The `liquid-spec/` directory is a git submodule pointing to [Shopify/liquid-spec](https://github.com/Shopify/liquid-spec). The `make setup` command initializes it, converts the YAML specs to JSON, and compiles the project.

If you already cloned without `--recurse-submodules`:

```bash
git submodule update --init --recursive
ruby scripts/convert_specs.rb
```

### Building and testing

```bash
mix compile

# Elixir unit tests
mix test

# Full Shopify liquid-spec suite (4,672 specs)
mix run test/spec_runner.exs

# Rust unit tests (238 tests)
cd native/liquid_nif && cargo test --lib

# Benchmarks
mix run test/bench.exs
ruby test/bench_ruby.rb

# Lint
cd native/liquid_nif && cargo clippy --all-targets -- -D warnings
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for development guidelines.

## License

MIT. See [LICENSE](LICENSE).
