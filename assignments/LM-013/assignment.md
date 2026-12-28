# LM-013 — Build planning and context management

**Milestone**  M2  
**Dependencies**  LM-004, LM-011, LM-012  
**Design sections**  3.5, 5.3, 6, 7.3  
**Status**  Pending

## Objective

Translate task goals into bounded, validated plans.

## Requirements

- Represent user constraints, inferred assumptions, step dependencies and expected revisions.
- Supply relevant capability schemas, evidence and images within configurable context budgets.
- Validate model-proposed operations before execution and request clarification on consequential ambiguity.
- Persist plans and summaries with references to authoritative constraints and evidence.

## Scope boundaries

One planning agent is sufficient. Multi-agent scheduling is deferred.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Tests reject unknown operations, invalid arguments, stale revisions and cyclic plans.
- Context trimming retains user constraints and evidence references.
- A mock planner produces a valid plan and a malformed response fails safely.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-013/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
