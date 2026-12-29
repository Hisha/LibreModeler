# LM-013 — Progress

**Status**  Complete

## Baseline

HEAD `9457c25` (= `origin/main`, LM-012 register close-out), clean tree.
Date 2026-12-29.

Dependencies verified complete: LM-004 (typed versioned operation
registry — `core::registry`: `OperationRegistry::resolve`/`validate_request`/
`validate_arguments`, `standard_definitions()`), LM-011 (provider contract —
`core::provider`: `ProviderAdapter`, capability gating, structured output,
wire adapter in `libremodeler-providers`), LM-012 (visual observation —
`core::vision`: `ObservationImage` with typed `ImageId`/role/view/sha256,
image loading with path containment + checksum verification, outcome model).

Environment: the owner-provided local OpenAI-compatible endpoint
(`http://192.168.10.25:8091/v1`, model `qwen4-35b-strata`, no API key) is
live (LM-012 verified it multimodal + json_schema capable). Endpoint
configuration is supplied via runtime environment variables only and is
never committed to source (LM-011 R005 rule carries over). A live planning
smoke test is optional for this assignment (no acceptance criterion
requires it) but was attempted and recorded honestly.

## Objective

Translate task goals into bounded, validated plans (DESIGN.md 3.5, 5.3, 6,
7.3): represent user constraints, inferred assumptions, step dependencies
and expected revisions; supply relevant capability schemas, evidence and
images within configurable context budgets; validate model-proposed
operations before execution and request clarification on consequential
ambiguity; persist plans and summaries with references to authoritative
constraints and evidence. Scope boundary (verbatim): "One planning agent is
sufficient. Multi-agent scheduling is deferred." LM-014 (connect the
plan–execute–inspect–correct loop) depends on this assignment, so the
execution-loop wiring is explicitly out of scope here.

## Design decisions (routine choices within DESIGN.md 3.5, 5.3, 6, 7.3)

1. **Home — new `core::plan` module** (`crates/core/src/plan.rs`), not a
   separate crate. ADR 0007 precedent (LM-012): planning contracts are
   shared domain contracts and the service depends only on core types
   (`ProviderAdapter`, `OperationRegistry`, `ObservationImage`,
   `EvidenceRef`, `CancellationToken`). No new ADR needed — the placement
   rule is established.
2. **Proposal transport — prompt-based JSON instructions + strict local
   validation, always** (no `ResponseSchema` attachment for planning).
   Rationale: `SchemaKind::Object` in the LM-011 contract is deliberately
   fail-closed ("unknown members are rejected") and has no free-form
   variant; operation `arguments` are arbitrary JSON at proposal time, so
   a strict proposal schema cannot express them without changing the
   LM-011 schema contract (cross-assignment surgery, not authorized
   here). Safety does not depend on endpoint structured output: the
   service parses strictly by hand and validates every step against the
   operation registry (the authoritative arguments gate). LM-012's
   local-validation-always pattern is preserved;
   `structured_output_requested` is reported `false` with this rationale
   documented in `docs/planning.md`.
3. **The model proposes; the core validates** (DESIGN.md 3.5: "The core
   owns transitions and validates model proposals. The model cannot
   directly mark a task complete or bypass a mandatory check.").
   `PlanningService` never executes anything; validated plans are
   documents for the orchestrator (LM-014). An empty `steps` array is
   rejected (`NoSteps`): zero operations would amount to marking the task
   complete without doing anything — the model must use the clarification
   path instead when nothing is justifiable.
4. **Dependencies and cycles** (A001): `depends_on` may reference later
   steps (the list order is presentation; execution order is
   topological), but the dependency graph must be acyclic — cycles and
   unknown dependencies are rejected. Self-dependency is a cycle.
5. **Expected revisions** (R001, A001): each `PlannedStep` carries an
   optional `expected_revision`; if pinned it must equal the plan's
   `base_revision` (only the base revision is known at plan time;
   dependency-produced revisions are unknown until execution). The
   service fills `Some(base_revision)` for dependency-free steps and
   `None` for dependent steps. Stale-revision detection (DESIGN.md 5.3
   "checking revision consistency" on resume): `Plan::check_revision_
   consistency(current)` rejects plans whose `base_revision` differs from
   the current project revision.
6. **Context budgeting** (R002, A002): priority order — goal + user
   constraints + assumptions are mandatory and never trimmed (A002:
   constraints retained); evidence references are never silently dropped
   (capped by count, every reference recorded as included or omitted —
   A002: evidence references retained); capability schemas (operation
   descriptions + input schemas from the registry) are token-budgeted;
   images are count-budgeted (`max_images`). Token estimation is the
   deterministic heuristic `ceil(bytes/4)`, documented as an estimate,
   never a measurement (LM-012 precedent). Image token cost is endpoint-
   specific and deliberately not estimated. `ContextRecord` persists what
   was supplied (DESIGN.md 5.3: "Record what was supplied to each
   inference step").
7. **Persistence** (R004): `ProjectStore` gains `plans/<plan_id>/plan.json`
   and `plans/<plan_id>/summary.json` with save/load methods mirroring the
   run-record pattern (validate, project-ownership check, atomic writes,
   id-mismatch rejection). `PLANS_DIR` is created lazily and deliberately
   NOT added to `LAYOUT_DIRS` — existing stores keep passing `validate()`
   (no migration needed for an additive feature). New persisted contract
   shapes get v1 fixtures per `docs/contract-compatibility.md` §3.
8. **Contracts carry ownership** (RunRecord pattern): `Plan` and
   `PlanSummary` carry `project_id` + `run_id` so storage can enforce
   project isolation and plans are grounded to their owning run
   (DESIGN.md 3.5).
9. **Typed ids**: `PlanId`, `PlanStepId`, `ConstraintId`, `AssumptionId`
   added to `id.rs` via the established `typed_id!` macro (ImageId
   precedent). Summary references to authoritative constraints use
   `ConstraintId`s (R004: "references to authoritative constraints").
10. **Image reuse**: planning-context images reuse LM-012's
     `ObservationImage`; the vision module's image loader (path containment,
     size caps, checksum verification) is extracted as a `pub(crate)`
     helper shared by both services, preserving LM-012 behavior exactly
     (guarded by the existing vision tests, re-run green).
11. **Bounds**: `MAX_PLAN_STEPS = 32` (DESIGN.md 6.4: "Plan a bounded set
     of operations") and `MAX_SUMMARY_FINDINGS = 32` (DESIGN.md 3.5:
     "Keep a bounded history"). Both contract-enforced with dedicated tests.

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|----|--------------------|--------------------|---------------------|----------|--------|----------|--------|
| R001 | Requirements | Represent user constraints, inferred assumptions, step dependencies and expected revisions | Unit tests + contract inspection | `Plan` contract carries user constraints (authoritative, typed ids), inferred assumptions (explicitly model-generated), steps with `depends_on` and `expected_revision`; validated on construction | `Plan` carries `constraints: Vec<UserConstraint>` (typed `ConstraintId`, caller-owned, carried through unchanged), `assumptions: Vec<Assumption>` (typed `AssumptionId`, model-generated, merged with deterministic collision-checked ids), `steps: Vec<PlannedStep>` with `depends_on` + `expected_revision` (pin rule: dependency-free steps pin `base_revision`, dependent steps pin `None`; model-proposed `expected_revision` keys rejected as Malformed); `Plan::validate` + `check_revision_consistency` enforce the contract | `02-test-workspace.log` (62 `plan` unit tests incl. contract validation, pin rule, stale-revision rejection) | COMPLETE |
| R002 | Requirements | Supply relevant capability schemas, evidence and images within configurable context budgets | Unit tests on `assemble_context` + service request capture | `ContextBudget` (tokens/images/evidence counts) configurable; assembly includes goal+constraints+assumptions always, evidence refs recorded included/omitted, registry operation schemas token-budgeted, images count-budgeted; `ContextRecord` persists what was supplied | `ContextBudget::try_new(max_tokens, max_images, max_evidence)`; `assemble_context` keeps goal+constraints+assumptions mandatory (never trimmed even under a tiny budget), count-caps evidence (every ref recorded included-or-omitted, never silently dropped), fits capability schemas greedily in registry order by the `ceil(bytes/4)` estimate (stops at first non-fit), count-caps images in declared order; `ContextRecord` (budget, estimate, supplied/omitted lists) persisted with the plan and asserted on the wire | `02-test-workspace.log` (assembly tests: tiny-budget mandatory material, omitted-evidence recording, greedy capability fit, image cap); wire assertions in `planning_service.rs` | COMPLETE |
| R003 | Requirements | Validate model-proposed operations before execution and request clarification on consequential ambiguity | Unit tests + integration tests (mock provider) | Every proposed step validated against the `OperationRegistry` (unknown operation, invalid arguments, cycles, unknown/duplicate step refs) before a plan is produced; malformed/untrusted responses yield `Rejected` never a plan; model clarification requests surface as `NeedsClarification` for the user | Strict parser (exact top-level keys `{clarification, assumptions, steps}`, exact step keys, `arguments` object required) collects ALL reasons; `validate_steps` checks the registry (unknown operation → `UnknownOperation`, schema/version failures → `InvalidArguments`) and the step graph (unknown dependency, self-dependency, duplicate ids, cycles via iterative DFS); empty `steps` → `Rejected(NoSteps)` (the model cannot mark the task complete); valid `clarification` takes precedence → `NeedsClarification` with question + reason; unreliable finishes (`length`/`content_filter`/`tool_calls`, empty content) → `Rejected(UnreliableResponse)`; the service never executes | `02-test-workspace.log` (parser + validation + outcome tests; wire tests in `crates/providers/tests/planning_service.rs`) | COMPLETE |
| R004 | Requirements | Persist plans and summaries with references to authoritative constraints and evidence | Storage round-trip tests + fixtures | `ProjectStore` saves/loads `Plan` and `PlanSummary` (`plans/<plan_id>/plan.json`, `summary.json`) with project-ownership and id checks; `PlanSummary` references constraints by `ConstraintId` and evidence by `EvidenceRef`; v1 fixtures round-trip canonically | `save_plan`/`load_plan`/`save_plan_summary`/`load_plan_summary` mirror the run-record pattern (validate, manifest project-ownership check, `check_file_stem` id safety, contract-version check with migration dispatch, atomic write, content-vs-requested id mismatch rejection); `PlanSummary` carries goal, current revision, typed `ConstraintId`/`AssumptionId` references, pending steps (without arguments), bounded findings (≤ 32) and full `EvidenceRef`s; `PLANS_DIR` not in `LAYOUT_DIRS` (additive; existing stores keep passing `validate()`); v1 fixtures `plan.json`/`plan_summary.json` round-trip canonically | `02-test-workspace.log` (17 storage tests incl. 4 new plan tests; 11 fixture tests incl. new `lm013_plan_fixtures_round_trip`) | COMPLETE |
| A001 | Acceptance criteria | Tests reject unknown operations, invalid arguments, stale revisions and cyclic plans | Unit tests (core) + integration tests (providers) | Each of the four cases produces a structured rejection/stale error with a dedicated test | Unknown operation (`mesh.create_cube`) → `Rejected(UnknownOperation)`; invalid arguments (`radius_m: "five"`) → `Rejected(InvalidArguments)`; stale revision → `check_revision_consistency` rejects `base_revision != current` (ContractError) and dependent-step pins rejected by `Plan::validate`; cycle (two steps depending on each other) → `Rejected(CyclicDependency)` with the cycle path in the detail; all four covered both at unit level and over the wire with the real adapter | `02-test-workspace.log` (unit: unknown op / bad args / stale pin / cycle / self-cycle / unknown dep / duplicate ids; wire: `unknown_operation_is_rejected`, `invalid_arguments_are_rejected`, `cyclic_plan_is_rejected`, plus stale-pin unit tests) | COMPLETE |
| A002 | Acceptance criteria | Context trimming retains user constraints and evidence references | Unit tests on `assemble_context` with over-budget inputs | All user constraints present in the assembly regardless of budget; every supplied evidence reference appears in included or omitted (never silently dropped); record documents both | Tiny-budget test (2 tokens): goal + all constraints + all assumptions still present in full; evidence beyond `max_evidence` recorded in full as omitted (reference preserved verbatim); `ContextRecord.constraints_supplied`/`evidence_included`/`evidence_omitted` document both sides; wire test asserts the constraint statement reaches the request text | `02-test-workspace.log` (assembly tests incl. `mandatory_material_survives_a_tiny_budget`, omitted-evidence recording) | COMPLETE |
| A003 | Acceptance criteria | A mock planner produces a valid plan and a malformed response fails safely | Integration tests over the std TcpListener mock server with the real adapter | Valid proposal JSON → `Planned` with registry-validated steps; malformed JSON / schema violations / empty steps → `Rejected` with structured reasons, no plan, no panic | 11 full-stack tests over the std TcpListener mock server with the real `OpenAiCompatibleAdapter`: valid 2-step proposal → `Planned` (registry-validated steps, service-assigned expected revisions, deterministic execution order, one request on the wire, no `response_format` attached); free text / unknown top-level key / unknown operation / invalid arguments / cycle / `length` finish → `Rejected` with structured reasons and no plan; clarification → `NeedsClarification`; provider 500 → `PlanningError::Provider(Server)`; text-only adapter + declared images → `PlanningError::ImagesWithoutImageInput` with zero requests sent; image bytes verified on the wire as an exact data URL with labels | `02-test-workspace.log` (`planning_service.rs`: 11 tests) | COMPLETE |
| D001 | Deliverable | `assignment-progress.md` maintained throughout | Inspection | Register updated with plans, actual results, decisions, limitations and handoff | this file | — | COMPLETE |
| D002 | Deliverable | Evidence saved under `assignments/LM-013/evidence/`; no credentials recorded | Inspection | Numbered logs ending `exit=N`; fixture artifacts for the live run; grep for credential-like strings clean; evidence dir git-ignored (only `.gitkeep` tracked) | Logs `00`–`07` + `artifacts/plan.json` saved; every log ends `exit=0`; git grep for endpoint/credential strings clean in source (endpoint IP appears only in progress registers per LM-011 precedent — environment baseline documentation, no credential exists); `planning_live.rs` reads configuration exclusively via `ProviderConfig::from_env`; evidence dir git-ignored (`git check-ignore` confirmed; only `.gitkeep` tracked) | `06-scope-boundary.log`, `07-config-hygiene.log` | COMPLETE |
| D003 | Deliverable | Work committed and pushed; CI checked | Inspection | Commits pushed to `origin/main` (authorized); CI green on implementation SHA | Implementation commit `015d54d` pushed to `origin/main`; CI run 52517445876 **success** (fmt ✓, clippy ✓, build ✓, test ✓ — 36 s; CI clippy introduced no new lints, first run passed); close-out commit cites this run id | `08-ci.log` | COMPLETE |

## Work sequence

- [x] Read `DESIGN.md` (3.5, 5.3, 6, 7.3), `AGENTS.md`, this assignment;
      inspect LM-004/011/012 evidence and the existing core modules.
- [x] Write this register (In progress) with plan and requirement rows.
- [x] Core: `PlanId`/`PlanStepId`/`ConstraintId`/`AssumptionId` in
      `id.rs`; shared image loader extracted from `vision.rs`;
      `crates/core/src/plan.rs` (contracts, context assembly, step
      validation, planning service, unit tests) — 62 unit tests green.
- [x] Storage: plan + summary save/load in `ProjectStore`; v1 fixtures
      `plan.json`, `plan_summary.json` + fixture/storage tests — 17
      storage + 11 fixture tests green.
- [x] Integration tests in `crates/providers` (real adapter + std
      TcpListener mock server): valid plan, malformed responses, unknown
      operation, invalid arguments, cycle, clarification, image gate —
      11 tests green.
- [x] Optional live planning smoke test (opt-in, env-gated): skip path
      loud + exit 0; the first live run against the owner-provided
      endpoint yielded a valid plan (4096-token budget); the evidence
      re-run passed again (`05-live-planning.log`, 7.7 s).
- [x] Docs: `docs/planning.md` (transport rationale, budget policy,
      revision-pinning rule, acceptance-criterion map, limitations).
- [x] Run fmt/clippy/test + assignment-pack verifier; capture evidence
      `00`–`07` (all exit 0).
- [x] Close the register (Complete) with CI run ids; two-commit
      close-out; report and stop.

## Decisions and limitations

1. **Prompt-based JSON validated live.** The configured endpoint produced
   a valid plan on the first attempt (fully specified goal, 4096-token
   budget for the reasoning model; ~4.8 s). The model echo
   `qwen4-35b-a3b-ud-q4_k_xl` differs from the requested alias
   `qwen4-35b-strata` (endpoint-side alias resolution); it is recorded
   verbatim as provenance, never asserted equal to the request (LM-012
   precedent).
2. **Strictness over leniency in the parser.** Markdown fences,
   surrounding prose or unexpected keys are `MalformedResponse` rejections
   with structured reasons, not best-effort parses. The system
   instructions state "exactly one JSON object, with no surrounding
   text", and the live endpoint complied. If a future endpoint wraps
   proposals in fences, that is a recorded rejection to investigate —
   never a silent relaxation (DESIGN.md 3.5: the core validates; a
   lenient parser would move the trust boundary into the provider).
3. **The live test asserts `Planned`, not "any outcome".** A configured
   endpoint with a fully specified, unambiguous goal must yield a plan; a
   rejection or clarification there fails the test (not a silent skip).
   This is one goal, one endpoint, one run: plan quality on arbitrary or
   ambiguous goals is unmeasured here and belongs with LM-014 integration.
4. **The token figure is an estimate.** `ceil(bytes/4)` is a documented
   heuristic, not a tokenizer measurement; image token cost is endpoint-
   specific and deliberately not estimated (LM-012 precedent).
5. **`PLANS_DIR` is additive.** It is not part of `LAYOUT_DIRS`, so
   existing project layouts stay valid with no migration; the directory
   appears lazily on the first plan save.
6. **Windows is unverified for this code** like the rest of the workspace;
   path handling uses the existing core validators and canonicalization,
   but no Windows CI runner exists.
7. **CI toolchain is newer than the local one.** CI installs
   `dtolnay/rust-toolchain@stable` (clippy 1.101 at LM-012's run); the
   local toolchain is 1.93.1. Local gates (`clippy -D warnings`) are
   therefore a necessary but not sufficient check; CI remains the
   authority (LM-012 lesson). No rustup is available locally to pre-check
   newer lints.

## Handoff

Read `assignment.md` and this register. LM-013 is implemented, tested
(62 core unit + 17 storage + 11 fixture + 11 full-stack mock-server tests,
plus an opt-in live smoke test that passed against the owner-provided
endpoint), documented (`docs/planning.md`), committed (`015d54d`) and
CI-green (run 52517445876). The planning contract
(`libremodeler_core::plan`) is ready for orchestration: LM-014 may wire
`PlanningService` into the run state machine — plans are documents with a
deterministic `execution_order()`, rejections are structured, and
`Plan::check_revision_consistency` is the resume gate (DESIGN.md 5.3).
The execute/inspect/correct loop, clarification delivery to the user and
any multi-agent scheduling are LM-014+ scope. Do not start LM-014 without
an explicit instruction.