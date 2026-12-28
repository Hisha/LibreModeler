# LM-015 — Harden recovery and revision reconciliation

**Milestone**  M2  
**Dependencies**  LM-003, LM-014  
**Design sections**  7.3, 11, 13  
**Status**  Pending

## Objective

Resume interrupted work without silently repeating side effects.

## Requirements

- Persist action intent and completion records around side effects.
- Reconcile staged artifacts and action IDs on resume. Require user action where the outcome is uncertain.
- Detect external edits by hash and support explicit import or reconciliation.
- Test atomic manifest updates, stale locks and safe cleanup on supported platforms.

## Scope boundaries

Do not silently repair or delete user assets.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Inject interruption before and after backend execution and during manifest writes.
- Verify restart does not duplicate operations or overwrite external edits.
- Corrupt or ambiguous state yields a recoverable diagnostic with preserved evidence.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-015/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
