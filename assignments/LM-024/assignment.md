# LM-024 — Validate animated asset delivery

**Milestone**  M5  
**Dependencies**  LM-021, LM-023  
**Design sections**  9.2, 9.3, 10, 15 M5  
**Status**  Pending

## Objective

Export and verify a simple rigged animation.

## Requirements

- Extend supported export to preserve the rig and animation where the format permits.
- Compare sampled poses and timing after re-import using declared tolerances.
- Record conversion losses and retain editable native data.
- Use visual review for deformation quality and preserve uncertainty.

## Scope boundaries

Character-quality deformation remains a separate evaluation.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- A rigged fixture performs a specified motion and re-imports successfully.
- Check time range, hierarchy and sampled pose deviations.
- Unsupported animation features generate explicit warnings or failure for mandatory requirements.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-024/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
