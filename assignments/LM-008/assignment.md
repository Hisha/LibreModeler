# LM-008 — Inspect geometry and validate checks

**Milestone**  M1  
**Dependencies**  LM-007  
**Design sections**  7, 10, 11  
**Status**  Pending

## Objective

Return backend measurements and evaluate applicable numerical checks.

## Requirements

- Implement bounds, dimensions, finite-coordinate checks and topology summaries.
- Represent checks with pass, fail, skipped or inconclusive status, values, tolerance and evidence.
- Apply manifold checks only when requested and appropriate to the mesh; record skipped reasons.
- Prevent promotion of a revision that fails a required check.

## Scope boundaries

Advanced self-intersection detection can be deferred with a declared capability gap.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Test known closed, open and invalid mesh fixtures.
- Dimension tests use explicit units and tolerances.
- Required inconclusive checks prevent automatic acceptance.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-008/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
