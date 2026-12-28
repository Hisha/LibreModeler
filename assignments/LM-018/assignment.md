# LM-018 — Benchmark unseen hard-surface tasks

**Milestone**  M3  
**Dependencies**  LM-014, LM-015, LM-016, LM-017  
**Design sections**  10.4, 14, 15 M3, 16  
**Status**  Pending

## Objective

Demonstrate useful generalization with repeated trials.

## Requirements

- Version original fixtures and held-out variations with dimensions, view alignment and acceptance thresholds.
- Define trial count, baseline, model settings and scoring before running the evaluation.
- Record completion, dimensions, visual findings, corrections, time and human interventions.
- Publish failures and limitations alongside successful native files and reports.

## Scope boundaries

No claim of universal reconstruction based on a single fixture.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Run the deterministic suite and a configured live model evaluation when available.
- Demonstrate held-out variations are not encoded as special-purpose operations.
- Report baseline and guided results under comparable settings. Missing live evaluation remains unverified.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-018/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
