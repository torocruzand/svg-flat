# Copilot instructions

Follow [AGENTS.md](../AGENTS.md); it is the single source of truth for this
repository.

Key points:
- Zero dependencies, `#![forbid(unsafe_code)]`, no panics on untrusted SVG input.
- Priorities: security > efficiency > compatibility > speed.
- Bound every input-driven loop, allocation and recursion (see the
  "Resource limits" table in AGENTS.md).
- Add an adversarial test for every new loop, and an analytic pixel test for
  every rendering change.
