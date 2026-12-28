# LM-026 — Implement the second backend vertical slice

**Milestone**  M6  
**Dependencies**  LM-025, LM-015  
**Design sections**  8.3, 10, 11  
**Status**  Pending

## Objective

Prove backend independence with the selected CAD engine.

## Requirements

- Implement discovery and a bounded native parametric modeling workflow from LM-025.
- Preserve native documents, units and feature history where supported.
- Export STEP and inspect conversion results using the selected backend.
- Run shared contract tests plus CAD-specific checks and document gaps.

## Scope boundaries

No rewrite of the core around CAD. The selected engine follows the LM-025 decision.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- A real backend creates, reopens and measures the fixture within declared tolerances.
- Unsupported capabilities fail clearly and do not alter accepted revisions.
- Missing CAD software leaves real integration unverified.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-026/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
