## Summary

<!-- What does this change and why? -->

## Checklist

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test --all-targets` and `cargo test --release --all-targets`
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps`
- [ ] No new dependencies, no `unsafe`
- [ ] Every new input-driven loop, allocation or recursion is bounded and has a test in `tests/adversarial.rs`
- [ ] Rendering changes have analytic tests in `tests/render.rs`
- [ ] Golden images unchanged, or regenerated intentionally and verified visually (explain below)
- [ ] `CHANGELOG.md` updated under **Unreleased**

## Notes for reviewers

<!-- Security reasoning, spec references, screenshots. -->
