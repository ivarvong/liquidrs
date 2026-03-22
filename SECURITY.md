# Security Policy

## Scope

LiquidRs processes untrusted template strings and untrusted input data. Security-relevant concerns include:

- **Denial of service**: Deeply nested templates, infinite loops, or large range expansions could exhaust memory or CPU. LiquidRs mitigates this with render-depth limits (max 99 nested renders), render-node recursion limits, and memory-bounded output buffers.
- **Stack overflow**: Deep template nesting causes deep Rust recursion. LiquidRs spawns dedicated 8MB-stack threads for both parsing and rendering of deep templates to prevent BEAM scheduler stack overflow.
- **Information disclosure**: Templates can only access data explicitly passed via the assigns map. There is no filesystem access, network access, or environment variable access from within a template.

## Reporting a Vulnerability

If you discover a security vulnerability in LiquidRs, please report it responsibly:

1. **Do not** open a public GitHub issue for security vulnerabilities.
2. Email the maintainers directly with a description of the vulnerability, steps to reproduce, and any relevant template/input data.
3. Allow reasonable time for a fix before public disclosure.

## Supported Versions

| Version | Supported |
|---------|-----------|
| 0.1.x   | Yes       |
