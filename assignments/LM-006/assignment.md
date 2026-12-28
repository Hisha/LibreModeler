# LM-006 — Implement Blender discovery and bridge

**Milestone**  M1  
**Dependencies**  LM-005  
**Design sections**  3.2, 8.2, 13, 14  
**Status**  Pending

## Objective

Launch a controlled Blender background job using a versioned Python bridge.

## Requirements

- Discover a configured executable and report version, bridge compatibility and capabilities.
- Use argument arrays, a project-specific working directory and a structured result channel separate from Blender logs.
- Disable embedded script auto-execution for untrusted files where supported. Set timeouts and clean up owned processes.
- Document tested Blender versions and installation configuration on Linux and Windows.

## Scope boundaries

No persistent worker, arbitrary model-generated Python or network service.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Run an actual Blender health probe and capture its version when Blender is available.
- Test missing executable, malformed bridge response, timeout and nonzero exit.
- Record real integration evidence separately from mock tests. Missing Blender leaves real integration unverified.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-006/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
