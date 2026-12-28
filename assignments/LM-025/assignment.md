# LM-025 — Define a CAD workflow and adapter decision

**Milestone**  M6  
**Dependencies**  LM-008, LM-021  
**Design sections**  7.4, 8.3, 10, 18.2  
**Status**  Pending

## Objective

Select a concrete second-backend workflow and document capability boundaries.

## Requirements

- Evaluate a candidate such as FreeCAD against a dimensioned parametric part and STEP delivery.
- Document supported operations, native document ownership, units and conversion losses.
- Define adapter-specific schemas and a shared contract test plan.
- Record the decision and any dependency or licensing constraints before integration.

## Scope boundaries

Evaluation only. Escalate a material architectural change if the candidate cannot satisfy the workflow.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- A decision record names the backend, tested version or evaluation blocker, and rationale.
- A fixture and acceptance tolerances are documented.
- No unsupported feature is represented as portable.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-025/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
