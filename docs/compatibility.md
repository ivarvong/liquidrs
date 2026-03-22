# Spec Conformance

LiquidRs validates correctness against the [Shopify/liquid-spec](https://github.com/Shopify/liquid-spec) test suite -- the same suite Shopify uses to verify Ruby Liquid itself.

## Current results

| Suite | Pass | Total | Rate | Status |
|---|---|---|---|---|
| `basics` | 751 | 751 | 100.0% | Complete |
| `liquid_ruby` | 1539 | 1539 | 100.0% | Complete |
| `liquid_ruby_lax` | 102 | 102 | 100.0% | Complete |
| `shopify_production_recordings` | 2249 | 2254 | 99.8% | 5 remaining |
| `shopify_theme_dawn` | 0 | 26 | 0.0% | Not targeted |
| **Total** | **4641** | **4672** | **99.3%** | |

## What passes

The three core suites (`basics`, `liquid_ruby`, `liquid_ruby_lax`) pass at 100%. These cover:

- All Liquid tags: `if`, `unless`, `case`, `for`, `tablerow`, `assign`, `capture`, `increment`, `decrement`, `comment`, `raw`, `echo`, `liquid`, `render`, `include`, `cycle`, `ifchanged`
- All 50+ filters with Ruby-compatible edge cases
- Strict and lax error modes
- Template compilation, rendering, and filesystem-based partial resolution
- Ruby type quirks: `int.size == 8`, `hash.first` returns key+value, right-associative `and`/`or`, `to_s` inspect format, and many more
- Whitespace control (`{{- -}}`, `{%- -%}`)
- For-loop features: `limit`, `offset`, `offset:continue`, `reversed`, `forloop` metadata, `parentloop` chaining
- Tablerow HTML generation with column/row tracking
- `render` tag scope isolation vs `include` tag scope sharing
- Interrupt (break/continue) containment across tag boundaries

## What does not pass

### shopify_production_recordings (5 failures)

These specs require **runtime drop callbacks** -- a protocol where the Rust engine calls back into Elixir to lazily resolve object properties. This is needed for specs that use `instantiate:ClassName`-like patterns where the environment contains objects with computed properties.

This is a planned v2 feature requiring bidirectional Rust-to-Elixir calls via dirty schedulers or a callback protocol.

### shopify_theme_dawn (26 failures)

These specs require **Shopify-proprietary tags and objects** that are not part of the core Liquid specification:

- Tags: `schema`, `section`, `style`, `javascript`
- Objects: `content_for_header`, `content_for_layout`, `section.settings`, and Shopify theme-specific globals

These are intentionally out of scope for a core Liquid implementation. They could be supported via a custom tag/filter registration API in a future version.

## How to run the suite

```bash
mix run test/spec_runner.exs
```

The spec runner loads JSON-converted specs from `specs_json/`, runs each spec through the LiquidRs engine, and compares output against the expected result. Failures are written to `/tmp/liquid_failures.tsv` for investigation.

## Verifying against Ruby

Ruby 3.3 and the `liquid` gem are available for behavioral verification:

```bash
ruby -e 'require "liquid"; puts Liquid::Template.parse("{{ x | upcase }}").render("x" => "hello")'
```

The spec suite was generated from Ruby Liquid's actual output, so Ruby is the ground truth for any behavioral question.
