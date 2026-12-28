# LM-021 — Implement export and re-import checks

**Milestone**  M4  
**Dependencies**  LM-010, LM-019, LM-020  
**Design sections**  7.4, 8, 10, 15 M4  
**Status**  Pending

## Objective

Deliver validated portable assets with conversion reports.

## Requirements

- Implement GLB export first and advertise other formats only when tested.
- Record units, axes, material and dependency conversions and known losses.
- Re-import exports into an isolated workspace for applicable geometry and material checks.
- Write outputs to new paths by default and preserve native source files.

## Scope boundaries

FBX, STL and STEP require separate capability and fidelity evaluation.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Round-trip an original textured fixture and compare supported measurements.
- Test unsupported features and failed exports without overwriting existing files.
- Reports distinguish native source, export and re-import evidence.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-021/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
