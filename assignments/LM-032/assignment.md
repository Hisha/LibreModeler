# LM-032 — Build the desktop project interface

**Milestone**  M7  
**Dependencies**  LM-005, LM-014, LM-015, LM-021  
**Design sections**  12.1, 12.4, 12.5  
**Status**  Pending

## Objective

Provide a desktop GUI for project and evidence management.

## Requirements

- Evaluate Rust GUI options for Linux and Windows and record the choice.
- Implement project setup, reference viewing, task controls and rendered previews.
- Display validation findings and compare revisions using shared services.
- Support keyboard navigation and clear errors. Document accessibility limitations.

## Scope boundaries

A full interactive 3D viewport is deferred.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Exercise GUI flows against a mock run and a real local workflow where available.
- Verify cancellation and pending decisions use the same core behavior as CLI.
- Record manual platform testing and unresolved UI issues.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-032/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
