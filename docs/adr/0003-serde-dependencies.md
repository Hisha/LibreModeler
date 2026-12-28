# ADR 0003 — Serialization dependencies (serde)

**Status:** Accepted (LM-002, 2026-12-28)
**Design sections:** 3.3, 5, 7, 11

## Context

LM-002 requires versioned, serializable domain contracts: typed identifiers,
operation requests/results, capability descriptors, structured errors,
evidence references and ownership-bearing records must round-trip through a
stable wire format, with representative fixtures published under
`fixtures/contracts/v1/`. ADR 0002 recorded zero external dependencies at
bootstrap and permitted additions only when required, with license and
platform review.

## Decision

- Add **`serde`** (version `1`, `derive` feature) and **`serde_json`**
  (version `1`) to `[workspace.dependencies]` and consume them from
  `libremodeler-core`. These are the first external dependencies of the
  workspace.
- **License:** both crates are `MIT OR Apache-2.0`, permissive and consistent
  with the project's MIT license. Recorded in `Cargo.lock` as usual.
- **Wire format:** JSON. It is human-readable, diffable and fixture-friendly,
  which the representative-fixture requirement depends on. The canonical
  serialized form is enforced by round-trip tests against
  `fixtures/contracts/v1/`, compensating for JSON's lack of a required
  canonical ordering.
- **Validation strategy:** identifiers, operation names and numbers are
  validated eagerly (constructors, `try_from` during deserialization, and
  `validate()` for data that bypasses constructors). serde is used for
  structure, not as a validation framework; no additional validation crates
  are added.
- **MSRV/toolchain:** verified with the existing stable 1.93.1 toolchain; the
  crates support older Rust versions than the recorded MSRV, so no MSRV
  change is needed.

## Alternatives considered

- Binary formats (`bincode`, `postcard`): rejected. The fixtures and error
  documents must be human-auditable and diffable in reviews; binary
  interchange would hide contract changes.
- Hand-rolled serialization: rejected. High maintenance cost and error-prone
  for the number of contract shapes involved; `serde` is the ecosystem
  standard.
- `serde_yaml` / TOML interchange: rejected. JSON is the universal
  interchange format for external contracts and has first-class support in
  tooling and CI.
- A validation framework (e.g. `validator`): rejected for LM-002. The
  validation rules are small, structured-error-producing and already covered
  by unit tests; a framework would add a dependency without removing code.

## Consequences

- The workspace has two external dependencies; `Cargo.lock` records them and
  their transitive closure (`proc-macro2`, `quote`, `syn` via serde derive).
- Builds remain reproducible from a clean checkout; CI configuration is
  unchanged.
- Contract changes are governed by `docs/contract-compatibility.md`; fixture
  and documentation upkeep is part of every contract-changing assignment.