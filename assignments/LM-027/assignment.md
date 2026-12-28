# LM-027 — Validate cross-backend asset conversion

**Milestone**  M6  
**Dependencies**  LM-026, LM-021  
**Design sections**  7.4, 8.3, 10  
**Status**  Pending

## Objective

Transfer a derived CAD asset to Blender with explicit fidelity reporting.

## Requirements

- Define source and derived artifact links and unit or axis conversion metadata.
- Implement a supported conversion path for the selected fixture.
- Report lost parametric history, tessellation settings and other unsupported properties.
- Validate dimensional deviation against task-specific tolerances.

## Scope boundaries

Bidirectional parametric editing is outside this task.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- A fixture transfers into Blender and retains source provenance.
- Tests catch unit mismatch and unsupported required features.
- No lossless round-trip claim is made for a mesh conversion.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-027/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
