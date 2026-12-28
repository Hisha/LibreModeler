# LM-034 — Complete release acceptance and security review

**Milestone**  M7  
**Dependencies**  LM-018, LM-024, LM-027, LM-029, LM-031, LM-032, LM-033  
**Design sections**  13, 14, 15 M7, 16, 19  
**Status**  Pending

## Objective

Assess the integrated release against documented quality and recovery criteria.

## Requirements

- Review trust boundaries, path handling, secrets, subprocesses and network configuration.
- Run representative hard-surface, animation and recovery acceptance scenarios.
- Audit reports for unsupported features, unresolved defects and reproducibility.
- Publish release notes, known limitations, setup and troubleshooting guidance.
- If remote execution is included in the release, also verify LM-030 acceptance evidence.

## Scope boundaries

Release publication and external distribution require separate user authorization.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Record actual test commands, versions, results and evidence for claimed capabilities.
- Required failures prevent release acceptance. Unavailable environments remain unverified.
- Verify project portability and recovery using copied fixtures.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-034/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
