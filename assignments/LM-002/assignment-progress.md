# LM-002 — Progress

**Status** Complete

## Plan

1. Inspect LM-001 results and existing workspace (done: LM-001 complete and committed `6952ab2`; MIT license committed `40373a0` per user authorization 2026-12-28; branch renamed `master` → `main` and pushed to `origin/main`).
2. Add serialization dependencies to the workspace (`serde` with derive, `serde_json`) — first external dependencies, justified by the versioned-contract requirement; recorded in ADR 0003. **Done.**
3. Implement shared contract types in `crates/core`:
   - `error.rs` — structured `ContractError` with DESIGN.md 11.4 categories. **Done.**
   - `id.rs` — typed, validated newtype IDs (project, run, revision, object, reference, action, artifact). **Done.**
   - `units.rs` — meters, right-handed Z-up convention, `Vector3`/`Transform` with finite-value validation, unit/axis conversion helpers. **Done.**
   - `operations.rs` — typed `OperationRequest`/`OperationResult`, `OperationName`, `OperationStatus`, `Measurement`. **Done.**
   - `capability.rs` — `OperationCapability`, `BackendDescriptor`. **Done.**
   - `evidence.rs` — `EvidenceKind`, `EvidenceRef` with safe relative-path and checksum validation. **Done.**
   - `records.rs` — ownership-bearing records (manifest, revision, run, scene object, reference, action, artifact). **Done.**
4. Version contracts via a single `CONTRACT_VERSION` constant; reject unsupported versions with structured errors. Published 13 representative JSON fixtures under `fixtures/contracts/v1/` and round-trip them in `crates/core/tests/fixtures.rs`. Compatibility rules documented in `docs/contract-compatibility.md`. **Done.**
5. Added targeted tests: round-trips, invalid IDs, non-finite numbers, unsupported versions, invalid operation arguments, unit conversion, coordinate conventions/handedness. **Done.**
6. Ran fmt/clippy/build/test; saved evidence under `assignments/LM-002/evidence/`; updated this file; committed. **Done.**

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| R001 | Requirements | Model project, run, revision, object, reference, action and artifact IDs with explicit ownership and serialization | Unit tests + round-trip | 7 typed ID kinds, validated, serialized; ownership recorded in record types | 7 newtype IDs via `typed_id!` macro (kind labels, ≤128 chars, no whitespace/control chars), validated on construction and deserialization; ownership via typed owner fields (Revision/Run/SceneObject/Reference/Action → project_id; Action → run_id; Artifact → revision_id); all round-trip as JSON | `03-test.log` (id.rs, records.rs tests; fixtures.rs `project_record_fixtures_round_trip`) | VERIFIED |
| R002 | Requirements | Units in meters, right-handed Z-up coordinates, transforms, validation of finite numeric values | Unit tests | Conversion + convention tests; non-finite values rejected with structured errors | `MILLIMETERS_PER_METER`, `Axis::Z`/`Handedness::Right` constants, mm↔m and deg↔rad conversions, `Vector3` z-up↔y-up (length- and handedness-preserving, invertible), `Transform` (positive scale); all constructors/validate reject non-finite with `NonFiniteNumber`; JSON cannot express non-finite (`1e400`/NaN parse errors) | `03-test.log` (units.rs tests, 8 tests) | VERIFIED |
| R003 | Requirements | Typed operation requests/results, capability descriptors, structured errors, evidence references | Unit tests + round-trip | All four contract groups defined, validated, serialized | `OperationRequest`/`OperationResult` (+`OperationName`, `OperationStatus`, `Measurement`), `OperationCapability`/`BackendDescriptor`, `ContractError` (9 variants, tagged `category`, DESIGN.md 11.4 categories), `EvidenceRef`/`EvidenceKind` (relative-path + sha256 validation); all serialize/deserialize and round-trip | `03-test.log` (operations.rs, capability.rs, error.rs, evidence.rs tests; fixtures.rs) | VERIFIED |
| R004 | Requirements | Version persisted and external contracts; publish representative fixtures; document compatibility rules | Inspection + fixture round-trip tests | CONTRACT_VERSION enforced; fixtures under fixtures/contracts/v1/; docs/contract-compatibility.md | `CONTRACT_VERSION = 1` in `contracts.rs`; every versioned record/request/capability carries `contract_version` and rejects others with `UnsupportedVersion`; 13 fixtures under `fixtures/contracts/v1/` round-trip byte-exactly in tests; `docs/contract-compatibility.md` documents wire format, change classes and bump procedure; ADR 0003 records dependencies | `03-test.log` (fixtures.rs), `06-artifact-hashes.txt`, docs | VERIFIED |
| R005 | Scope boundaries | No engine-specific types in core | Inspection | No Blender/engine-specific types or dependencies | `crates/core/Cargo.toml` depends only on serde/serde_json; "blender" appears only as test-fixture string tokens and doc comments; no bpy/engine imports | grep of `crates/core/src/`, manifests | VERIFIED |
| A001 | Acceptance criteria | Round-trip representative contracts through serialization | Fixture tests | Every fixture deserializes, validates, re-serializes to an equal contract | All 13 fixtures deserialize, pass `validate()`, and re-serialize to a JSON value equal to the fixture; 8 integration tests pass | `03-test.log` (`tests/fixtures.rs`: 8 passed) | VERIFIED |
| A002 | Acceptance criteria | Reject invalid IDs, non-finite numbers, unsupported versions and invalid operation arguments with structured errors | Unit tests | Each case yields the matching structured error variant | Invalid IDs (empty/whitespace/control/over-length, incl. via deserialization) → `InvalidId`; non-finite (constructors, bypassed literals, JSON parse) → `NonFiniteNumber`/parse errors; version ≠ 1 on records and requests → `UnsupportedVersion`; non-object operation arguments → `InvalidField{arguments}`; result status/error consistency enforced | `03-test.log` (unit + `fixtures.rs` rejection tests) | VERIFIED |
| A003 | Acceptance criteria | Tests cover unit conversion and coordinate conventions | Unit tests | mm↔m, degrees↔radians, Z-up→Y-up handedness-preserving conversion tested | `units.rs`: conversion round-trips, canonical Z-up/right-handed basis check (`ex × ey = ez`), axis-conversion exactness/invertibility/length-preservation/handedness-preservation; re-checked at integration level in `fixtures.rs` | `03-test.log` | VERIFIED |
| D001 | Verification | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` pass | CLI | exit 0 each | fmt exit 0; clippy exit 0 (no warnings); test exit 0 — 55 tests pass (42 core unit + 5 CLI + 8 fixture integration) | `02-build.log`, `03-test.log`, `04-fmt.log`, `05-clippy.log` | VERIFIED |
| D002 | Deliverable | Evidence saved under `assignments/LM-002/evidence/` | Inspection | Logs, environment, hashes | 00-verify-pack.log, 01-environment.txt, 02-build.log, 03-test.log, 04-fmt.log, 05-clippy.log, 06-artifact-hashes.txt (all exit 0); evidence dir is git-ignored except `.gitkeep`, reproduction commands recorded below | this directory | VERIFIED |
| D003 | Deliverable | `assignment-progress.md` updated; work committed | Inspection | Updated file; commit created (user authorized commits) | This file updated; commit `fdcb644` created on `main` and pushed to `origin/main` (authorized); CI run `52341563007` passed on GitHub Actions (Ubuntu) | git log, `gh run view` | VERIFIED |

## Work completed

- Added `serde` (derive) + `serde_json` to `[workspace.dependencies]` and `libremodeler-core` (first external deps; ADR 0003).
- Implemented 8 modules in `crates/core/src/`: `contracts.rs`, `error.rs`, `id.rs`, `units.rs`, `operations.rs`, `capability.rs`, `evidence.rs`, `records.rs`; wired module declarations and re-exports in `lib.rs`.
- Published 13 representative fixtures under `fixtures/contracts/v1/`.
- Added integration tests `crates/core/tests/fixtures.rs` (8 tests: fixture round-trips for all 13 fixtures, plus rejection tests for invalid IDs, non-finite numbers, unsupported versions, invalid operation arguments, status/error consistency, and canonical conventions).
- Wrote `docs/contract-compatibility.md` and `docs/adr/0003-serde-dependencies.md`.
- Captured evidence under `assignments/LM-002/evidence/`.

## Verification

All commands run from the repo root on 2026-12-28 (Ubuntu 26.04.1, Rust/Cargo 1.93.1 distro toolchain; see `01-environment.txt`):

| Command | Result |
|---|---|
| `python3 tools/verify_assignment_pack.py` | exit 0 — "Pack valid: 34 assignments, ordered dependencies and design checksum" |
| `cargo build --workspace` | exit 0 |
| `timeout --kill-after=5s 120s cargo test --workspace` | exit 0 — 55 tests pass: 42 core unit, 5 CLI, 8 fixture integration; 0 failures |
| `cargo fmt --all -- --check` | exit 0 |
| `timeout --kill-after=5s 300s cargo clippy --workspace --all-targets -- -D warnings` | exit 0, no warnings |

Reproduction: the evidence logs contain the exact commands. Fixture and lockfile hashes are in `06-artifact-hashes.txt`. Evidence is excluded from Git by `.gitignore` (`assignments/*/evidence/*`); the files above are the record.

Notes on two test-harness findings recorded during verification:

- Rust guard patterns are only stable at the top level of a match arm (nested guards inside tuple/struct patterns are experimental, rust-lang/rust#129967); integration tests use match arms with top-level guards accordingly.
- Raw control characters (e.g. a literal tab) inside JSON strings are rejected by the JSON parser before contract validation runs; deserialization tests use `\u0009` escapes so validation is exercised after unescaping.

CI evidence (GitHub Actions, after push): run `52341563007` on `main` (commit `fdcb644`) — "Rust checks (Ubuntu)" job succeeded in 21s. The prior run `52337882503` (MIT license commit `40373a0`) also completed successfully. CI emits a non-blocking deprecation annotation for `actions/checkout@v4` (Node.js 20); tracked as infrastructure follow-up, not an LM-002 defect.

## Decisions and limitations

- Dependencies: `serde` (derive) + `serde_json` are the first external dependencies, required by serialization/versioned-contract requirements; license MIT OR Apache-2.0 (permissive, consistent with project MIT). Recorded in `docs/adr/0003-serde-dependencies.md`.
- Contract versioning: a single `CONTRACT_VERSION = 1` applies to every versioned contract; readers fail closed on any other version (`UnsupportedVersion`). Operation-name registries and per-operation version support are LM-004's scope; LM-002 validates document-level contract versions only.
- `ProjectManifest` is minimal here (id + name); storage, migration and richer manifests are LM-003's scope.
- JSON is the wire format; canonical serialized form is enforced by byte-equal fixture round-trip tests rather than by the format itself.
- Windows behavior is not claimed (per ADR 0002); path validation rejects absolute and `..`-escaping paths portably.
- No live backend/provider checks were run: none are configured in this environment (per assignment: "Run real backend or provider checks only in a configured environment"). LM-002 has no backend dependencies, so this does not block completion.

## Handoff

LM-002 is complete with evidence. Next eligible assignment: **LM-003** (project storage and revision management, per the assignment manifest) — do not start without user instruction.