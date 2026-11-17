# CLAUDE.md

All project rules for AI agents live in [AGENTS.md](AGENTS.md). Read it
before making any change. In short:

- Priorities: **security > efficiency > compatibility > speed**.
- Zero dependencies, `#![forbid(unsafe_code)]`, no panics on any input.
- Every input-driven loop, allocation and recursion must be bounded.
- Definition of done: `cargo fmt --all -- --check`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test --all-targets`
  (debug and `--release`), `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps`.
- Never push, tag or publish unless a maintainer asks.
