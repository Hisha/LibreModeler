# LM-016 — Expand hard-surface operations

**Milestone**  M3  
**Dependencies**  LM-007, LM-008, LM-015  
**Design sections**  7, 8.2, 10  
**Status**  Pending

## Objective

Provide general operations for composing dimensioned mechanical parts.

## Requirements

- Add supported booleans, bevels, modifiers and array patterns with explicit preconditions.
- Preserve object IDs and record modifier application and topology changes.
- Expose capability gaps and numerical failure diagnostics for difficult boolean inputs.
- Use general operations rather than a dedicated fixture generator.

## Scope boundaries

No full CAD constraint solver or promise of solid-kernel precision.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Construct a stepped housing with an offset opening and mounting pattern from operations.
- Verify dimensions, expected openings and pattern positions with documented tolerances.
- Test invalid or degenerate inputs without changing the accepted revision.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-016/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
