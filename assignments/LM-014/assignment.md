# LM-014 — Connect visual feedback and correction

**Milestone**  M2  
**Dependencies**  LM-010, LM-012, LM-013  
**Design sections**  3.5, 6.4, 10.3  
**Status**  Pending

## Objective

Close the plan, execute, inspect and correct loop.

## Requirements

- Connect staged execution, numerical checks, image inspection and correction proposals.
- Enforce iteration, time and inference budgets and stop on repeated or regressing changes.
- Promote only revisions meeting required checks. Preserve the best accepted revision and all findings.
- Expose waiting, incomplete and cancelled outcomes with reasons.

## Scope boundaries

The model cannot override required checks. Advanced autonomous recovery follows in LM-015.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Inject a known discrepancy and verify a correction proposal or explicit inconclusive outcome.
- Test budget exhaustion, repeated actions and failed required checks.
- Record an opt-in live model run with image evidence and intervention count.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-014/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
