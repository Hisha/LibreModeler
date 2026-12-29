# LM-010 — Progress

**Status**  Complete

## Baseline

HEAD `15aa99a` (= `origin/main`, LM-009 register close-out), clean tree, 249 workspace
tests passing. Environment: Blender 5.3.0 at `/usr/local/bin/blender`; real-Blender
integration is possible here (CI has no Blender and skips loud). Date 2026-12-28.

Dependencies LM-008 (promotion gate) and LM-009 (inspection renders) are complete,
pushed and CI-green.

## Objective

Deliver a repeatable headless **model → inspect → save** workflow (DESIGN.md M1 vertical
slice): connect CLI execution to staged Blender operations, geometry checks and inspection
renders; produce a run report (native file, measurements, images, versions, warnings); add
a reproducible original fixture and a documented command sequence; confirm failed checks
preserve the previous accepted revision. Scope boundary (verbatim): "No autonomous visual
acceptance; this is the deterministic baseline."

## Design decisions (routine choices within DESIGN.md 1.3, 8, 10, 12, 15 M1)

1. **Orchestration home — new `crates/backends/src/workflow.rs`.** The workflow is the only
   place that can see both `StagedScene` (backends) and core's `ProjectStore`/checks
   (dependency direction is strictly backends → core), so it lives in the backends crate and
   is called from the (already backends-dependent) CLI. It drives `StagedScene` **directly**
   — the same pattern the LM-008/LM-009 real tests use — rather than implementing the full
   `BackendAdapter` trait. This deliberately avoids extending the operation registry's
   `view.render` definition with the LM-009 wire fields (`output_path`, `device`): the
   registry path is for adapter-mediated action execution, which this deterministic baseline
   does not use. Core stays engine-agnostic; the CLI stays thin.

2. **Workflow steps (deterministic, no AI).** For one run:
   1. resolve the Blender executable and probe its version (missing Blender → a clear,
      structured error; M1 exit "Missing Blender is reported clearly");
   2. open the project store and read the **previous accepted revision** (last record in
      `revisions/` filename order, or `None`);
   3. stage a fresh scene under a run-scoped working directory so a failed run never touches
      the previously accepted native file;
   4. create the fixture (a mutating op that saves the staged `.blend`) — **create + save**;
   5. `mesh.inspect` it (loads the saved file from disk → `scene_loaded == true`, the
      **reopen**) and collect `GeometryMeasurements` — **measure**;
   6. evaluate a `CheckPlan` (bounds, dimensions with explicit units + tolerance, finite
      coordinates, manifold; self-intersection is the declared capability gap and always
      skips) against the measurements;
   7. `StagedScene::promote(&report)`:
      - **Promoted** → copy the staged `.blend` to the revision's native path, render the
        inspection views, save a `Revision` (artifacts + hashes, parent = previous accepted,
        `backend_version` = Blender version), write the report, persist the run as
        `Completed`;
      - **Rejected** (a required check Fail/Inconclusive) → copy nothing, render nothing,
        save no revision; write the report with the blocking reasons and persist the run as
        `Failed`, leaving the previous accepted revision untouched — **failed checks preserve
        the previous accepted revision**.

3. **Project layout (project-relative, so references resolve and `project validate`
   passes).** For revision `<rid>` produced by run `<runid>`:
   - native file: `revisions/<rid>/scene.blend` (kind `native`);
   - inspection renders: `revisions/<rid>/views/<view>.png` (kind `render`);
   - run report: `runs/<runid>/report.json` (a run document, written alongside the run
     record; not a revision artifact).

   The staged working scene and its `job-NNNN` diagnostics live under a run-scoped working
   directory; only the promoted native file and renders are materialized into `revisions/`.
   `revisions()` only reads `*.json`, so the `revisions/<rid>/` subdirectory is tolerated by
   every reader.

4. **Revision / run persistence.** On success the workflow saves one immutable `Revision`
   (`Revision::try_new_with_artifacts`) whose artifacts are the native file and each render,
   each with its recorded SHA-256 (`StagedScene`/`VerifiedRender` hashes), parented on the
   previous accepted revision. The promoted `revision_hash` equals the SHA-256 of the copied
   native file, so the report's revision hash, the artifact hash and `hash_artifact` all
   agree — "accepted revision hashes match".

   The run is persisted **directly through the store's public primitives**
   (`save_run`, `save_run_state`, `append_run_events`) rather than through `RunEngine`:
   `RunEngine::run_pending` chains `current_revision` from registry-action results, which
   this staged-ops workflow does not produce, and `RunEngine::create` forces a base-revision
   lifecycle that does not fit. The workflow therefore owns its run record, setting the final
   state and `current_revision` (the accepted revision after the run) itself. The records use
   the same files/layout `RunEngine` writes, so `run status` and `run cancel` read them
   unchanged; this is verified, not assumed.

5. **Reproducible original fixture (DESIGN.md 10.4).** The default fixture is a **unit cube**
   built from the `mesh.create_cube` primitive (original, not imported; deterministic
   geometry: 8 vertices / 12 edges / 6 faces, extents `[1,1,1]` m, closed 2-manifold). The
   check plan encodes these known expectations with explicit units and the declared test
   tolerance `1e-6` m. The workflow also accepts a `FixtureKind` (`OpenPlane`,
   `NonfiniteCube`) so a genuinely invalid fixture can drive the failed-check path.

6. **Failed-check demonstration.** The "preserve the previous accepted revision" test runs a
   valid cube first (accepts revision `R1`), then a run whose required check fails (a
   `NonfiniteCube` fixture → finite-coordinates Fail, and/or a dimensions expectation the
   cube does not meet). It asserts: no new revision is saved, `R1` and its native-file hash
   are unchanged, the failed run's report records the blocking reasons and the unchanged
   accepted revision, and the failed run's `current_revision` still points at `R1`.

7. **Report contents.** `runs/<runid>/report.json` carries: outcome (accepted/rejected),
   revision id + revision hash, the previous accepted revision, native-file path + SHA-256,
   per-view image path + SHA-256 (+ camera/framing/settings/lighting metadata), measurements
   (inline `GeometryMeasurements`), the per-check results, versions (Blender
   major/minor/patch + raw, bridge protocol `1`, contract `1`, app version), and warnings
   (e.g. the self-intersection capability-gap skip). All referenced paths resolve and their
   hashes match the registered artifacts.

8. **Missing Blender.** The workflow resolves the executable before any job; a missing
   executable surfaces as the existing structured `ContractError` from
   `BlenderConfig::resolve_executable` (naming `BlenderConfig::executable`,
   `LIBREMODELOR_BLENDER`, `PATH`), rendered by the CLI as an operational error. No partial
   revision or run is left behind on that path.

9. **CLI surface.** A new `run workflow` command (DESIGN.md 12.2 example uses `task run`;
   `run` is the established family) wires the flags to the workflow and prints the report as
   the structured stdout envelope, logs on stderr, with the existing exit-code convention.
   `docs/cli.md` gains the command and output shape; a new `docs/workflow.md` (or a section
   in `docs/cli.md`) documents the headless command sequence with **no AI provider**
   (acceptance criterion A3).

## Requirement register

| ID | Requirement (assignment.md) | Status | Evidence |
|---|---|---|---|
| R1 | Connect CLI execution to staged Blender operations, geometry checks and inspection renders | VERIFIED | `crates/backends/src/workflow.rs` (`run()` drives `StagedScene`); CLI `run workflow` in `crates/cli/src/main.rs`; `evidence/04-workflow-real.log`, `evidence/05-cli-workflow.log`, `evidence/06-command-sequence.log` |
| R2 | Produce a run report containing native file, measurements, images, versions and warnings | VERIFIED | `WorkflowReport` (+`RevisionReport`/`RenderReport`/`FixtureReport`/`VersionReport`) in `workflow.rs`; `evidence/07-report.json` (outcome, revision+hash, native file, 7 renders+digests, measurements, checks, versions, warnings) |
| R3 | Add a reproducible original fixture and a documented command sequence | VERIFIED | `WorkflowFixture::Cube` (unit cube, `mesh.create_cube`); `docs/workflow.md` §2 command sequence, §3 layout; `evidence/06-command-sequence.log`, `evidence/08-native-scene.blend(.sha256)` |
| R4 | Confirm failed checks preserve the previous accepted revision | VERIFIED | `crates/backends/tests/workflow_real.rs::failed_check_preserves_previous_accepted_revision`; `evidence/04-workflow-real.log` (nonfinite_cube rejected, rev-000001 preserved) |
| A1 | End-to-end real Blender test creates, saves, reopens, measures and renders a fixture | VERIFIED | `crates/backends/tests/workflow_real.rs::real_blender_workflow_end_to_end`; `evidence/04-workflow-real.log` (Blender 5.3.0, 15.6 s) |
| A2 | Report references resolve and accepted revision hashes match | VERIFIED | `workflow_real.rs::assert_references_resolve` + end-to-end hash assertions; `evidence/06-command-sequence.log` + `evidence/08-native-scene.blend.sha256` (native hash = report `revision_hash`) |
| A3 | Document how to run the workflow without an AI provider | VERIFIED | `docs/workflow.md` §2 (command sequence) and §6 (no-AI-provider); `docs/cli.md` §3.6 |

Statuses: PENDING → IMPLEMENTED → VERIFIED (or FAILED / BLOCKED / OWNER-WAIVED). A row is
VERIFIED only with recorded commands + artifacts under `evidence/`.

## Verification plan

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `timeout --kill-after=5s 580s cargo test --workspace` (real-Blender tests skip loudly on
  CI; local runs exercise them)
- `python3 tools/verify_assignment_pack.py`
- Targeted tests: workflow end-to-end (real Blender), failed-check preservation, missing
  Blender, report-reference/hash resolution, CLI command, `project validate` passes.
- Evidence (logs, reports, fixture artifacts) under `assignments/LM-010/evidence/`.

## Work sequence / progress log

- [x] Read DESIGN.md (1.3, 8, 10, 12, 15 M1), AGENTS.md, assignment.md; inspected the
      existing `StagedScene`, checks, storage, run-engine and CLI surfaces.
- [x] Finalize the design (decisions 1–9 above).
- [x] Write this register (In progress).
- [x] Implement `crates/backends/src/workflow.rs` (+ `lib.rs` export; `render_view_token`
      made public in `blender_ops.rs`).
- [x] Wire the CLI `run workflow` command + help + docs (`docs/cli.md` §3.6, new
      `docs/workflow.md`).
- [x] Tests: end-to-end, failed-check preservation, missing Blender, report/hash resolution
      (`crates/backends/tests/workflow_real.rs`, 3 tests) + CLI surface
      (`crates/cli/tests/commands.rs`, 3 new tests + extended usage/help cases).
- [x] Run fmt/clippy/test + assignment-pack verifier; capture evidence `00`…`08`.
- [x] Close the register (Complete) with CI run ids; two-commit close-out; stop.

### Close-out

- Implementation commit `10f2a6caa2ea612c3c79ce89001cd52cbcca8aeb` (`10f2a6c`) pushed to
  `origin/main`; CI run `52431326969` completed **success** on that SHA
  (`evidence/09-ci-implementation-summary.json`). CI has no Blender, so the real-Blender
  suites skip there; the local runs in `evidence/04`–`06` are the acceptance execution
  evidence.
- This progress-only commit closes the register. (A register-only commit cannot cite its own
  CI run; its result is recorded in the handoff report after push.)

## Verification results (2026-12-28, Blender 5.3.0)

All commands run from the repository root; full logs under `evidence/`.

| Check | Command | Result | Evidence |
|---|---|---|---|
| Format | `cargo fmt --all -- --check` | exit 0 (clean) | `00-fmt.log` |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 | `01-clippy.log` |
| Tests | `timeout --kill-after=5s 580s cargo test --workspace` | **262 passed, 0 failed, 0 ignored** (baseline 249 → +13: 7 workflow unit, 3 real-Blender workflow, 3 CLI) | `02-test-workspace.log` |
| Pack | `python3 tools/verify_assignment_pack.py` | `Pack valid: 34 assignments` | `03-pack-verify.log` |
| Real Blender | `cargo test -p libremodeler-backends --test workflow_real -- --nocapture --test-threads=1` | 3 passed (end-to-end 15.6 s; rejection preserved rev-000001; missing-Blender clean) | `04-workflow-real.log` |
| CLI | `cargo test -p libremodeler-cli --test commands` | 13 passed (incl. 3 workflow tests + real-Blender happy path) | `05-cli-workflow.log` |
| Command sequence | documented `docs/workflow.md` §2 sequence against a fresh project | all 4 commands exit 0; `project validate` → `{"valid":true}`; native hash = report `revision_hash` | `06-command-sequence.log`, `07-report.json`, `08-native-scene.blend(.sha256)` |

The real-Blender tests ran here (Blender 5.3.0 resolved via `LIBREMODELOR_BLENDER`/PATH);
on CI, where no Blender executable is present, they skip loudly and the deterministic unit
and mock-backed tests still run.

## Decisions and limitations

- The workflow is the deterministic baseline; it performs **no autonomous visual
  acceptance** (scope boundary) — renders are inspection evidence, not acceptance judgments.
- Run persistence bypasses `RunEngine` on purpose (decision 4); compatibility with
  `run status`/`run cancel` must be demonstrated by tests, not assumed.
- `revisions/<rid>/` companion subdirectories are a workflow convention; existing readers
  tolerate them (they skip non-`.json`), but this is recorded here as a layout decision.
- **Report round-trip assertion is byte-identity, not parse-and-compare.** The end-to-end test
  asserts the persisted `runs/<run-id>/report.json` is *byte-identical* to
  `serde_json::to_vec_pretty(&report)` of the returned report (plus a `from_slice` parse-validity
  check). serde_json 1.0.x's float **parser** is not correctly rounded and reads some near-zero
  inspection-camera coordinates back one ULP off (e.g. `3.3457972765971673e-16` parses to
  `3.345797276597167e-16`); the serialized bytes on disk are correct (ryu serializes
  correctly). Byte comparison asserts the real invariant — the report on disk is exactly the
  returned report — without depending on the lossy parser. This is a serializer limitation, not
  a report defect; it is documented in the test comment.

## Blockers

None.

## Handoff

Update this file throughout, especially before context compaction or stopping. Stop after
LM-010 unless the user explicitly requests continued execution.