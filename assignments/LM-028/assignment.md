# LM-028 — Introduce organic deformation workflows

**Milestone**  M6  
**Dependencies**  LM-022, LM-015  
**Design sections**  7.1, 9.2, 10  
**Status**  Pending

## Objective

Add a bounded organic form workflow using supported Blender operations.

## Requirements

- Evaluate deformation or sculpting operations available through the tested Blender bridge.
- Implement a small composable set with explicit constraints and saved checkpoints.
- Use original shape references and multi-view inspection to assess form.
- Document limitations, including topology and symmetry assumptions.

## Scope boundaries

No promise of automatic production-quality character sculpting.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- A held-out organic fixture is edited through the supported operations.
- Measure relevant bounds and inspect views before and after deformation.
- Report failed or inconclusive form comparisons without automatic acceptance.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-028/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
