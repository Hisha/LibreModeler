# LM-010 — Complete the deterministic Blender vertical slice

**Milestone**  M1  
**Dependencies**  LM-008, LM-009  
**Design sections**  1.3, 8, 10, 12, 15 M1  
**Status**  Pending

## Objective

Deliver a repeatable headless model, inspect and save workflow.

## Requirements

- Connect CLI execution to staged Blender operations, geometry checks and inspection renders.
- Produce a run report containing native file, measurements, images, versions and warnings.
- Add a reproducible original fixture and a documented command sequence.
- Confirm failed checks preserve the previous accepted revision.

## Scope boundaries

No autonomous visual acceptance; this is the deterministic baseline.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- End-to-end real Blender test creates, saves, reopens, measures and renders a fixture.
- Report references resolve and accepted revision hashes match.
- Document how to run the workflow without an AI provider.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-010/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
