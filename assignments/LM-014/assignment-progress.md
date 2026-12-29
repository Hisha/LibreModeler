# LM-014 — Progress

**Status**  Complete

## Plan

Connect the plan → execute → inspect → correct loop (DESIGN.md 3.5, 6.4,
10.3) as a core feedback-loop engine with injected seams, then prove it
with deterministic tests (A1, A2) and one opt-in live model run (A3).

Work sequence:

1. **R1 — core `feedback` module** (`crates/core/src/feedback.rs`):
   - `FeedbackConfig`: iteration budget (required), optional wall-runtime
     budget, optional inference (image-inspection) budget.
   - `LoopClock` seam (`SystemClock` + test fakes) so runtime budgets are
     deterministic under test.
   - Seams: `StagedExecutor` (executes a `PlannedAction`, returns
     `StagedExecution { revision, measurements, images }`),
     `ImageInspector` (returns `ImageInspection { findings, inconclusive }`),
     `CorrectionPolicy` (derives `CorrectionProposal` from a `CheckReport`
     + current action, or none).
   - Default `DimensionPolicy`: on a failed required `Dimensions` check,
     rescale the named numeric action argument by expected/measured extents.
   - `VisualInspector` wrapper: implements `ImageInspector` on top of the
     existing `VisualObservationService` (LM-012) — maps `Observed` to
     findings, `Inconclusive` to an explicit inconclusive record (never a
     pass).
   - Loop driver `FeedbackLoop::run`: per cycle — cancellation check,
     runtime-budget check, repeated-action fingerprint check, execute,
     numerical checks via `checks::evaluate_plan`, image inspection
     (budget-aware), `checks::decide_promotion` gate, correction proposal,
     regression detection (required-pass count), iteration cap.
   - Outcomes: `Completed { accepted_revision }`,
     `Waiting { reason }` (failed required checks with no derivable
     correction — intervention recorded), `Incomplete { reason }`
     (iterations/runtime exhausted, repeated action, regressing change,
     execution failed), `Cancelled { detail }`.
   - `FeedbackRecord`: config, outcome, all cycle records (action,
     fingerprint, check report, inspection, proposal), cumulative
     findings, accepted (best) revision, intervention count, inference
     usage. Serde shape + `ProjectStore` persistence
     (`feedback/<run_id>/record.json`, lazy dir like `plans/`).
2. **R2 — storage**: `FEEDBACK_DIR`/`FEEDBACK_RECORD_FILE` constants and
   `save_feedback_record`/`load_feedback_record` on `ProjectStore`,
   following the `save_plan` pattern (atomic write, path security).
3. **Tests (A1, A2)** — core unit tests with scripted fakes:
   - A1: inject a known dimension discrepancy → correction proposal →
     second cycle passes → `Completed`; undirected discrepancy → explicit
     `Waiting` outcome with reason (and inconclusive-inspection variant).
   - A2: iteration-budget exhaustion; runtime-budget exhaustion (fake
     clock); repeated (oscillating) action → stop; regressing candidate →
     stop keeping the best; failed required checks with no derivable
     correction → `Waiting`; executor failure → `Incomplete`; inference
     budget caps inspection calls; cancellation mid-loop → `Cancelled`.
   - Promotion gate: a failing revision is never promoted; the model
     (inspector findings) can never override a required check.
   - Record round-trip through `ProjectStore`.
4. **Integration test** `crates/providers/tests/feedback_loop.rs`
   (MockServer): loop + `VisualInspector` over a mock multimodal provider —
   findings flow into the record; inconclusive responses recorded, never
   promoted; inference budget counted.
5. **Live test (A3)** `crates/providers/tests/feedback_live.rs`: inert
   unless `LIBREMODELOR_PROVIDER_LIVE=1`; live endpoint observes generated
   fixture PNGs through the loop; records intervention count; prints the
   full record JSON and saves images + record under
   `LIBREMODELOR_LIVE_EVIDENCE_DIR`.
6. **Docs**: `docs/feedback-loop.md` (loop semantics, budgets, outcomes,
   seam boundaries); register close-out.

Out of scope (recorded): no CLI command and no Blender-backed executor
composition in this assignment — the loop connects to staged execution
through the `StagedExecutor` seam; composing the LM-010 Blender workflow
behind that seam and user-facing exposure follow in later integration
work (LM-015 depends on this assignment). Advanced autonomous recovery is
LM-015.

## Work completed

- Preflight: read `assignment.md`, DESIGN.md 3.5/6.4/10.3 (+7.3/11.3
  context), LM-015 boundary; inspected `run.rs` (states, `PlannedAction`,
  `RunEventKind`), `checks.rs` (`CheckResult.measured/expected`,
  `evaluate_plan`, `decide_promotion`), `vision.rs`
  (`ObservationOutcome`, `VisualObservationService`), `backends/workflow.rs`
  (one-shot staged path), `mock.rs` (metadata-only renders), CLI surface,
  LM-012 live-test pattern. No `assignment.json` contract — traditional
  register workflow applies.
- Register written (this file).
- **R1 done** — `crates/core/src/feedback.rs`: `FeedbackConfig`
  (iteration/runtime/inference budgets + validation), `LoopClock`/
  `SystemClock`, seams `StagedExecutor`/`ImageInspector`/
  `CorrectionPolicy`, `DimensionPolicy`, `VisualInspector` (over the LM-012
  service; observed → findings, inconclusive → explicit verdict),
  `FeedbackLoop::run` (cancel → runtime → fingerprint → execute → checks →
  inspect → `decide_promotion` gate → regression guard → proposal/wait),
  outcomes `Completed`/`Waiting`/`Incomplete`/`Cancelled`, `FeedbackRecord`
  (contract-versioned, `validate()`), 18 unit tests.
- **R2 done** — storage: `FEEDBACK_DIR`/`FEEDBACK_RECORD_FILE`,
  `feedback_dir` path-security helper, `save_feedback_record`/
  `load_feedback_record` (atomic write, migration dispatch, run-id match
  check); round-trip + `PathEscape` tests pass.
- **Tests done (A1/A2)** — core unit tests: known discrepancy →
  `DimensionPolicy` correction reaching the executor → `Completed` (A1);
  undirected discrepancy → `Waiting` with the blocking check named and
  intervention counted (A1); inconclusive inspection recorded, never a pass
  (A1); iteration/runtime exhaustion, repeated fingerprint, regressing
  change (best kept), executor failure, failed required check without
  correction, inference-budget capping, cancellation, immediate pass,
  model-findings-cannot-override-gate, config validation, fingerprints,
  policy decline (A2 + gate).
- **Integration done** — `crates/providers/tests/feedback_loop.rs` (4
  tests): image bytes + media type verified on the wire, advisory findings
  recorded, unreliable response → inconclusive (never blocks), inference
  budget caps exchanges over the wire, text-only provider never receives
  an observation request.
- **Live test written (A3)** — `crates/providers/tests/feedback_live.rs`:
  inert without `LIBREMODELOR_PROVIDER_LIVE=1`; probe-verifies image input,
  runs the loop over generated fixture PNGs (known wrong-position render →
  corrected render), asserts numerical-only completion, records the
  intervention count, plus a deterministic `Waiting` scenario
  (interventions = 1); saves record JSONs + PNGs under
  `LIBREMODELOR_LIVE_EVIDENCE_DIR`.
- **Docs done** — `docs/feedback-loop.md` (placement, budgets, seams,
  promotion gate, stop rules, persistence, composition scope,
  verification).

## Verification

All gates executed 2026-12-29 under `timeout --kill-after=5s 580s`;
logs under `assignments/LM-014/evidence/` (git-ignored), each ending
`exit=N`:

| Gate | Command | Result |
|---|---|---|
| fmt | `cargo fmt --all -- --check` | exit 0 (`00-fmt.log`) |
| clippy | `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 (`01-clippy.log`) |
| tests | `cargo test --workspace` | 29 suites ok, 0 failed (`02-test-workspace.log`); includes 18 core feedback tests, 4 wire-integration tests |
| pack | `python3 tools/verify_assignment_pack.py` | exit 0, "Pack valid: 34 assignments" (`03-pack-verify.log`) |
| live skip | `cargo test -p libremodeler-providers --test feedback_live` (no env) | loud SKIP, exit 0 (`04-live-feedback-skip.log`) |
| live A3 | same test with `LIBREMODELOR_PROVIDER_LIVE=1` + endpoint env vars | exit 0 in 30.42 s (`05-live-feedback.log`) |

**A3 live run (2026-12-29)** against the owner-provided local endpoint
(`http://192.168.10.25:8091/v1`, requested model alias `qwen4-35b-strata`;
configuration via env vars only, never committed). Probe verified image
input. The loop ran two cycles over deterministic fixture PNGs (stored-
deflate encoder, LM-012 pattern): cycle 1 produced the 1.2 m cube and the
wrong-position render — the live model reported the known discrepancy
("The single red square block is positioned in the lower-right area of the
image, not in the top-left area as expected"), `DimensionPolicy` proposed
the 1.2 → 1.0 correction (factor 0.833333), cycle 2 passed and promoted
`rev-2`. Record: outcome `completed`, interventions **0**, inferences_used
**2**. A second deterministic scenario recorded `Waiting` with
interventions **1**. Evidence: `evidence/live-run/record-live.json`,
`record-waiting.json`, `render-1.png`, `render-2.png`.

Scope boundary and config hygiene verified (`06-scope-boundary.log`,
`07-config-hygiene.log`): promotion gate is `checks::decide_promotion`
only; inspection findings never promote or block; the feedback module is
not consumed by the CLI (no command in this assignment); endpoint
configuration appears only in runtime environment variables (registers
excepted per precedent).

## Decisions and limitations

- **D1 — Loop is a core engine with seams, not a RunEngine extension.**
  LM-005 scoped `RunEngine` as deterministic and planner-free; the feedback
  loop lives in a new `feedback` module and takes `StagedExecutor`,
  `ImageInspector` and `CorrectionPolicy` as injected seams. Core never
  imports backends or providers adapters; `VisualInspector` wraps the
  in-core `VisualObservationService` (provider adapter is a core trait).
- **D2 — Promotion is numerical-only.** `decide_promotion` (LM-008) is the
  sole promotion gate; image-inspection findings are advisory and can never
  promote or block a revision that passes/fails the required checks
  (DESIGN.md 6.3/10.2; scope boundary: "The model cannot override required
  checks").
- **D3 — Inference budget caps, iteration/runtime budgets stop.** Running
  out of inference budget skips further inspection stages with a recorded
  finding (the loop can still complete numerically); iteration and runtime
  exhaustion stop the loop with `Incomplete`. Rationale: inspection is one
  stage, while iterations/runtime bound the whole cycle sequence.
- **D4 — Repeated vs regressing.** Repeated = a proposed action's
  fingerprint (operation + version + canonical arguments) was already
  executed → `Incomplete(RepeatedAction)`. Regressing = the candidate's
  required-pass count is below the best seen → `Incomplete(RegressingChange)`,
  best kept. Both stop the loop (DESIGN.md 3.5: stop on repeated or
  regressing changes); no automatic rollback beyond "keep best".
- **D5 — Waiting = user decision required.** A failed required check with
  no derivable correction yields `Waiting { reason }` and increments the
  intervention count (DESIGN.md 3.5: "a request for user input"). An
  inconclusive observation is a finding, not a wait.
- **D6 — Runtime budget via `LoopClock` seam.** Deterministic tests use a
  fake clock; production uses `SystemClock` (monotonic millis).
- **D7 — serde_json map ordering.** Workspace serde_json has no
  `preserve_order`; `Value` maps are `BTreeMap` (sorted), so
  `serde_json::to_string` is a canonical fingerprint basis.

## Close-out (2026-12-29)

- Implementation commit `12e562a` ("LM-014: connect the plan-execute-inspect-correct
  feedback loop"): feedback module, storage persistence, wire-integration
  and live tests, `docs/feedback-loop.md`, this register.
- CI run `52529004975` **failed** (exit 101): clippy 1.101 (CI stable;
  local 1.93.1 lacks the lint) `map_or_identity` on the action fingerprint.
  Fixup commit `894ab42` ("use Option::unwrap_or in the action fingerprint"):
  `action.version.map_or(0, |version| version)` → `unwrap_or(0)`.
- CI run `52529365111` **success** on `894ab42` (full SHA
  `894ab424bf466e41dab9cd04c46830b162c6c970`): fmt, clippy
  (`-D warnings`, all targets), build, workspace tests all green.
- Pre-existing non-fatal manifest warning (`unused workspace dependency
  libremodeler-providers`, Cargo.toml unchanged since LM-011) recorded in
  `evidence/08-ci.log`; out of LM-014 scope.
- All requirements and acceptance criteria complete with evidence:
  A1 (known discrepancy → correction → `Completed`; undirected → `Waiting`
  with reason; inconclusive recorded, never a pass), A2 (iteration/runtime/
  inference budgets, repeated actions, regressing changes, failed required
  checks, executor failure, cancellation), A3 (live run against the
  owner-provided endpoint with image evidence and intervention counts:
  0 completed / 1 waiting; `evidence/live-run/`).
- Next eligible assignment: LM-015 (advanced autonomous recovery; depends
  on LM-014). Stop here per the assignment workflow.

## Handoff

Done. Keep this register as the record; evidence under
`assignments/LM-014/evidence/` (git-ignored). Endpoint configuration
remains out of committed source (runtime env vars only).