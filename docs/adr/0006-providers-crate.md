# ADR 0006 — Providers crate placement and HTTP transport

**Status:** Accepted (LM-011, 2026-12-28)
**Design sections:** 3.3, 3.4, 5.2, 13.3

## Context

LM-011 introduces the model-provider layer: a provider contract
(requests, responses, capability descriptors, structured failures —
DESIGN.md 5.2) and a configurable local OpenAI-compatible endpoint
adapter. The DESIGN.md 3.4 example layout lists `providers/` separately
from `backends/` and the core crates, and ADR 0001 allows new workspace
members when "responsibilities and dependencies diverge". The adapter
needs an HTTP client; ADR 0002 admits external dependencies only with
license and platform review recorded. The scope boundary for LM-011 is
local transport only ("No dependency on Qwen4 or any hosted service");
DESIGN.md 13.3 defers authenticated remote transport to explicitly
configured workers.

## Decision

- **Provider contract stays in core.** `crates/core/src/provider.rs`
  holds `ProviderAdapter`, request/response types, capability states,
  failure kinds and probe types — the same split as the backend
  contract (ADR 0005). Orchestration (LM-013) and the vision service
  (LM-012) depend on the contract, never on an adapter crate.
- **Add `crates/providers`** (package `libremodeler-providers`) holding
  the OpenAI-compatible adapter implementation: configuration and secret
  handling, chat-completions wire format, HTTP transport, capability
  probing. Dependency direction is strictly one-way
  (`providers → core`). The crate's dependency profile diverges from
  core and backends (synchronous HTTP transport vs. pure data and
  Blender process launching), satisfying the ADR 0001 bar; the DESIGN.md
  3.4 example lists providers separately.
- **HTTP transport: `ureq` 3.6, synchronous, `default-features = false`
  with the `json` feature.** Synchronous matches the existing blocking
  architecture (CLI, run state machine) and avoids an async runtime
  (DESIGN.md 3.3 records no required async runtime). The default TLS
  features are excluded deliberately: LM-011 is local transport, and
  `https://` base URLs are rejected at configuration validation with a
  structured error rather than silently unsupported. Authenticated
  remote transport is DESIGN.md 13.3 worker territory (a later
  assignment) and will re-open the TLS decision then.
- **Image encoding: `base64` 0.23** for `data:` URL payloads — the same
  version ureq itself depends on, so no new tree weight.
- **License review (DESIGN.md 3.3, ADR 0002):** `ureq` and its direct
  dependency set are MIT/Apache-2.0; `base64` is Apache-2.0/MIT. All are
  pure-Rust-compatible with no C build requirements under the chosen
  feature set (the default rustls/aws-lc path is excluded), so Linux and
  Windows builds are unaffected. Versions recorded in `Cargo.lock`.
- **Cancellation reuses `core::backend::CancellationToken`** rather than
  introducing a second token type: one cancellation primitive for
  backends and providers keeps orchestration uniform (DESIGN.md 3.5).

## Alternatives considered

- Put the adapter inside `libremodeler-core`: rejected. Core would carry
  HTTP transport and wire-format code, violating "Keep provider-specific
  wire formats in adapters" (DESIGN.md 5.2) and the one-way dependency
  rule the ADR 0001/0005 chain protects.
- Put the contract in `crates/providers` alongside the adapter:
  rejected, for the same reason the backend contract lives in core
  (ADR 0005): LM-012/LM-013 would depend on an implementation crate to
  see the contract.
- `reqwest` with an async runtime: rejected. It would pull tokio (or
  similar) and futures machinery into a synchronous codebase for one
  blocking call per exchange; ureq's blocking agent fits the existing
  CLI/run-state-machine architecture without a runtime.
- Enabling ureq's default TLS features now: rejected. LM-011 is local
  transport; shipping TLS support without a use case or verification
  would widen the attack surface and the dependency tree (aws-lc C
  builds) for no acceptance criterion. Revisit with DESIGN.md 13.3
  remote workers.
- A `providers/` directory outside the workspace as a separate package
  set: rejected — one workspace member keeps `cargo test --workspace`
  and CI unchanged.

## Consequences

- The workspace grows one member; `cargo fmt`, `clippy --workspace`,
  `test --workspace` and CI are unchanged.
- Future provider protocols (or the same protocol over TLS for remote
  workers) become new modules or sibling crates depending on core,
  passing the same contract.
- The `https://` rejection is visible, structured and tested; when
  remote transport lands, the change is localized to configuration
  validation and the transport module.
- Cancellation semantics are shared with backends: one token type, one
  documented limitation (an in-flight connection may outlive the
  cancellation until the total timeout bounds it — DESIGN.md 13.3
  "Report processes that could not be stopped").