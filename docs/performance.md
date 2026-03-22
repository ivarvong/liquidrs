# Performance

LiquidRs is a Rust NIF, which means every call crosses the Erlang NIF boundary. This document explains the performance characteristics, measurement methodology, and known tradeoffs.

## NIF overhead

Every LiquidRs call involves:
1. Spawning a dedicated thread (for panic isolation and large stack)
2. Marshaling Erlang terms to Rust `Value` types
3. Running the Rust engine
4. Marshaling the output back to an Erlang binary
5. Thread join

This fixed overhead is approximately **20-25 microseconds** per call on Apple M-series silicon. For trivial templates (plain text, single variable), this overhead dominates the total time. For templates with loops, filters, and partials, the Rust engine's render time exceeds the overhead and the speedup becomes significant.

## Benchmarks vs Ruby Liquid

Measured on Apple M-series, comparing LiquidRs render-only time (pre-compiled template) against Ruby Liquid 5.11.0 render-only time:

| Template | Ruby Liquid | LiquidRs | Notes |
|---|---|---|---|
| Nested for (10x10) | ~236 us | ~36 us | 6.5x faster |
| For loop (100) | ~109 us | ~28 us | 3.9x faster |
| Complex filters (sort 100 ints) | ~42 us | ~27 us | 1.6x faster |
| 10 assigns | ~8 us | ~24 us | NIF overhead dominates |
| Filter chain | ~5 us | ~23 us | NIF overhead dominates |
| Plain text | ~2 us | ~26 us | NIF overhead dominates |

The crossover point is roughly at templates that take Ruby more than ~30 microseconds to render. Below that, the NIF overhead makes LiquidRs slower than Ruby for render-only workloads.

For compile+render workloads (parsing included), LiquidRs is competitive even for simpler templates because Ruby's parser is relatively slow.

## When to use LiquidRs

LiquidRs is a good fit when:
- Templates are complex (loops, nested partials, many filters)
- Templates are compiled once and rendered many times (the NIF overhead is amortized)
- You are already running on the BEAM and want to avoid a Ruby sidecar
- You need to render Liquid templates in an Elixir/Phoenix application

LiquidRs may not be the best fit when:
- Templates are trivial and render latency under 25 microseconds matters
- You need Shopify-proprietary tags and objects

## Reproducing benchmarks

```bash
# LiquidRs throughput benchmarks
mix run test/bench.exs

# Ruby Liquid comparison (same templates)
ruby test/bench_ruby.rb

# LiquidRs vs Solid (pure Elixir Liquid) comparison
mix run test/bench_compare.exs

# Rust-level microbenchmarks (Criterion, no NIF overhead)
cd native/liquid_nif && cargo bench
```

The Criterion benchmarks in `native/liquid_nif/benches/render.rs` measure render-only performance without NIF marshaling overhead, useful for profiling the Rust engine in isolation.

## Profiling

A standalone profiling binary is provided for macOS profiling tools:

```bash
cd native/liquid_nif
cargo build --release --bin profile
samply record ./target/release/profile
```

This runs the engine in a tight loop without NIF overhead, making it easy to identify hot spots with `samply`, `Instruments`, or `sample`.

## Key optimizations

Performance-sensitive design choices in the implementation:

- **FxHash for all internal maps**: ~15% faster than SipHash for short template keys.
- **Parse-time analysis**: Blank-body detection, loop variable usage, and `offset:continue` slot hashing are computed once at parse time, not per-render.
- **Arc-wrapped collections**: Array and object values use `Arc` for cheap cloning (refcount bump instead of deep copy).
- **Index-based scope updates**: For-loop variable assignment uses indexed access when possible, avoiding hash lookups on every iteration.
- **Append-to-buffer output**: The evaluator writes directly to a `Vec<u8>` output buffer using `extend_from_slice`, avoiding intermediate string allocations.
- **SmallVec for scope stacks**: The scope stack, environment stack, and interrupt stack use `SmallVec` to avoid heap allocation for typical nesting depths.
