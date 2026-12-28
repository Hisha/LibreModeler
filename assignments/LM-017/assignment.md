# LM-017 — Interpret dimensioned references and aligned views

**Milestone**  M3  
**Dependencies**  LM-009, LM-012, LM-016  
**Design sections**  6, 10  
**Status**  Pending

## Objective

Use known dimensions and aligned views to constrain hard-surface tasks.

## Requirements

- Import raster references with hashes, view labels, scale and dimension provenance.
- Represent explicit, inferred and unknown constraints and detect conflicting inputs.
- Implement aligned silhouette comparison where projection and scale are known.
- Record assumptions for occluded features and request clarification when necessary.

## Scope boundaries

Automatic OCR and arbitrary drawing interpretation are not required.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Use original reference fixtures with known camera and scale metadata.
- Test misalignment, missing scale and conflicting dimensions.
- Uncalibrated comparisons are marked inconclusive and never establish absolute dimensions.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-017/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
