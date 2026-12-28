# LM-020 — Add UV and texture validation

**Milestone**  M4  
**Dependencies**  LM-019  
**Design sections**  9.1, 10, 11  
**Status**  Pending

## Objective

Support basic UV generation and texture-based deliverables.

## Requirements

- Implement a documented initial UV method and track UV layer assignments.
- Validate missing UVs and report overlap or out-of-range coordinates when relevant to the task.
- Track texture dependencies and color spaces in portable projects.
- Define baking capability and report unsupported procedural material conversions.

## Scope boundaries

Advanced baking may be scheduled separately if not required for the initial method.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Test UV generation on original simple fixtures and save/reopen.
- Missing UVs fail when a requested texture deliverable requires them.
- Relocated project fixtures resolve relative texture paths.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-020/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
