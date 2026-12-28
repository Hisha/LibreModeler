# ADR 0001 — Rust workspace layout and crate boundaries

**Status:** Accepted (LM-001, 2026-12-28)
**Design sections:** 2, 3.1, 3.4, 14

## Context

LM-001 requires a minimal Rust workspace with a shared core library and a CLI
binary. DESIGN.md section 3.4 suggests a larger crate split (orchestration,
providers, vision, operations, backends, project-store, cli, tui, gui) but
explicitly states that crates must not be split solely to match the example,
and that dependencies should point toward shared domain contracts.

## Decision

- Create a virtual workspace manifest at the repository root with two members:
  - `crates/core` — package `libremodeler-core`, a library owning shared
    domain types and application services used by every interface and adapter.
  - `crates/cli` — package `libremodeler-cli`, a thin command-line entry point
    producing the `libremodeler` binary.
- Core code must not depend on UI or Blender implementation code; CLI logic
  stays minimal until the CLI contract is implemented (LM-005).
- No external dependencies at bootstrap; the workspace builds offline and the
  lockfile is trivial (see ADR 0002).
- Introduce additional crates only when responsibilities and dependencies
  diverge, preserving the boundaries in DESIGN.md 3.4.

## Consequences

- A clean checkout builds with a single toolchain and no network access.
- Later assignments add crates without reorganizing existing code.
- The two-crate split is deliberately smaller than the suggested layout; this
  is a recorded deviation from the example, consistent with its guidance.