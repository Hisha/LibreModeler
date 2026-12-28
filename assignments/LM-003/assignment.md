# LM-003 — Implement portable project storage

**Milestone**  M0  
**Dependencies**  LM-002  
**Design sections**  6, 11, 13  
**Status**  Pending

## Objective

Create and reopen projects with safe manifests and immutable revision records.

## Requirements

- Implement a versioned project manifest, relative artifact paths, hashes and project initialization.
- Write manifests atomically where supported and protect concurrent writers with a documented locking strategy.
- Add migration dispatch and clear rejection of unknown future versions.
- Validate paths against traversal and symlinks or junctions where supported. Keep secrets and machine paths outside portable content.

## Scope boundaries

Full crash reconciliation and external edit handling arrive in LM-015.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Create, reopen and validate a project using temporary test directories.
- Tests exercise corrupt manifests, path escape attempts, conflicting writers and failed writes.
- Revision records retain parent IDs and hashes across reopen.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-003/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
