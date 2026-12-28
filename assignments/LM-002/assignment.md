# LM-002 — Define domain types and versioned contracts

**Milestone**  M0  
**Dependencies**  LM-001  
**Design sections**  3, 5, 6, 7, 8, 11  
**Status**  Pending

## Objective

Define the shared types used across core, providers and backends.

## Requirements

- Model project, run, revision, object, reference, action and artifact IDs with explicit ownership and serialization.
- Define units in meters, right-handed Z-up coordinates, transforms and validation of finite numeric values.
- Define typed operation requests/results, capability descriptors, structured errors and evidence references.
- Version persisted and external contracts. Publish representative fixtures and document compatibility rules.

## Scope boundaries

No engine-specific types in core; schemas may evolve before release through explicit versioning.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Round-trip representative contracts through serialization.
- Reject invalid IDs, non-finite numbers, unsupported versions and invalid operation arguments with structured errors.
- Tests cover unit conversion and coordinate conventions.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-002/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
