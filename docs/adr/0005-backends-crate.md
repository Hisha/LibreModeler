# ADR 0005 — Backends crate placement

**Status:** Accepted (LM-004, 2026-12-28)
**Design sections:** 3.4, 8.1, 8.3

## Context

LM-004 introduces the backend adapter contract (lifecycle, health,
capabilities, execute, inspect, render, export, cancellation — DESIGN.md
8.1), a typed operation registry, and a deterministic mock adapter. The
adapter contract is a shared domain contract: orchestration (LM-005), the CLI
and every future backend depend on it, while adapter *implementations* are
backend-specific code. ADR 0001 deferred additional crates "until
responsibilities and dependencies diverge" and requires that "dependencies
should point toward shared domain contracts, and core code must not depend on
a UI or Blender implementation" (DESIGN.md 3.4).

## Decision

- Add a third workspace member, `crates/backends` (package
  `libremodeler-backends`), holding backend *implementations* and backend
  test tooling:
  - `mock.rs` — the deterministic in-memory `MockAdapter`;
  - `extensions.rs` — namespaced extension operation definitions shipped as
    plain data;
  - `contract_tests.rs` — the shared backend contract suite every adapter
    must pass.
- The adapter **contract** (`backend.rs`: `BackendAdapter`,
  `ExecutionContext`, result types, `execute_operation` dispatch helper) and
  the **operation registry** (`registry.rs`: definitions, schemas,
  validation) live in `libremodeler-core`. They are domain contracts, not
  adapter code.
- Dependency direction is strictly one-way: `libremodeler-backends` depends
  on `libremodeler-core`, never the reverse. Core never imports adapter
  code (DESIGN.md 8.1: "The core must be able to store and display their
  results without importing engine-specific code").
- The mock is labeled synthetic everywhere (renders, exports,
  measurements) and establishes no compatibility with any real modeling
  engine (DESIGN.md 8.3).

## Alternatives considered

- Put the contract trait in `crates/backends` (matching the DESIGN.md 3.4
  example's "backend contracts and adapter integration" label): rejected.
  Orchestration and the CLI would then depend on an implementation crate to
  see the contract, and the contract would not be available to core storage
  or registry code that already references backend results. The 3.4 example
  explicitly allows the split to change while preserving responsibility
  boundaries; the boundary that matters is "contracts in core,
  implementations outside".
- Put the mock adapter inside `libremodeler-core`: rejected. Core would
  carry backend-specific behavior and test scaffolding, and the one-way
  dependency rule would have nothing to protect.
- A separate crate per backend from the start: rejected. There is exactly one
  implementation (the mock); crates are added when responsibilities diverge
  (ADR 0001).

## Consequences

- Future real adapters (Blender first, DESIGN.md 8.2) become new members of
  `libremodeler-backends` or sibling crates depending on core, passing the
  same shared contract suite.
- Extension operations are describable as data outside core, satisfying the
  namespaced-extension requirement without core changes.
- The workspace grows one member; build and test commands are unchanged
  (`--workspace`).