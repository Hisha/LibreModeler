# LM-018 — Progress

**Status** Complete (implementation `3e172cb`, CI run 52657122020 green;
post-close render-fidelity follow-up `94ad1e8`, CI run 52671914209 green)

## Plan

Read `DESIGN.md` 10.4 (independent evaluation), 14 (testing standards), 15 M3
(iterative hard-surface exit evidence) and 16 (initial acceptance scenario),
plus the dependency evidence (LM-010 deterministic workflow, LM-014 feedback
loop + live test pattern, LM-016 hard-surface operation set + stepped-housing
acceptance test, LM-017 reference interpretation). Build a benchmark that
measures generalization to **unseen** hard-surface variations with repeated
trials, a pre-defined evaluation protocol, and honest failure/limitation
reporting.

Work sequence:

1. Record plan + register (this file). ✔ (baseline `cargo test --workspace`
   on clean tree at `f2ee5ca`: green — 32 suites ok, logged in evidence
   `00-baseline.log`, exit=0)
2. **Versioned fixture specification** `fixtures/benchmark/v1/fixture_spec.json`
   (DESIGN.md 16: "define the exact fixture geometry, tolerances, image
   alignment, minimum trial count, and pass criteria in a versioned test
   specification *before running*"): the stepped-housing fixture family
   (original + held-out variations), each with explicit feature dimensions,
   view alignment, acceptance thresholds and the ordered list of **general**
   operations that compose it; plus the trial protocol (trial count, baseline,
   guided definition, model settings, scoring) defined before any evaluation.
3. **Core benchmark module** `crates/core/src/benchmark.rs`: spec types +
   validation, the structural **generalization check** (every fixture — original
   and held-out — composes only from the fixed general operation registry, and
   held-out variations reuse the original's operation *names*, proving no
   special-purpose operation exists), acceptance evaluation against measured
   geometry, and the report types (completion, dimensions, visual findings,
   corrections, time, interventions, failures, limitations).
4. **Deterministic suite** `crates/core/tests/benchmark_spec.rs` (always runs,
   CI-inclusive): loads + validates the versioned spec, proves the
   generalization property, exercises acceptance evaluation (pass and fail
   controls) and report generation, and writes the deterministic-suite report
   (with failures and limitations) to the evidence directory when
   `LIBREMODELOR_LIVE_EVIDENCE_DIR` is set. *Placement decision:* the suite is
   pure core logic (spec validation, generalization, acceptance, reporting —
   no Blender), so it lives beside the code it tests in `crates/core/tests/`,
   following the `fixtures/contracts/v1` precedent in
   `crates/core/tests/fixtures.rs`. This keeps the always-runs CI tier free of
   the Blender dependency (DESIGN.md 14.1 deterministic/subjective split).
5. **Real-geometry suite** `crates/backends/src/benchmark.rs` (spec-driven
   generic builder, no per-fixture branching) +
   `crates/backends/tests/benchmark_hard_surface_real.rs` (real Blender, skips
   loudly when absent, like LM-016): builds every fixture from the spec with
   the general operations, verifies real measurements against the acceptance
   thresholds, renders the aligned views, and saves the native `.blend` files
   and report. This is the "successful native files" evidence.
6. **Live evaluation** `crates/providers/tests/benchmark_live.rs` (env-gated,
   mirrors the LM-014 `feedback_live.rs` pattern): runs the feedback loop with
   the live `VisualInspector` over the fixture family and a documented
   no-provider **baseline** arm under comparable settings, recording completion,
   dimensions, visual findings, corrections, time and human interventions;
   publishes failures and limitations alongside the results.
7. Docs: `docs/benchmark.md` (protocol, how to run, honest limitations) and
   register updates.
8. Gates (`fmt`, `clippy -D warnings`, `cargo test --workspace`, targeted
   tests, pack verify) with numbered evidence logs; two-commit close-out
   (implementation → push → CI → register-only commit citing CI run id →
   push); report and stop.

Design decisions (routine, within the design):

- **Fixture family**: the stepped housing of DESIGN.md 16 (lower block + upper
  step + offset opening + mounting pattern), the same family LM-016's
  acceptance test already composes from general cube/cylinder/boolean/array
  operations. Held-out variations differ in **dimensions and arrangement only**
  (different block sizes, step offset, opening radius/position, pin radius and
  grid pitch); they are expressed purely as data in the versioned spec and are
  built by the same generic operation dispatch, so they cannot be special-cased.
- **Three evidence tiers, kept separate (DESIGN.md 14.1)**:
  1. *Deterministic suite* (CI, always runs): spec validation, the structural
     generalization proof, acceptance-evaluation logic and report generation.
     Deterministic, no Blender, no model.
  2. *Real-geometry suite* (real Blender, local; skips when absent): actual
     fixture builds + measurement verification + native `.blend` files.
  3. *Live evaluation* (opt-in, env-gated): model-in-the-loop baseline vs
     guided comparison. Deterministic geometry checks stay separate from the
     model's advisory visual findings (the model never overrides a required
     check — DESIGN.md 6.3/10.2).
- **Baseline vs guided (DESIGN.md 10.4)**: the documented baseline is the
  no-provider deterministic path (the LM-010 workflow pattern: build + numerical
  checks only); the guided arm adds the LM-014 feedback loop with the live
  `VisualInspector` and bounded `DimensionPolicy` corrections over the same
  fixture family and resource settings. Both are reported under comparable
  settings (same fixtures, same check plan, same budgets).
- **Trial protocol is versioned and pre-defined** in the spec (trial count,
  baseline/guided definitions, model settings source, scoring) *before* any
  evaluation runs, per DESIGN.md 16 and requirement 2.
- **Module placement**: spec/logic in `core::benchmark` (shared by all three
  tiers; pure domain logic, no new crate — ADR 0007/0001 bar); the spec-driven
  real-Blender builder in `backends::benchmark` (bridges the core spec to the
  existing `blender_ops` request builders). No new external dependencies.
- **Tolerance convention**: Blender float32 geometry compared within 1e-6 m
  (the LM-016 `WORKFLOW_TOLERANCE_M` convention), declared per fixture in the
  spec.
- **Live-arm scope (recorded as a limitation)**: the live evaluation drives the
  feedback loop over the benchmark fixture family with the live multimodal
  endpoint for *visual inspection*; it does not claim the model autonomously
  reconstructs unseen geometry. Real-geometry reconstruction is evidenced by the
  real-Blender suite. No claim of universal reconstruction from a single
  fixture (scope boundary).

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| LM018-R1 | Requirements 1 | Version original fixtures and held-out variations with dimensions, view alignment and acceptance thresholds | Versioned spec file + spec-validation tests: dimensions, view alignment and thresholds present, finite and ordered; held-out variations distinct from the original | `fixtures/benchmark/v1/` spec parses and validates; original + held-out each carry dimensions, view alignment and acceptance thresholds | Spec v1.0.0 validates (17 general operations, 3 fixtures, view alignment 512×512 front/top/right/perspective); unit + integration tests green | `evidence/00-baseline.log`, core tests | VERIFIED |
| LM018-R2 | Requirements 2 | Define trial count, baseline, model settings and scoring before running the evaluation | Spec trial-protocol section defined before evaluation; register records it; evaluation reads it from the spec (not hardcoded) | Trial count, baseline, guided definition, model settings and scoring are versioned and precede any run | Protocol versioned in the spec (3 trials/fixture, baseline `deterministic-no-provider`, guided `feedback-loop-visual-inspection` max_cycles 2 / max_inferences 2, environment-sourced model settings, scoring rules) and authored before any run; the live tier reads it from the spec (`min_trials`, arm ids, budgets) — nothing hardcoded | spec `trial_protocol`; live run header prints spec-derived protocol | VERIFIED |
| LM018-R3 | Requirements 3 | Record completion, dimensions, visual findings, corrections, time and human interventions | Trial-record type + tests: every field populated by the deterministic, real-geometry and live tiers | Each trial record carries completion, achieved dimensions, visual findings, corrections, elapsed time and intervention count | `TrialRecord` carries all fields; live run: 18/18 trials completed, achieved dimensions match acceptance, 27 guided visual findings, 18 corrections, 0 interventions, per-trial `elapsed_ms` recorded | `evidence/benchmark_live_report.json`, record JSONs, `02-live-benchmark.log` | VERIFIED |
| LM018-R4 | Requirements 4 | Publish failures and limitations alongside successful native files and reports | Report type + tests: failures and limitations are first-class; native `.blend` files saved by the real-geometry suite | Published report includes failures and limitations next to successful native files; nothing is silently dropped | Reports published with failures + limitations first-class (live report: 0 failures, 3 limitations; real-geometry report: 0 failures, 2 limitations); native `original.blend`/`heldout_a.blend`/`heldout_b.blend` saved alongside | `evidence/benchmark_live_report.json`, `benchmark_real_geometry_report.json`, `*.blend` | VERIFIED |
| LM018-S1 | Scope boundaries | No claim of universal reconstruction based on a single fixture | Scope boundary stated verbatim in docs + register; evaluation uses a fixture *family* (original + held-out), not one fixture | No universal-reconstruction claim; multi-variation evidence only | Boundary stated verbatim in `docs/benchmark.md`, the live report limitation `no-universal-reconstruction-claim` and this register; evidence covers a 3-fixture family, not one fixture | docs + report limitations | VERIFIED |
| LM018-A1 | Acceptance 1 | Run the deterministic suite and a configured live model evaluation when available | Deterministic suite runs in CI (always); live evaluation runs when the endpoint is configured, else recorded unverified | Deterministic suite green; live evaluation run or explicitly unverified with the reason | Deterministic suite green (5 integration + 15 unit tests); live evaluation **run** against the configured endpoint (18 trials, completion_rate 1.000, exit=0) — not left unverified | `02-live-benchmark.log`, `00-baseline.log` | VERIFIED |
| LM018-A2 | Acceptance 2 | Demonstrate held-out variations are not encoded as special-purpose operations | Structural generalization check: held-out operation plans use only the general registry and reuse the original's operation names; generic builder has no per-fixture branching | Held-out variations compose from the same general operations; no special-purpose op or code path | `check_generalization` proves registry-only plans + operation-name reuse; `FixtureBuilder` dispatches solely on general op names (no fixture-id branching); integration tests assert both | core benchmark tests, `crates/backends/src/benchmark.rs` | VERIFIED |
| LM018-A3 | Acceptance 3 | Report baseline and guided results under comparable settings; missing live evaluation remains unverified | Baseline (no provider) and guided (feedback loop + live inspector) arms over the same fixtures/settings; comparison reported | Baseline and guided results reported under comparable settings; unverified live eval stated honestly | Both arms ran over all 3 fixtures × 3 trials under identical loop/policy/budget settings (only the inspector differs): baseline 9 trials 0 inferences, guided 9 trials 2 inferences each with advisory findings; both 100% passed; comparison in the live report | `benchmark_live_report.json`, `02-live-benchmark.log` | VERIFIED |
| LM018-V1 | Verification | `cargo fmt --all -- --check` | evidence log with `exit=N` | exit=0 | exit=0 after `cargo fmt --all` applied to the new files (incl. re-format after `clippy --fix`) | `evidence/03-fmt.log` | VERIFIED |
| LM018-V2 | Verification | `cargo clippy --workspace --all-targets -- -D warnings` | evidence log with `exit=N` | exit=0 | exit=0 after `cargo clippy --fix` (mechanical lints: needless borrows, collapsible if) + manual `&PathBuf`→`&Path` fix | `evidence/04-clippy.log` | VERIFIED |
| LM018-V3 | Verification | `cargo test --workspace` + targeted benchmark tests | evidence logs with `exit=N`; 0 failed | exit=0; 0 failed | workspace: 35 suites ok, 0 failed; targeted: 15 unit + 5 integration green, live test CI-inert skip verified | `evidence/05-test-workspace.log`, `06-targeted.log` | VERIFIED |
| LM018-V4 | Verification | Assignment pack verify (`tools/verify_assignment_pack.py`) | evidence log with `exit=N` | exit=0 | "Pack valid: 34 assignments, ordered dependencies and design checksum" | `evidence/07-pack-verify.log` | VERIFIED |
| LM018-V5 | Verification | CI green for implementation commit and register close-out commit | `gh run watch` + `gh run view` confirmation; evidence log citing run ids | both commits CI-green | implementation `3e172cb` → run 52657122020 green (38 s); register close `9a2c0e1` → run 52657282209 green (34 s); both re-confirmed with `gh run list --commit` during the follow-up. (This row was left PENDING at close-out although both runs were green; corrected here.) | `gh run view` confirmations recorded in Handoff; `evidence/13-ci-render-fix.log` (follow-up run) | VERIFIED |

## Work completed

- Baseline `cargo test --workspace` on the clean tree (`f2ee5ca`): green, 32
  suites ok, 0 failed (`evidence/00-baseline.log`, exit=0).
- Versioned fixture specification authored at
  `fixtures/benchmark/v1/fixture_spec.json` (schema v1): the stepped-housing
  family (original + two held-out variations `heldout_a`/`heldout_b`), each
  with explicit feature dimensions, view alignment, acceptance thresholds and
  an ordered general-operation plan; plus the pre-defined trial protocol
  (min trials, baseline/guided arms, environment-sourced model settings,
  scoring). Defined **before** any evaluation runs (DESIGN.md 16).
- Core benchmark module `crates/core/src/benchmark.rs`: spec types +
  fail-closed validation, the structural generalization check
  (`check_generalization`), acceptance evaluation (`evaluate_acceptance`),
  trial-record + report types (`TrialRecord`/`BenchmarkReport`) and the
  deterministic suite (`run_deterministic_suite`). Registered in
  `crates/core/src/lib.rs`. 15 unit tests green.
- Deterministic integration suite `crates/core/tests/benchmark_spec.rs`:
  loads the real spec, proves generalization holds (A2), proves held-out
  variations reuse the original's operations and differ in data, and
  demonstrates the acceptance evaluator discriminates (known-good passes,
  perturbed known-bad fails) with failures/limitations published. 5 tests
  green.
- Spec-driven real-geometry builder `crates/backends/src/benchmark.rs`
  (`FixtureBuilder`): executes a fixture's ordered general-operation plan
  against a `StagedScene`, dispatching **solely** on the general operation
  name (`mesh.create_cube`, `mesh.create_cylinder`, `object.transform`, the
  three `mesh.boolean_*`, `mesh.array`, `mesh.inspect`) — no per-fixture
  branching, no fixture-id matching (A2 at the builder level). Unknown
  operations are rejected with a structured error (fail loudly). Registered
  in `crates/backends/src/lib.rs`.
- Real-Blender benchmark suite
  `crates/backends/tests/benchmark_hard_surface_real.rs`: builds **every**
  fixture of the family from the spec with the generic builder, verifies the
  real `GeometryMeasurements` against each fixture's acceptance thresholds via
  `evaluate_acceptance`, records a `TrialRecord` per fixture, and publishes
  the native `.blend` files + report (with failures and limitations) to
  `LIBREMODELOR_LIVE_EVIDENCE_DIR`. Skips loudly without Blender (LM-016
  pattern). **Run on Blender 5.3.0**: all 3 fixtures pass acceptance
  (original [0.24, 0.24, 0.35], heldout_a [0.20, 0.20, 0.29], heldout_b
  [0.28, 0.28, 0.40]), 0 failures, 2 published limitations
  (`evidence/01-real-geometry.log`, exit=0; artifacts
  `original.blend`/`heldout_a.blend`/`heldout_b.blend` +
  `benchmark_real_geometry_report.json`).
- Live evaluation `crates/providers/tests/benchmark_live.rs` (env-gated,
  mirrors the LM-014 `feedback_live.rs` pattern): reads the pre-defined trial
  protocol from the versioned spec, probes the endpoint (image_input and
  structured_output must verify), then runs the spec's protocol over the
  family — per fixture, `min_trials_per_fixture` trials of **both** arms
  under identical settings (same loop, same `DimensionPolicy`, same cycle
  budget; only the live `VisualInspector` differs): baseline arm
  `deterministic-no-provider` (zero endpoint calls) and guided arm
  `feedback-loop-visual-inspection` (bounded inferences, advisory findings).
  Each trial starts from the documented initial discrepancy (a
  `mesh.create_cube` whose `size_m` overshoots the fixture block by 10%);
  the deterministic staged backend maps `size_m` to a uniform scale of the
  fixture's acceptance geometry so the numerical evidence drives the
  correction in one cycle. **Run against the configured endpoint**
  (`qwen4-35b-strata`, re-run on the final post-lint-fix code; the first
  run was also green): 18/18 trials completed and passed, completion_rate
  1.000, 18 corrections, 0 interventions, 27 guided visual findings,
  baseline arm 0 inferences, guided arm 2 inferences per trial; report +
  per-trial records + synthetic renders published to the evidence dir
  (`evidence/02-live-benchmark.log`, exit=0, 367.7 s; artifacts
  `benchmark_live_report.json` + 18 record JSONs + 6 render PNGs). 3
  limitations published with the report, including the scope boundary
  ("No claim of universal reconstruction based on a single fixture").

## Verification

All gates run under `timeout --kill-after=5s 580s`; evidence logs in
`evidence/` (git-ignored) end with `exit=N`.

- `cargo test -p libremodeler-core --lib benchmark` — 15 passed, 0 failed
  (exit=0, `06-targeted.log`).
- `cargo test -p libremodeler-core --test benchmark_spec` — 5 passed, 0
  failed (exit=0, `06-targeted.log`); deterministic report published as
  `benchmark_deterministic_report.json`.
- `cargo test -p libremodeler-providers --test benchmark_live` without
  `LIBREMODELOR_PROVIDER_LIVE` — CI-inert skip with explicit message, 0
  failed (exit=0, `06-targeted.log`).
- Baseline `cargo test --workspace` on the clean tree — 32 suites ok
  (exit=0, `00-baseline.log`).
- `cargo test -p libremodeler-backends --test benchmark_hard_surface_real`
  — 1 passed, 0 failed on Blender 5.3.0 (exit=0, `01-real-geometry.log`,
  65.8 s). All 3 fixtures meet acceptance; native files + report published.
- `cargo test -p libremodeler-providers --test benchmark_live` (live,
  configured endpoint) — 1 passed, 0 failed (exit=0,
  `02-live-benchmark.log`, 367.7 s): 18 trials, 18 passed, completion_rate
  1.000, 0 interventions; report + 18 record JSONs + 6 render PNGs
  published.
- `cargo fmt --all -- --check` — exit=0 (`03-fmt.log`).
- `cargo clippy --workspace --all-targets -- -D warnings` — exit=0
  (`04-clippy.log`).
- `cargo test --workspace` — 35 suites ok, 0 failed (exit=0,
  `05-test-workspace.log`).
- `python3 tools/verify_assignment_pack.py` — pack valid (exit=0,
  `07-pack-verify.log`).
- CI for implementation commit `3e172cb`: run 52657122020 green (Rust
  checks on Ubuntu, 38 s; confirmed with `gh run view`).

**Re-run note:** `cargo clippy --fix` (mechanical lints: needless borrows,
collapsible `if`) and a manual `&PathBuf`→`&Path` change touched the new
files after the first tier runs. Both geometry/model tiers were re-run on
the final code and are green with identical outcomes (real-geometry 3/3;
live 18/18); the tier logs and artifacts in `evidence/` are from the final
post-fix runs. The first (pre-fix) runs were also green.

## Decisions and limitations

See "Design decisions" above. Published limitations (in the reports and
`docs/benchmark.md` §5):

1. The live tier drives the feedback loop with a deterministic staged backend
   and synthetic renders; real-geometry reconstruction is the real-Blender
   tier's evidence.
2. Model findings are advisory; promotion is numerical only, so both arms
   share the same numerical trajectory under comparable settings.
3. Scope boundary (verbatim): "No claim of universal reconstruction based on
   a single fixture." Evidence covers a 3-fixture family.
4. CI has no Blender and no endpoint: the real-geometry suite skips (counts
   as *not run*) and the live test is inert by design — both are recorded
   honestly, never as passes.

## Post-close follow-up — render fidelity (user-approved)

After close-out, a follow-up was raised and approved: make the live tier's
expected-extent frame genuinely fixed so the oversized render actually
depicts the part crossing it, raise the render resolution, and add a scale
reference — then re-run to regenerate evidence.

### Corrected framing (investigation record)

The initial concern — "the visual evidence was broken and the model missed
the oversized discrepancy" — was **wrong**. Re-reading all 18 records
round-by-round showed the model flagged the oversized discrepancy in **all
9 guided trials** (round 1) and correctly stated "fits inside" (round 2).
The committed artifacts (report limitations, `docs/benchmark.md`) were
already accurate; nothing needed retraction. The real (smaller) issue: the
render scaled the frame *with* the part, so it could never depict the
"crossing" the inspection task asks about, and the render docstring
("fixed reference") contradicted the code. The fix is a clarity /
doc-accuracy / robustness improvement, not a detection-failure fix.

### Changes (`crates/providers/tests/benchmark_live.rs`, commit `94ad1e8`)

- The expected-extent frame is now truly **fixed** (never scaled); the part
  is drawn scaled (1.0 inside, 1.1 crossing) **first**, frame on top, so the
  frame stays visible where the part crosses it.
- Resolution 64 → 256 px via a design-space mapping (`DESIGN=64`,
  `PX_PER_UNIT=4`). The part geometry (body/step/opening/holes design
  coords) is preserved exactly; only the scaling behavior changed.
- Unlabeled tick ruler (bottom-left margin) as a fixed scale reference.
  Unlabeled on purpose: the renders are schematic and the same schematic
  serves every fixture (fixture id only affects the filename), so metric
  labels would be fixture-inconsistent and dishonest. Absolute dimensions
  remain gated numerically, not visually.
- `INSPECTION_TASK` updated to mention the ruler.
- Three deterministic regression guards (CI-inclusive, not env-gated): the
  oversized render shows part pixels outside the frame, the correct render
  does not, and the frame occupies identical pixels in both states. All
  three would fail against the old frame-scaling code.
- `docs/benchmark.md`: §3.3 (render description + guards), §4 (latest
  results), §5 limitation 1 (schematic, no metric scale).

### Re-run (configured endpoint, model `qwen4-35b-strata`)

18/18 trials completed and passed, completion_rate 1.000, 24 advisory
guided findings, 18 corrections, 0 interventions, 387.05 s, exit=0
(`08-live-benchmark-render-fix.log`). Verified from the 9 record JSONs:
**every oversized round contains at least one finding explicitly describing
the part crossing the frame**, and the correct-state findings describe the
fit. The original close-out artifacts (64×64 renders, 27 findings, 367.7 s)
are preserved under `evidence/pre-render-fix/` (25 files: 18 records +
6 renders + report).

### Gates (follow-up)

| Gate | Result | Evidence |
|---|---|---|
| `cargo fmt --all -- --check` | exit=0 | `09-fmt-render-fix.log` |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit=0 | `10-clippy-render-fix.log` |
| `cargo test --workspace` | 558 passing test lines, 0 failed, exit=0 | `11-test-workspace-render-fix.log` |
| `python3 tools/verify_assignment_pack.py` | pack valid, exit=0 | `12-pack-verify-render-fix.log` |
| CI (commit `94ad1e8`) | run 52671914209 green (40 s, Rust checks Ubuntu) | `13-ci-render-fix.log` |

Staged-geometry and advisory-findings limitations remain (unchanged); the
render-fidelity fix addresses only the frame-scaling / resolution / scale-
reference clarity issue.

## Handoff

Read `assignment.md`, `DESIGN.md` 10.4/14/15-M3/16 and this register. All
requirements, scope boundaries, acceptance criteria and verification gates
are complete with evidence (see the requirement register above and
`evidence/`). Implementation commit `3e172cb` ("LM-018: benchmark unseen
hard-surface tasks"); CI run 52657122020 green (Rust checks on Ubuntu,
38 s; the run annotation is a pre-existing non-fatal Node.js 20
deprecation warning for `actions/checkout@v4`). The original register-only
commit `9a2c0e1` closes the assignment; the post-close render-fidelity
follow-up (implementation `94ad1e8`, CI run 52671914209 green) is recorded
in the section above and closed by this register commit. Next eligible
assignment: the one ordered after LM-018 in the assignment pack.