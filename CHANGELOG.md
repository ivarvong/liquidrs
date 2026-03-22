# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/), and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Shopify Liquid-compatible template renderer in Rust, exposed to Elixir via Rustler NIF
- Four-stage pipeline: zero-copy lexer, recursive descent parser, typed AST with parse-time optimizations, stack-based evaluator
- Elixir NIF bridge with `compile/1`, `render/2`, `compile_and_render/2`, and filesystem variants
- Full support for all core Liquid tags: `if`, `unless`, `case`, `for`, `tablerow`, `assign`, `capture`, `increment`, `decrement`, `comment`, `raw`, `echo`, `liquid`, `render`, `include`, `cycle`, `ifchanged`
- All 50+ Liquid filters with Ruby-compatible edge case handling
- Strict and lax error modes with inline error rendering
- Filesystem support for `render`/`include` partials via map-based resolution
- 100% pass rate on `basics`, `liquid_ruby`, and `liquid_ruby_lax` spec suites (2392/2392)
- 99.8% pass rate on `shopify_production_recordings` spec suite (2249/2254)
- BigInt support for arbitrary-precision integers
- Binary data support for non-UTF-8 template output
- Frozen time support for deterministic `date` filter testing
- Panic isolation via dedicated threads for all NIF calls
- 238 Rust unit tests covering lexer, parser, value system, filters, and runtime context
- Architecture, compatibility, and performance documentation in `docs/`
- CI pipeline with clippy, Rust tests, Elixir tests, spec suite, and documentation build
