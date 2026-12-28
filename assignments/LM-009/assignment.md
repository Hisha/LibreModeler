# LM-009 — Render reproducible inspection views

**Milestone**  M1  
**Dependencies**  LM-007, LM-008  
**Design sections**  6.3, 8.2, 10  
**Status**  Pending

## Objective

Produce traceable orthographic and perspective inspection images.

## Requirements

- Implement front, side, top and perspective cameras with deterministic framing rules.
- Record camera pose, projection, render settings, revision and image hashes.
- Expose configurable resolution and CPU/GPU renderer settings without requiring a GPU.
- Return artifacts and structured failures through the backend contract.

## Scope boundaries

Photorealistic rendering and automated visual judgments are later work.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- A real Blender fixture produces all requested views and metadata.
- Tests verify image dimensions, camera metadata and revision association.
- Missing or failed renders cannot be reported as successful visual inspection.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-009/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
