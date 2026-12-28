# ADR 0002 — Toolchain, MSRV and dependency selection

**Status:** Accepted (LM-001, 2026-12-28)
**Design sections:** 3.3, 4, 14.3

## Context

LM-001 requires selecting a stable toolchain, recording the minimum supported
Rust version (MSRV), and recording dependency choices. DESIGN.md 3.3 requires
recording crate versions in the lockfile and reviewing licenses and platform
support. Linux-first development is permitted (DESIGN.md 4); Windows support
requires actual platform verification before it can be claimed.

## Decision

- **Toolchain:** stable Rust. `rust-toolchain.toml` selects the `stable`
  channel with the `rustfmt` and `clippy` components for rustup users.
  Locally verified with distro-packaged Rust/Cargo 1.93.1 on Ubuntu 26.04
  LTS (the distro toolchain ignores `rust-toolchain.toml`).
- **MSRV:** recorded as `rust-version = "1.93"` in the workspace manifest.
  This is the only toolchain verified so far; the floor will be revisited
  when older toolchains are actually tested.
- **Edition:** 2024 (current stable edition, consistent with the MSRV).
- **Dependencies:** zero external dependencies at bootstrap. This keeps the
  build reproducible and offline-capable. Future dependencies are added only
  when required, with license and platform review recorded in the lockfile
  and this ADR chain.
- **CI:** GitHub Actions on `ubuntu-latest` (`.github/workflows/ci.yml`)
  running fmt check, clippy with `-D warnings`, build and test. This is the
  Linux-first configuration; a Windows CI job is planned but unverified and
  is not claimed until it runs.
- **Windows:** documented as a target with verification pending. No Windows
  behavior is assumed or claimed by this assignment.

## Alternatives considered

- Pinning an exact toolchain version (e.g. `1.93.1`) in `rust-toolchain.toml`:
  rejected for now because the local distro toolchain is managed by the OS
  package manager and ignores the file; pinning would create drift between
  local and CI behavior without a release process to justify it. Revisit at
  release hardening.
- Adopting `serde`/`anyhow` or similar immediately: rejected; LM-001 has no
  serialization or error-handling needs beyond the standard library.

## Consequences

- `cargo build`, `cargo test`, `cargo fmt` and `cargo clippy` behavior is
  reproducible from a clean checkout with a stable toolchain and the two
  recorded components.
- The MSRV may be lower than 1.93 in practice, but nothing lower is claimed
  until tested.