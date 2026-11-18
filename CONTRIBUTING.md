# Contributing to svg-flat

Thanks for your interest! This project parses untrusted input, so the bar
for robustness is high, but the workflow is simple.

## Ground rules

1. Read [AGENTS.md](AGENTS.md): it contains the project rules (they apply
   to humans too) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
2. Priorities: **security > efficiency > compatibility > speed**.
3. No new dependencies and no `unsafe`. These are hard constraints.
4. By contributing you agree that your work is dual-licensed under
   MIT OR Apache-2.0, like the rest of the project, and you agree to follow
   the [Code of Conduct](CODE_OF_CONDUCT.md).

## Getting started

```sh
git clone https://github.com/torocruzand/svg-flat
cd svg-flat
cargo test            # rust-toolchain.toml selects Rust 1.100 automatically
```

## Before opening a pull request

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo test --release --all-targets
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
(cd fuzz && cargo run --release -- 100000)   # if you touched parsing or rendering
```

Checklist:

- [ ] Tests for new behaviour: analytic pixel tests for rendering, unit
      tests for parsing.
- [ ] A hostile-input test in `tests/adversarial.rs` for every new loop,
      allocation or recursion that input can drive.
- [ ] `CHANGELOG.md` updated under **Unreleased**.
- [ ] README feature table updated if user-visible.
- [ ] Golden images regenerated (`UPDATE_GOLDEN=1 cargo test --test golden`)
      **only** for intentional, visually verified rendering changes, and
      called out in the PR description.

## Reporting bugs

- **Security issues** (crash, hang, memory blow-up, or anything reachable
  from an SVG file): **do not open a public issue.** Follow
  [SECURITY.md](SECURITY.md).
- **Rendering bugs**: open an issue with a minimal SVG, the output size,
  what you expected (a browser screenshot helps) and what you got.

## Commit style

Small, focused commits with imperative subjects ("Add marker support",
"Bound dash count"). Reference issues with `Fixes #123` where relevant.
