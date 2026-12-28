# LM-029 — Evaluate retopology and deformation quality

**Milestone**  M6  
**Dependencies**  LM-028, LM-024  
**Design sections**  7.1, 9.2, 10  
**Status**  Pending

## Objective

Deliver a scoped topology and deformation evaluation workflow.

## Requirements

- Define topology quality metrics appropriate to the target surface and animation.
- Evaluate supported retopology or mesh simplification methods and implement a documented bounded path.
- Preserve the original mesh and inspect sampled poses of the derived result.
- Record cases requiring artist intervention and distinguish metric results from aesthetic review.

## Scope boundaries

Advanced character production and fully automatic retopology remain unproven.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- An original fixture has before/after topology reports and pose previews.
- Tests reject missing required bindings and report excessive deviation.
- Document known failure cases and the supported scope.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-029/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
