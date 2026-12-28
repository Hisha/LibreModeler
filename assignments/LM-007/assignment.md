# LM-007 — Add composable Blender mesh operations

**Milestone**  M1  
**Dependencies**  LM-006  
**Design sections**  7, 8.2  
**Status**  Pending

## Objective

Create and edit simple meshes through validated operations.

## Requirements

- Implement primitives, transforms and object identity operations with explicit units and coordinate spaces.
- Support basic composition such as parent relationships and joining where applicable.
- Execute against staged native files, save successful revisions and reopen them.
- Reject invalid arguments before modifying accepted files and report affected IDs.

## Scope boundaries

No specialized object generator or arbitrary Python execution.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Real Blender tests create a dimensioned cylinder and transformed objects, save and reopen.
- Verify object IDs, transforms and dimensions within declared test tolerances.
- Invalid operations leave the accepted revision hash unchanged.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-007/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
