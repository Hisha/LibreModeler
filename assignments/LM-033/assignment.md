# LM-033 — Verify platform portability and packaging

**Milestone**  M7  
**Dependencies**  LM-021, LM-031, LM-032  
**Design sections**  4, 14.3, 15 M7  
**Status**  Pending

## Objective

Prepare reproducible Linux and Windows builds and installation guidance.

## Requirements

- Test paths, process cleanup, project locks and manifests on supported operating systems.
- Document Blender and model prerequisites and dependency licensing.
- Build platform packages or reproducible release archives without bundling unapproved dependencies.
- Publish a verified compatibility matrix including untested combinations.

## Scope boundaries

Do not claim Windows release support based only on cross-compilation.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Run the shared suite on Linux and Windows where available.
- Verify installation and a headless Blender smoke test on each claimed platform.
- Mark Windows unverified if no Windows environment is available.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-033/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
