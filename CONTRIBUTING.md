# Contributing to LiquidRs

Thank you for considering contributing to LiquidRs. This document explains how to set up a development environment, run tests, and submit changes.

## Development Setup

### Prerequisites

- **Elixir** 1.17+ with Erlang/OTP 27+
- **Rust** 1.75+ (install via [rustup](https://rustup.rs/))
- **Ruby** 3.3+ (for spec conversion and Ruby Liquid comparison)

All three can be managed with [asdf](https://asdf-vm.com/) -- see `.tool-versions`.

### Building

```bash
git clone --recurse-submodules https://github.com/ivarvong/liquidrs.git
cd liquidrs
make setup
```

This initializes the `liquid-spec` submodule, converts YAML specs to JSON, fetches Elixir dependencies, and compiles the project.

If you already cloned without `--recurse-submodules`:

```bash
git submodule update --init --recursive
ruby scripts/convert_specs.rb
mix deps.get
mix compile
```

The first compile triggers a full Rust release build via Rustler, which takes a few minutes. Subsequent compiles only rebuild changed Rust files.

### Running Tests

```bash
# Elixir unit tests
mix test

# Full Shopify liquid-spec suite (4,672 specs)
mix run test/spec_runner.exs

# Rust unit tests (238 tests)
cd native/liquid_nif && cargo test --lib

# Rust lint
cd native/liquid_nif && cargo clippy --all-targets -- -D warnings

# Or run all checks at once
make lint
```

### Regenerating spec JSON

If the `liquid-spec` submodule is updated (new specs or changes), regenerate the JSON:

```bash
ruby scripts/convert_specs.rb
```

This converts the YAML specs in `liquid-spec/specs/` to JSON in `specs_json/`. The JSON files are committed to the repository so contributors don't need Ruby just to run the spec suite.

## Making Changes

### Ground Rules

1. **No regressions.** After every change, run `mix test` and `mix run test/spec_runner.exs`. The current pass counts are a floor -- your change must not reduce them.

2. **Match Ruby Liquid exactly.** When in doubt about behavior, test against Ruby:
   ```bash
   ruby -e 'require "liquid"; puts Liquid::Template.parse("...").render({...}).inspect'
   ```

3. **Read the implementer docs.** The `liquid-spec/docs/implementers/` directory has critical guidance for every major subsystem. Read them before working on a feature.

4. **Performance matters.** We maintain significant performance advantages over Ruby Liquid for complex templates. Run `mix run test/bench.exs` after significant changes to check for regressions.

5. **Zero warnings.** Keep Rust, Elixir, and build output warning-free.

### Code Style

- **Rust**: `snake_case` for variables/functions, `PascalCase` for types. Run `cargo fmt` and `cargo clippy --all-targets -- -D warnings` before submitting.
- **Elixir**: Follow standard Elixir conventions. Run `mix format` before submitting.
- Prefer explicit error handling over panics.
- All NIF entry points use dirty schedulers and thread spawning to prevent BEAM crashes.

### Project Structure

```
lib/liquidrs.ex                  Elixir NIF module (public API)
native/liquid_nif/src/
  lib.rs                         NIF entry points, Erlang term <-> Rust Value conversion
  lexer.rs                       Two-stage tokenizer
  parser.rs                      Recursive descent parser -> AST
  ast.rs                         Node types, parse-time optimizations
  value.rs                       Value enum, type coercion, Ruby-compatible output
  error.rs                       Error types
  fastmap.rs                     FxHash collection type aliases
  runtime/
    context.rs                   Scope stack, variable resolution, FileSystem trait
    evaluator.rs                 AST walker / renderer
    filters.rs                   All 50+ filter implementations
    interrupts.rs                Break/continue mechanism
test/
  liquidrs_test.exs              Unit tests
  spec_runner.exs                Full liquid-spec suite runner
  bench.exs                      Performance benchmarks
specs_json/                      Converted JSON specs (generated from liquid-spec YAML)
liquid-spec/                     Shopify/liquid-spec submodule (test oracle)
docs/                            Architecture and design documentation
```

### Submitting a Pull Request

1. Fork the repository and create a branch from `main`.
2. Make your changes.
3. Ensure all tests pass: `mix test` and `mix run test/spec_runner.exs`.
4. Ensure Rust tests pass: `cd native/liquid_nif && cargo test --lib`.
5. Ensure formatting is clean: `mix format` and `cargo fmt`.
6. Ensure no lint warnings: `cargo clippy --all-targets -- -D warnings`.
7. Write a clear PR description explaining *what* changed and *why*.
8. Submit the PR.

## Reporting Issues

When reporting a bug, please include:

- The Liquid template that produces incorrect output
- The assigns (input data) used
- The expected output (ideally verified against Ruby Liquid)
- The actual output from LiquidRs
- Your Elixir, Erlang, and Rust versions

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](LICENSE).
