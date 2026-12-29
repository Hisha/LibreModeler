# ADR 0007 — Vision module placement (core::vision, no separate crate)

**Status:** Accepted (LM-012, 2026-12-29)
**Design sections:** 3.4, 5.1, 6, 10

## Context

LM-012 introduces the visual observation service: it grounds model
observations in references and generated render images (DESIGN.md 5.1, 6).
The DESIGN.md 3.4 example layout lists a `vision/` crate ("visual
inspection contracts") next to `core/`, `providers/` and `backends/`, but
the same section states "The exact crate split may change during
implementation. Preserve these responsibility boundaries" and "Avoid
splitting crates solely to match this example". ADR 0001 admits new
workspace members only when "responsibilities and dependencies diverge".

The observation service depends on: the provider contract
(`core::provider`, LM-011), render view/provenance types
(`core::backend`, LM-009), evidence validators and typed ids
(`core::evidence`, `core::id`), the cancellation token
(`core::backend`) and SHA-256 (`sha2`, already a core dependency). It
brings no new dependency profile: no HTTP, no wire formats, no process
launching — it is a service over the shared provider contract, exactly
the shape ADR 0006 anticipated ("the vision service (LM-012) depend[s] on
the contract, not on any adapter").

## Decision

- **The observation contract and service live in
  `crates/core/src/vision.rs`** (module `libremodeler_core::vision`):
  `ObservationRequest`/`ObservationImage`, `VisualObservation`,
  `ObservationReport` with per-image and provider provenance,
  `ObservationOutcome` (Observed / Inconclusive with reasons),
  `VisualObservationService`, the fixed response schema and the prompt
  contract.
- **No new workspace member.** The service's dependencies point toward
  shared domain contracts already in core (DESIGN.md 3.4: "Dependencies
  should point toward shared domain contracts"); there is no divergent
  dependency profile that would satisfy the ADR 0001 bar for a new crate.
  This follows the established precedent: the operations registry
  (`core::registry`), the run state machine (`core::run`) and project
  storage (`core::storage`) are core modules even though the DESIGN.md
  3.4 example lists separate directories for them.
- **Provider arrangement stays a caller choice.** The service holds an
  `Arc<dyn ProviderAdapter>`: whether the caller supplies the native
  multimodal planning provider or a separately configured vision provider
  (DESIGN.md 5.1: both arrangements "must support actual inspection of
  generated images during the task") is invisible to the contract. No
  provider-specific code exists in core; wire formats stay in adapters
  (DESIGN.md 5.2, ADR 0006).
- **A typed `ImageId`** (kind `"image"`) is added via the existing
  `core::id::typed_id!` macro: observations must reference supplied
  images by identifier (DESIGN.md 6.3), and typed ids are the repository
  convention for cross-references.

## Alternatives considered

- A separate `crates/vision` member matching the DESIGN.md 3.4 example:
  rejected. It would be a contract-only crate depending on core, with no
  divergent dependencies — the exact case "Avoid splitting crates solely
  to match this example" prohibits. If a future assignment gives vision
  a divergent profile (e.g. image decoding, GPU transport), the module can
  move out with no contract churn.
- Put the service in `crates/providers` alongside the adapter: rejected.
  Orchestration (LM-013) must depend on the observation contract without
  depending on an adapter crate (ADR 0006 decision, first bullet); the
  same reasoning that keeps the provider contract in core applies here.
- Return plain `Result<ObservationReport, ObservationError>`: rejected.
  The assignment requires inconclusive outcomes for missing, incompatible
  or insufficient images (DESIGN.md 10.2: "A required inconclusive check
  prevents an automatic pass"); an enum outcome keeps "evidence
  inconclusive" distinct from "exchange failed" and from "pass".

## Consequences

- `libremodeler-core` grows one module; `cargo fmt`, `clippy
  --workspace`, `test --workspace` and CI are unchanged.
- The observation contract is available to orchestration (LM-013) without
  new dependencies, mirroring the backend and provider contract splits.
- Image handling is deliberately decode-free: declared dimensions are
  metadata, checksums are verified, dimensions are never measured. If
  image decoding lands later, it belongs with the evidence/tooling layer,
  not in the observation contract (DESIGN.md 6.3: geometry measurements
  take precedence for dimensional claims).
- The module boundary is tested at the contract level: core unit tests
  with a mock adapter, and full-stack tests in `crates/providers` with
  the real adapter over a mock HTTP server.