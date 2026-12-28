# LM-005 — Build the CLI and run state machine

**Milestone**  M0  
**Dependencies**  LM-003, LM-004  
**Design sections**  3.5, 11, 12, 13  
**Status**  Pending

## Objective

Provide deterministic headless project and run commands before AI integration.

## Requirements

- Implement project init, backend inspect, run status and project validate command families with help text.
- Define prepared, planning, executing, inspecting, evaluating, waiting, completed, incomplete, failed and cancelled transitions.
- Persist run events and action IDs, check expected revisions and expose structured output separately from logs.
- Add configurable budgets and cancellation hooks. Document exit codes and command syntax.

## Scope boundaries

No model calls or full crash recovery yet.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- CLI integration tests create and inspect a project and reject illegal transitions.
- Machine-readable output parses as documented and logs do not contaminate it.
- A mock run reaches completion or an explicit failure with persisted events.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-005/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
