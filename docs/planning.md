# Planning and context management

**Implements:** LM-013 (DESIGN.md sections 3.5, 5.3, 6, 7.3).
**Code:** `crates/core/src/plan.rs` (contracts, context assembly, strict
parser, service), `crates/core/src/plan/tests.rs` (unit tests),
`crates/providers/tests/planning_service.rs` (full-stack mock tests),
`crates/providers/tests/planning_live.rs` (opt-in live smoke test).
**Predecessors:** the provider contract of LM-011
(`docs/provider-contract.md`, ADR 0006) and the visual observation
service of LM-012 (`docs/visual-observation.md`, ADR 0007).

This document describes the planning module and is normative for LM-013
behavior. Scope boundary (assignment, verbatim): "One planning agent is
sufficient. Multi-agent scheduling is deferred." The service translates a
task goal into a bounded, validated plan; it never executes the plan.
Connecting plans to the execute/inspect/correct loop is LM-014.

## 1. Placement and arrangement

- The contracts and service live in `libremodeler_core::plan`, following
  the ADR 0007 placement precedent: orchestration depends on the contract,
  not on an adapter crate. No new ADR was needed (module placement only).
- `PlanningService` holds an `Arc<dyn ProviderAdapter>`. The model
  proposes; the core validates (DESIGN.md 3.5). Every proposal passes
  strict local parsing and registry validation before a plan exists, and
  a plan that fails any gate is a rejection with structured reasons,
  never a partial or unvalidated plan.
- Plans are documents for the orchestrator: `Plan::execution_order()`
  yields the deterministic step order (dependencies before dependents,
  ties broken by proposal order), but this module contains no executor.

## 2. Input contract

A `PlanningRequest` carries the caller-owned inputs:

- `plan_id`, `project_id`, `run_id`: caller-assigned deterministic
  identifiers (retries are deterministic);
- `goal`: the task goal; must not be empty;
- `base_revision`: the project revision the plan is built against;
- `constraints`: authoritative `UserConstraint`s (typed `ConstraintId` +
  statement); the model may not edit them;
- `assumptions`: previously recorded `Assumption`s (typed
  `AssumptionId` + statement) — seeded context, never authoritative
  (DESIGN.md 6.2);
- `evidence`: `EvidenceRef`s relevant to the goal;
- `images`: `ObservationImage` declarations (LM-012 shapes), loaded and
  checksum-verified under the caller-provided image directory;
- `budget`: a `ContextBudget` (`max_tokens`, `max_images`,
  `max_evidence`);
- `max_output_tokens`: the response token budget.

Construction validates ids, duplicates, capacities, evidence references
and the budget; `plan()` re-validates defensively because fields are
public (LM-011/012 pattern).

## 3. Context assembly and budgets (DESIGN.md 5.3)

Assembly supplies the inference within the configurable budget and
records what was actually supplied (`ContextRecord`, persisted with the
plan):

- **Mandatory, never trimmed:** the goal, every user constraint and every
  assumption. Even a budget too small for them all includes them in full
  (acceptance criterion A002).
- **Evidence:** count-capped by `max_evidence`; references beyond the cap
  are recorded in full as omitted — never silently dropped.
- **Capability schemas:** the registry's operation definitions are
  rendered and fitted greedily in registry order into the estimated token
  budget; inclusion stops at the first non-fit and the remainder is
  counted as omitted.
- **Images:** count-capped by `max_images`, in declared order; ids beyond
  the cap are recorded as omitted.
- The token figure is an estimate (`ceil(bytes/4)`), documented as such —
  never a measurement.

## 4. Images and trust boundaries

- If the request declares images the provider cannot see, planning fails
  with `PlanningError::ImagesWithoutImageInput` **before any filesystem
  access or exchange**: declared visual context is never silently dropped
  (the LM-012 A3 guarantee, extended to planning).
- Every image that will be sent is loaded and verified (containment,
  size cap, SHA-256) via the shared LM-012 loader before the exchange. A
  load failure is `PlanningError::Setup` — fail-closed, because a
  silently missing reference would weaken every step grounded in it.

## 5. Proposal transport: prompt-based JSON, always

Proposals are prompt-based JSON with strict local validation. No
`ResponseSchema` is ever attached for planning, and
`PlanProviderInfo::structured_output_requested` is always `false`:

- the LM-011 schema contract (`SchemaKind::Object`) is deliberately
  fail-closed with no free-form variant, while operation `arguments` are
  arbitrary JSON at proposal time — a planning schema would either under-
  specify arguments or require changing the LM-011 contract, which is
  cross-assignment surgery this assignment does not authorize;
- the system instructions state the exact JSON shape and the ground rules
  (registered operations only, dependencies acyclic, assumptions as
  statements, clarification instead of guessing);
- the response is parsed strictly and locally (section 6); anything
  outside the contract is a rejection, never a best-effort plan.

## 6. Parsing and validation (acceptance criterion A1)

The proposal text must be a single JSON object with top-level keys drawn
from exactly `{clarification, assumptions, steps}`:

- a valid `clarification` takes precedence over everything else (the
  planner asks the user instead of guessing);
- `steps` is an array of 1..=`MAX_PLAN_STEPS` (32); each step carries
  `step_id`, `operation`, `arguments` (a required JSON object),
  optional `version` and `depends_on`. An `expected_revision` key is
  rejected: **the planner assigns expected revisions, never the model** —
  a dependency-free step pins the plan's base revision; a dependent step
  pins nothing (the revision it produces is unknown until execution);
- `assumptions` carries at most `MAX_PROPOSED_ASSUMPTIONS` (8) statement
  objects; exact duplicates of recorded assumptions are skipped and ids
  are generated deterministically.

Every problem is collected (one exchange reports everything wrong). After
parsing, `validate_steps` checks the proposal against the operation
registry (unknown operation, unpinned multi-version operations, invalid
arguments, unsupported versions) and the step graph (unknown dependency,
self-dependency, duplicate step ids, cycles via iterative DFS). Any
failure yields `PlanOutcome::Rejected` with structured
`RejectionReason`s; a plan is emitted only when every gate passed and
the final `Plan::validate()` succeeded (fail-closed).

Stale revisions are a contract-level matter: `base_revision` is carried
through the plan, and a resumed run re-checks consistency with
`Plan::check_revision_consistency(current)` (DESIGN.md 5.3) before acting
on a plan.

## 7. Outcomes

`PlanOutcome` has three variants, each a safe landing:

- `Planned(Box<Plan>)` — a validated plan;
- `NeedsClarification(Box<ClarificationOutcome>)` — the model asked one
  focused question and why it matters (DESIGN.md 6.4);
- `Rejected(Box<PlanRejection>)` — with `RejectionKind`s covering
  malformed responses, unknown operations, invalid arguments, unknown or
  cyclic dependencies, duplicate step ids, missing steps, step-count and
  assumption-capacity overflow, and unreliable responses.

An empty `steps` proposal is rejected (`NoSteps`): the model cannot mark
the task complete — clarification is the escape hatch for goals it cannot
serve. An unreliable finish (`length`, `content_filter`, `tool_calls`) or
missing content rejects whatever the text contains: a truncated proposal
is not a proposal. Exchange failures surface as `PlanningError::Provider`
(the `ProviderFailure` propagates unchanged).

## 8. Persistence (DESIGN.md 5.3: "checkpoint and summarize")

`ProjectStore` persists plans additively under `plans/<plan_id>/`:

- `plan.json` — the full plan, including the `ContextRecord` of what was
  supplied and the provider provenance of the exchange;
- `summary.json` — a `PlanSummary`: goal, current revision, typed
  constraint/assumption references, pending steps (without arguments —
  the plan is the execution source; the summary is the state view),
  bounded findings (at most `MAX_SUMMARY_FINDINGS`, 32) and full evidence
  references.

Save/load mirror the run-record pattern: validate, ownership check
against the manifest's project id, file-stem safety for ids, contract
version check with migration dispatch, atomic writes, and content-vs-
requested id mismatch rejection. `PLANS_DIR` is deliberately not part of
`LAYOUT_DIRS`: existing project layouts stay valid (the directory is
created lazily on the first plan save).

## 9. Verification

```sh
cargo test -p libremodeler-core --lib plan        # unit tests (contracts,
                                                  # assembly, parser, service)
cargo test -p libremodeler-core --test storage    # plan persistence
cargo test -p libremodeler-core --test fixtures   # canonical v1 fixtures
cargo test -p libremodeler-providers --test planning_service  # over the wire
```

Acceptance criteria map:

- **A1** (unknown operations, invalid arguments, stale revisions, cyclic
  plans rejected): `plan/tests.rs` unit tests and
  `planning_service.rs` integration tests.
- **A2** (context trimming retains user constraints and evidence
  references): `plan/tests.rs` assembly tests — mandatory material kept
  under a tiny budget; omitted evidence recorded in full.
- **A3** (mock planner produces a valid plan; malformed response fails
  safely): `plan/tests.rs` mock-adapter tests and
  `planning_service.rs` wire tests.

Fixtures: `fixtures/contracts/v1/plan.json` and `plan_summary.json`
(canonical serde form, round-trip tested in `crates/core/tests/fixtures.rs`).

## 10. Limitations

- One planning agent; multi-agent scheduling is deferred (assignment
  scope boundary).
- The token figure is a bytes-based estimate, not a tokenizer
  measurement.
- Plans are documents: execution, the execute/inspect/correct loop and
  clarification delivery to the user are LM-014's scope.