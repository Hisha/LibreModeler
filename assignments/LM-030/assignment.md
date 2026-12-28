# LM-030 — Add optional authenticated remote workers

**Milestone**  M6  
**Dependencies**  LM-015, LM-010, LM-013  
**Design sections**  4.2, 13, 18.2  
**Status**  Pending

## Objective

Support explicitly configured remote execution for bounded backend jobs.

## Requirements

- Document and implement a versioned authenticated job protocol with explicit endpoints.
- Transfer only approved artifacts, verify hashes and enforce resource and size limits.
- Support cancellation, timeout and reconciliation after disconnect.
- Keep local execution fully functional without a remote worker.

## Scope boundaries

Optional deployment feature. No public listener by default or mandatory controller.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Test authentication failure, corrupted transfers, cancellation and reconnect.
- A configured worker runs a real bounded job or reports an explicit unavailable capability.
- Document network exposure and credentials handling.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-030/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
