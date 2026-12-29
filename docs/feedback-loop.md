# Feedback loop: plan → execute → inspect → correct

**Implements:** LM-014 (DESIGN.md sections 3.5, 6.4, 10.3).
**Code:** `crates/core/src/feedback.rs` (loop, seams, policies, record),
`crates/core/src/storage.rs` (record persistence),
`crates/providers/tests/feedback_loop.rs` (full-stack mock tests),
`crates/providers/tests/feedback_live.rs` (opt-in live smoke test).
**Predecessors:** the run engine of LM-005 (`docs/run-state-machine.md`),
the checks and promotion gate of LM-008 (`crates/core/src/checks.rs`),
the workflow of LM-010 (`docs/workflow.md`), the vision service of LM-012
(`docs/visual-observation.md`, ADR 0007) and the planning service of
LM-013 (`docs/planning.md`, ADR 0008).

This document describes the feedback-loop module and is normative for
LM-014 behavior. Scope boundary (assignment, verbatim): "The model cannot
override required checks. Advanced autonomous recovery follows in LM-015."
The loop closes the plan → execute → inspect → correct cycle behind
deterministic seams; composing a concrete backend (e.g. the LM-010 Blender
workflow) behind the execution seam and autonomous recovery beyond
stop-and-record are later steps.

## 1. Placement and arrangement

- The loop lives in `libremodeler_core::feedback`, following the ADR 0007
  placement precedent: orchestration depends on the contract, not on an
  adapter crate. The core never imports backend or provider adapter
  implementations.
- `FeedbackLoop::run` is a pure driver over injected seams; every stage
  (execution, inspection, correction, time) is replaceable, so the loop is
  fully deterministic under test while production uses real adapters
  (`VisualInspector` over the LM-012 service, `SystemClock`).
- No new ADR was needed (module placement and seam design only).

## 2. Budgets

`FeedbackConfig` carries the three budgets the loop enforces:

- `max_iterations` (≥ 1): the maximum number of executed cycles.
- `max_runtime` (optional): wall-runtime from loop start, checked at cycle
  boundaries through the `LoopClock` seam (`SystemClock` in production,
  fakes in tests — the runtime budget never depends on test scheduling).
- `max_inferences` (optional, ≥ 1 when declared): the maximum number of
  image-inspection exchanges. When the budget is exhausted the loop skips
  inspection with a recorded finding and continues on the numerical
  checks; inspection is advisory, so exhausting it never blocks a
  numerical promotion.

A zero iteration budget or a declared zero inference budget is a contract
error (omit the inspector to skip inspection instead).

## 3. Stage seams

- `StagedExecutor::execute` runs one `PlannedAction` against staged state
  and reports the resulting `StagedExecution`: revision, geometry
  measurements and inspection images. Executor failures are recorded as
  `IncompleteReason::ExecutionFailed`, never fatal to the record.
- `ImageInspector::inspect` observes the images and returns an
  `ImageInspection`: advisory findings or — instead of findings — an
  explicit inconclusive verdict. `VisualInspector` implements the seam
  over the LM-012 `VisualObservationService`: observed findings are
  formatted as advisory finding lines; an inconclusive observation is
  recorded as an explicit verdict and is never a pass (DESIGN.md 10.2).
  Inspector failures are recorded as findings; the loop continues on the
  numerical checks.
- `CorrectionPolicy::propose` derives a `CorrectionProposal` (a corrected
  `PlannedAction` with a non-empty rationale and its basis) from a failing
  check report, or declines. The default `DimensionPolicy` rescales the
  named numeric action argument (e.g. `size_m`) by the expected/measured
  extents ratio of a failed *required* dimensions check; anything without
  usable numerical evidence is declined — the loop then waits instead of
  guessing.
- The loop assigns per-cycle action ids (`<template>-i<n>`) to proposed
  action templates and re-validates them; a proposal the core cannot
  validate is a contract fault, never a silently dropped correction.

## 4. Promotion gate and advisory findings

The promotion gate is `checks::decide_promotion` — numerical evidence
only. Inspection findings are recorded and preserved but can never promote
or block a revision (DESIGN.md 6.3/10.2; scope boundary: "The model cannot
override required checks"). An inconclusive observation is a first-class
result: recorded as a finding, never counted as visual acceptance.

## 5. Cycle flow and stop rules

Per cycle, in order:

1. Cancellation check — a cancelled loop ends `Cancelled` with the record
   preserved (DESIGN.md 3.5).
2. Runtime budget check at the cycle boundary.
3. Repeated-action detection: the canonical action fingerprint (operation
   + version + canonical arguments) is compared against all executed
   fingerprints; a repeat stops the loop with `IncompleteReason::
   RepeatedAction` *before* execution (DESIGN.md 3.5: stop on repeated
   changes).
4. Staged execution.
5. Numerical evaluation (`checks::evaluate_plan`) and finding collection.
6. Image inspection within the inference budget.
7. Promotion gate:
   - `Promote` → `Completed` with the accepted revision.
   - `Reject` → regressing-change check first: if the required-pass count
     fell below the best seen, stop with `IncompleteReason::
     RegressingChange` and keep the best; otherwise propose a correction
     (schedule it for the next cycle) or, when none is derivable, end
     `Waiting` with the blocking reasons and record one intervention.

End states (`FeedbackOutcome`): `Completed { accepted_revision,
iterations }`, `Waiting { reason }` (a user decision is required),
`Incomplete { reason }` (iterations exhausted, runtime exhausted, repeated
action, regressing change or execution failure) and `Cancelled { detail }`.
Every end state carries a reason; no state is silent.

## 6. Record and persistence

`FeedbackRecord` is the audit document: config, outcome, every executed
cycle (action, fingerprint, check report, inspection, proposal, cycle
decision), all findings in collection order, the intervention count, the
inference usage, the accepted revision and the best required-pass count.
It carries the contract version the storage migration dispatch expects
(LM-003 pattern) and is persisted through `ProjectStore` at
`feedback/<run_id>/record.json` (`save_feedback_record` /
`load_feedback_record`), with the same path-security rules as the plan
layout. The `feedback` directory is created lazily and is deliberately
not part of the fixed project layout, so existing layouts stay valid.

## 7. Composition scope (LM-014)

The LM-010 workflow remains the one-shot staged path; this module adds no
CLI command and composes no concrete backend behind `StagedExecutor`.
Connecting the loop to a backend (and to LM-013 plans as its action
source) is a later integration step; LM-015 provides engine-level crash
recovery and resume reconciliation, which the connected loop composes with
(see `docs/run-state-machine.md` §8).

## 8. Verification

- A1 (known discrepancy): `a1_known_discrepancy_yields_correction_and_
  completion` — a 1.2 m build against a 1.0 m expectation yields a
  `DimensionPolicy` correction whose corrected argument really reaches the
  executor, and cycle 2 promotes; the undirected variant
  (`a1_undirected_discrepancy_waits_for_user_with_reason`) waits with the
  blocking check named; the inconclusive variant records the verdict
  without ever counting it as a pass.
- A2 (budgets, repetition, regression): iteration/runtime exhaustion,
  repeated fingerprints, regressing changes, executor failure, failed
  required checks without correction, inference-budget capping and
  cancellation each have a dedicated test asserting the exact outcome
  variant and that nothing promotes silently.
- A3 (live run): `crates/providers/tests/feedback_live.rs` — opt-in via
  `LIBREMODELOR_PROVIDER_LIVE=1` (see the file header for the run
  command); records the loop outcome, the intervention count and the
  image evidence under `LIBREMODELOR_LIVE_EVIDENCE_DIR`.
- Full-stack wire behavior: `crates/providers/tests/feedback_loop.rs`
  proves image bytes reach the wire, unreliable observations stay
  inconclusive, the inference budget caps exchanges and a text-only
  provider is never asked to observe.