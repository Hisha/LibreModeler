# Backend adapter contract

**Implements:** LM-004 (DESIGN.md sections 3.4, 8.1, 8.3; ADR 0005).
**Code:** `crates/core/src/backend.rs` (contract), `crates/core/src/registry.rs`
(operation registry), `crates/backends` (mock adapter, shared contract suite,
extension definitions).
**Contract rules:** `docs/contract-compatibility.md`.

This document describes the shared backend adapter contract, the operation
registry and the namespaced extension mechanism. It is normative for LM-004
behavior. Real backend adapters (Blender first, DESIGN.md 8.2) are future
assignments; nothing here claims compatibility with any engine.

## 1. Placement and dependency direction

- The adapter **contract** (`BackendAdapter`, `ExecutionContext`,
  `HealthStatus`, result types) and the **operation registry**
  (`OperationRegistry`, `OperationDefinition`) are domain contracts and live
  in `libremodeler-core`.
- Adapter **implementations** live outside core — currently the deterministic
  `MockAdapter` in `libremodeler-backends`. The dependency direction is
  strictly one-way (`backends → core`); core never imports adapter code
  (DESIGN.md 8.1, ADR 0005).
- The contract carries no engine names. Backend-specific operations arrive as
  namespaced extension definitions (section 5).

## 2. Adapter lifecycle

An adapter moves through `LifecycleState`:

```text
Created ──initialize()──▶ Ready ──shutdown()──▶ Closed
```

- Requests against an adapter that is not `Ready` are rejected with a
  structured `ContractError` before any work is done.
- `initialize` is only valid from `Created`; `shutdown` only from `Ready`.
  Double transitions are rejected.
- `shutdown` releases resources (cleanup, DESIGN.md 8.1). The mock drops its
  in-memory scene.
- `health()` never fails; it reports `HealthStatus { healthy, detail }`
  reflecting the current state.

## 3. Capabilities and the descriptor

`BackendDescriptor` carries the backend identity (`backend_id`,
`display_name`, `backend_version`) and the list of `OperationCapability`
entries (operation name, contract version, description, idempotence).
`BackendAdapter::capabilities()` defaults to the descriptor's list.

`BackendDescriptor::supports(operation)` answers whether an operation is
advertised. Dispatch enforces this **before** the adapter executes:
a registered operation the backend does not advertise is rejected with
`ContractError::MissingCapability` (category `missing_capability`).

## 4. Execution and the dual error channel

`BackendAdapter::execute(request, context)` has two failure channels:

| Channel | Meaning | State effect |
|---|---|---|
| `Err(ContractError)` | rejected **before** execution (invalid input, missing capability, lifecycle violation, cancellation, timeout, stale revision) | none — rejected requests never change project state |
| `Ok(OperationResult { status: Failed, error, .. })` | the operation **ran** and failed | per operation semantics; no revision bump on failure |

`OperationResult` carries `operation`, `status`, `output`, the resulting
`revision` (optional, additive v1 field), `error`, `evidence` and
`measurements`.

### 4.1 Dispatch helper

`execute_operation(registry, adapter, request, context)` enforces, in order:

1. **Registry validation** — contract version, known operation, schema
   version, argument schema (unknown fields, wrong kinds, enum and range
   violations are rejected with field paths relative to `arguments`);
2. **Capability check** — the adapter's descriptor must advertise the
   operation, otherwise `MissingCapability`;
3. **`adapter.execute`** — lifecycle, cancellation, deadline, stale-revision
   and execution semantics.

Orchestration (LM-005) is expected to use this helper; adapters additionally
re-validate defensively.

### 4.2 Execution context

`ExecutionContext` carries:

- `expected_revision: Option<RevisionId>` — adapters that track their own
  current revision must reject a mismatch with
  `InvalidField("expected_revision")` so stale requests cannot mutate
  accepted state (DESIGN.md 7.2);
- `cancellation: CancellationToken` — clones share state; the caller cancels,
  the adapter observes via `ExecutionContext::check`, which returns
  `ContractError::Cancelled`;
- `deadline: Option<Instant>` — exceeding it is
  `ContractError::ResourceExhausted`.

Adapters must call `check()` before doing work.

## 5. Operation registry and versioned schemas

`OperationRegistry` maps operation names to versioned `OperationDefinition`
entries:

```text
OperationDefinition {
  contract_version, name, version, description,
  input: InputSchema { fields: Vec<FieldSpec> },
  effects: Vec<OperationEffect>,   // read | mutates_scene | produces_artifact
  idempotent: bool,
}
```

`FieldSpec` declares `name`, `kind` (bool / integer / number / string /
enum), `required`, `description`, optional `enum_values` and inclusive
`minimum` / `maximum` bounds.

Version selection (`resolve`):

- a request without a pinned `version` requires exactly one registered
  version; multiple versions force an explicit pin;
- an explicit `version` that is not registered is rejected with
  `UnsupportedVersion`.

`OperationRegistry::standard()` provides the LM-004 standard set:
`scene.describe`, `mesh.create_cylinder`, `view.render`, `project.export`.

Preconditions (e.g. "scene must be non-empty") are deliberately **not**
enforced by the registry; they belong to LM-005 orchestration.

## 6. Namespaced extensions

Backend-specific operations are described as plain `OperationDefinition`
**data** outside core. An adapter crate ships its definitions (e.g.
`crates/backends/src/extensions.rs::widget_probe_definition` for
`mock.widget_probe`), registers them into its own registry and executes them.
Core stores and displays their results through the generic contract types
without importing adapter code (DESIGN.md 8.1). The shared contract suite and
`mock_adapter.rs` demonstrate the mechanism end to end.

## 7. Inspect, render, export

- `inspect(context) -> InspectionReport` — object list with transforms,
  measurements and the current `revision_id`.
- `render(RenderRequest, context) -> RenderArtifact` — provenance includes
  view, pixel dimensions, `revision_id` and `renderer`.
- `export(ExportRequest, context) -> ExportResult` — path, format and
  `conversion_warnings`; unsupported formats are
  `MissingCapability`.

All three accept the same `ExecutionContext` rules as `execute`.

## 8. Scope boundary: synthetic outputs

The mock adapter (and any future mock) labels every render, export and
measurement **synthetic** (`synthetic: true`,
`Measurement.synthetic == Some(true)`). Mock outputs prove the adapter
*abstraction*; they establish **no compatibility** with any real modeling
engine (DESIGN.md 8.3). A mock render is not evidence of real geometry.

## 9. Verification

- `crates/backends/tests/backend_contract.rs` runs the shared contract suite
  (`contract_tests::run_backend_contract_suite`) against the mock; the suite
  is backend-agnostic and any future adapter must pass it.
- `crates/backends/tests/mock_adapter.rs` covers controlled success,
  scheduled failure, cancellation, deadlines, unsupported capabilities,
  stale-revision rejection, rejected-ops-don't-mutate, synthetic labeling
  and the extension mechanism.
- Contract shapes have normative fixtures in `fixtures/contracts/v1/`
  (`operation_definition.json`, `render_artifact.json`,
  `inspection_report.json`, `export_result.json`,
  `operation_result_with_revision.json`), round-tripped by
  `crates/core/tests/fixtures.rs`.