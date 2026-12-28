# LM-004 — Progress

**Status** Complete (2026-12-28) — all requirements VERIFIED; see register and Verification below.

## Plan

1. Preflight: read assignment, DESIGN.md 3/7/8/14, `docs/contract-compatibility.md`, ADR 0001; inspect LM-002/LM-003 core APIs (`operations`, `capability`, `error`, `contracts`, `records`, `evidence`, `units`), fixtures and evidence conventions. Baseline: HEAD `3d4431b`, clean tree, 76/76 tests pass. **Done (2026-12-28).**
2. Placement decision: contract types (operation registry + adapter trait) live in `crates/core` (new `registry.rs`, `backend.rs`); the mock adapter and the shared backend contract-test harness live in a new workspace crate `crates/backends` (`libremodeler-backends`), which depends on core — so core never imports adapter code (DESIGN.md 3.4 lists `backends/` = "backend contracts and adapter integration"; ADR 0001 explicitly permits the crate split to evolve). Recorded in `docs/adr/0005-backends-crate.md`. **Done.**
3. Additive v1-compatible contract extensions (allowed by `docs/contract-compatibility.md` §4; optional fields are skipped when unset, so existing fixtures stay byte-identical):
   - `OperationRequest.version: Option<u32>` — pins the operation schema version (DESIGN.md 7.2 example request carries `"version": 1`). New `try_new` unchanged (version `None`); registry resolves `None` to the single registered version and requires an explicit version when several are registered.
   - `OperationResult.revision: Option<RevisionId>` — "resulting revision" per DESIGN.md 7.2.
   - `Measurement.synthetic: Option<bool>` — provenance label so mock measurements are explicitly marked synthetic (assignment scope boundary). **Done.**
4. Implement `crates/core/src/registry.rs`: `FieldKind`/`FieldSpec`/`InputSchema` (declarative typed input schema), `OperationEffect` (Read/MutatesScene/ProducesArtifact), `OperationDefinition` (contract_version, name, version, description, input schema, effects, idempotent), `OperationRegistry` (register with duplicate rejection, versioned resolve, argument validation rejecting unknown fields/invalid values with `arguments.<field>` paths, `standard()` built-in set: `scene.describe`, `mesh.create_cylinder`, `view.render`, `project.export`). Unit tests. **Done.**
5. Implement `crates/core/src/backend.rs`: `BackendAdapter` trait covering the DESIGN.md 8.1 checklist — lifecycle (`initialize`/`shutdown`/`state`), health, capabilities (descriptor + default `capabilities()`), `execute` (dual channel: `Err` = request rejected before execution; `Ok(Failed result)` = operation ran and failed), `inspect`, `render` (artifacts with provenance), `export` (conversion warnings), cancellation/timeout via `ExecutionContext` + `CancellationToken` (+ `execute_operation` dispatch helper enforcing registry validation and backend capability checks), cleanup via `shutdown`. Supporting types: `LifecycleState`, `HealthStatus`, `RenderRequest/RenderView/RenderArtifact`, `ExportRequest/ExportResult`, `InspectionReport/InspectedObject`. Add `BackendDescriptor::supports`. Unit tests with an in-test stub adapter. **Done.**
6. New fixtures for the new contract shapes (`operation_definition.json`, `render_artifact.json`, `inspection_report.json`, `export_result.json`) + round-trip coverage in `crates/core/tests/fixtures.rs`. **Done.**
7. New crate `crates/backends`:
   - `mock.rs` — deterministic in-memory `MockAdapter` (no engine names; backend_id `mock`): controlled success/failure (`fail_next_operation` script), cancellation (observes `ExecutionContext`), unsupported capabilities (`without_operation` builder), synthetic labeling on renders/measurements, stale-revision rejection, revision bumping only for `MutatesScene` operations, rejected operations never mutate scene state.
   - `extensions.rs` — namespaced extension definition data (`mock.widget_probe`), defined outside core.
   - `contract_tests.rs` — shared backend contract suite runnable against any `BackendAdapter`.
   - `tests/backend_contract.rs` (suite against the mock) + `tests/mock_adapter.rs` (mock-specific behaviour). **Done.**
8. Docs: `docs/adr/0005-backends-crate.md` (placement) and `docs/backend-adapter-contract.md` (contract summary, registry usage, extension mechanism, mock scope boundary: synthetic outputs only, no engine-compatibility claim). **Done.**
9. Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `python3 tools/verify_assignment_pack.py`; capture evidence under `assignments/LM-004/evidence/`; commit and push to `origin/main`; check CI; stop. **Done — see Verification.**

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| R001 | Requirements | Adapter lifecycle, health, capabilities, execute, inspect, render, export and cancellation contracts | Unit tests + shared contract suite | Trait covers all DESIGN.md 8.1 areas; lifecycle states validated; health reports; capabilities from descriptor; execute/inspect/render/export/cancellation defined with structured errors | `crates/core/src/backend.rs`: `BackendAdapter` (initialize/shutdown/state/health/capabilities/execute/inspect/render/export), `LifecycleState{Created,Ready,Closed}`, `HealthStatus`, `ExecutionContext` + `CancellationToken` (cancel → `Cancelled`, past deadline → `ResourceExhausted`), `RenderRequest/RenderView/RenderArtifact` (provenance: renderer, view, resolution, revision, synthetic flag), `ExportRequest/ExportResult` (conversion warnings), `InspectionReport/InspectedObject`; `execute_operation` dispatch helper; `BackendDescriptor::supports` | evidence/03-test.log (core 68 + contract suite pass) | VERIFIED |
| R002 | Requirements | Typed operation registry with versioned schemas, validation and capability checks | Unit tests | Definitions carry name+version, description, input schema, effects; unknown operations/fields rejected with structured errors; versioned resolution; capability check against backend descriptor | `crates/core/src/registry.rs`: `OperationDefinition`/`InputSchema`/`FieldSpec`/`FieldKind`/`OperationEffect`, `OperationRegistry::{new,register,get,versions,definitions,resolve,validate_request,validate_arguments,standard}`; unknown op → `InvalidField("operation")`; unknown field/missing required/type/range/enum → `InvalidField("arguments.<field>")`; unregistered pinned version → `UnsupportedVersion`; ambiguous unpinned version → `InvalidField("version")`; duplicate (name,version) rejected; `execute_operation` enforces `MissingCapability` when descriptor lacks the op | evidence/03-test.log (registry unit tests + contract suite pass) | VERIFIED |
| R003 | Requirements | Mock adapter for controlled success, failure, cancellation and unsupported capabilities | Mock integration tests | Mock produces deterministic success results; scripted failure; observes cancellation; can omit capabilities | `crates/backends/src/mock.rs`: `MockAdapter` (backend_id `mock`, in-memory scene, deterministic revision ids `rev-000000`…); `fail_next_operation` → `Ok(Failed result with BackendFailure)` and state unchanged; pre-cancelled token → `Cancelled`; past deadline → `ResourceExhausted`; `without_operation` → `MissingCapability`; all outputs labeled synthetic | evidence/03-test.log (mock_adapter.rs 7 tests + contract suite pass) | VERIFIED |
| R004 | Requirements | Rejected operations do not change accepted state; engine names kept out of core contracts | Integration tests + inspection | Every rejection path leaves scene state byte-identical; no engine names in new core code | All checks (context, lifecycle, registry validation, capability, stale revision, script) run before any mutation; contract suite compares `InspectionReport` before/after each rejection; new core files (`registry.rs`, `backend.rs`) contain no engine names (grep); pre-existing LM-002/LM-003 example strings in doc comments/tests/fixtures are illustrative data of accepted assignments and are left untouched (scope boundary) | evidence/03-test.log + grep (no engine names in new core files) | VERIFIED |
| R005 | Scope boundaries | Mock renders and measurements labeled synthetic; no Blender compatibility claim | Inspection + tests | `synthetic: true` on mock renders/measurements/reports; docs state the mock proves the abstraction only | `RenderArtifact.synthetic`, `InspectionReport.synthetic`, `ExportResult.synthetic`, `Measurement.synthetic=Some(true)` on all mock measurements; `docs/backend-adapter-contract.md` + module docs state the synthetic-only boundary and that a mock does not establish engine compatibility (DESIGN.md 8.3) | evidence/03-test.log (every_mock_output_is_labeled_synthetic) + docs | VERIFIED |
| A001 | Acceptance criteria | Shared backend contract tests run against the mock | Integration tests | One reusable suite exercises the full adapter contract and passes against `MockAdapter` | `crates/backends/src/contract_tests.rs::run_backend_contract_suite` (backend-agnostic, assumes standard ops + stl export); `crates/backends/tests/backend_contract.rs` runs it against a fresh `MockAdapter` | evidence/03-test.log (backend_contract.rs passes) | VERIFIED |
| A002 | Acceptance criteria | Tests for unknown operations, invalid inputs, missing capabilities and stale revision rejection | Integration tests | Each case produces the matching structured error and leaves state unchanged | Contract suite: unknown op → `InvalidInput`/field `operation`; negative radius, unknown field, missing required → `InvalidInput`; harness-local probe op not advertised → `MissingCapability`; stale `expected_revision` → `InvalidField("expected_revision")`; after each, `inspect()` report identical | evidence/03-test.log (contract suite + mock_adapter.rs) | VERIFIED |
| A003 | Acceptance criteria | Namespaced extensions can be described without core importing adapter code | Integration test + dependency inspection | Extension definition is data defined outside core; core stores/displays results via core types only; dependency direction backends → core | `crates/backends/src/extensions.rs::widget_probe_definition()` (`mock.widget_probe`); `MockAdapter::with_extension` registers definition + capability; test executes it via `execute_operation` and round-trips the result through core contract types (serde); `crates/core/Cargo.toml` has no dependency on the backends crate | evidence/03-test.log (namespaced_extension_runs_through_core_types_only) + Cargo.toml inspection | VERIFIED |
| D001 | Verification | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` pass | CLI | exit 0 each | fmt EXIT=0 (evidence/04-fmt.log); clippy EXIT=0 (evidence/05-clippy.log); test EXIT=0, 107 passed / 0 failed (evidence/03-test.log); build EXIT=0 (evidence/02-build.log); verify_assignment_pack EXIT=0 (evidence/00-verify-pack.log) | evidence/00–05 logs | VERIFIED |
| D002 | Deliverable | Evidence saved under `assignments/LM-004/evidence/` | Inspection | Logs, environment, hashes | 00-verify-pack.log, 01-environment.txt, 02-build.log, 03-test.log, 04-fmt.log, 05-clippy.log, 06-artifact-hashes.txt present (git-ignored per repo convention; commands + results recorded here and in the register) | evidence/ directory | VERIFIED |
| D003 | Deliverable | `assignment-progress.md` updated; work committed and pushed | Inspection | Updated file; commits on `main` pushed to `origin/main` (authorized); CI checked | Register statuses updated to VERIFIED; commit `1fdd8d5` created on `main` and pushed to `origin/main` (authorized); CI run `52354178620` passed on GitHub Actions ("Rust checks (Ubuntu)", 21s) | git log, `gh run view` | VERIFIED |

## Work completed

- **Core contracts** (`crates/core`): `backend.rs` (adapter trait, lifecycle,
  health, execution context, cancellation, render/export/inspection types,
  `execute_operation` dispatch helper), `registry.rs` (typed versioned
  operation registry with schema validation and the standard op set),
  additive v1-compatible fields on `operations.rs` (`version`, `revision`,
  `synthetic`), `BackendDescriptor::supports` in `capability.rs`, module
  wiring + re-exports in `lib.rs`.
- **Fixtures** (`fixtures/contracts/v1/`): `operation_definition.json`,
  `render_artifact.json`, `inspection_report.json`, `export_result.json`,
  `operation_result_with_revision.json` + round-trip coverage in
  `crates/core/tests/fixtures.rs`.
- **Backends crate** (`crates/backends`, new workspace member): `mock.rs`
  (deterministic in-memory `MockAdapter`), `extensions.rs` (namespaced
  `mock.widget_probe` definition data), `contract_tests.rs` (shared backend
  contract suite), `tests/backend_contract.rs`, `tests/mock_adapter.rs`.
- **Docs**: `docs/adr/0005-backends-crate.md`, `docs/backend-adapter-contract.md`.

## Verification

All commands run under `timeout --kill-after=5s` on 2026-12-28 (evidence in
`assignments/LM-004/evidence/`, git-ignored per repo convention; commands and
results recorded below and in the register):

| Command | Result |
|---|---|
| `python3 tools/verify_assignment_pack.py` | EXIT=0 — "Pack valid: 34 assignments, ordered dependencies and design checksum" |
| `cargo build --workspace` | EXIT=0 |
| `cargo test --workspace` | EXIT=0 — **107 passed, 0 failed** (core lib 68, core fixtures 9, core storage 13, cli 5, backends lib 4, backends contract 1, backends mock 7) |
| `cargo fmt --all -- --check` | EXIT=0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | EXIT=0 |

Test counts per target (from `evidence/03-test.log`):
`libremodeler_backends` lib 4, `backend_contract` 1, `mock_adapter` 7,
`libremodeler` main 0 + `cli` 5, `libremodeler_core` lib 68, `fixtures` 9,
`storage` 13.

CI evidence (GitHub Actions, after push): run `52354178620` on `main`
(commit `1fdd8d5`) — "Rust checks (Ubuntu)" job succeeded in 21s. CI emits the
same non-blocking `actions/checkout@v4` Node.js 20 deprecation annotation as
prior runs; tracked as infrastructure follow-up, not an LM-004 defect.

## Decisions and limitations

- **Placement**: registry + adapter trait in core (shared contracts); mock + contract harness in new `crates/backends` crate. Rationale: DESIGN.md 3.4 responsibility split, ADR 0001 permits evolution, and it makes "core does not import adapter code" a structural fact (backends depends on core, never the reverse).
- **Dual error channel for `execute`**: `Err(ContractError)` = request rejected before execution (validation, capability, lifecycle, cancellation, timeout); `Ok(OperationResult{status: Failed, error})` = the operation ran and failed. `inspect`/`render`/`export` report failures only as `Err`.
- **Contract changes are additive optional fields** (v1-compatible per `docs/contract-compatibility.md` §4): `OperationRequest.version`, `OperationResult.revision`, `Measurement.synthetic`. Existing fixtures remain byte-identical (unset optional fields are omitted).
- **Stale revision** is reported as `InvalidField("expected_revision", …)` (category `invalid_input`) because `ContractError` has no conflict category and adding one would require a version bump (§5).
- **Engine names**: new LM-004 core code contains none. Pre-existing `"blender"` strings in LM-002/LM-003 doc comments, tests and fixtures are illustrative example data of accepted assignments; sanitizing them would be out-of-scope churn on accepted artifacts (recorded here for reviewer visibility).
- **Preconditions** from DESIGN.md 7.2 are not modelled as structured data in M0: they are enforced by orchestration (LM-005 run state machine); definitions carry description/effects/idempotence and the input schema instead.

## Handoff

LM-004 is complete and closed: contract + registry in core, mock adapter and
shared contract suite in `crates/backends`, all requirements VERIFIED with
evidence. Dependency direction is one-way (`backends → core`); core carries no
engine names and no adapter code.

**Next eligible assignment:** LM-005 (CLI + run state machine), which is
expected to consume `execute_operation` for orchestration and the
`ExecutionContext` cancellation/deadline contract. Do not start it without an
explicit instruction.