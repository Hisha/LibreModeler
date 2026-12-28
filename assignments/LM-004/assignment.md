# LM-004 — Implement operation registry and mock backend

**Milestone**  M0  
**Dependencies**  LM-002  
**Design sections**  3, 7, 8, 14  
**Status**  Pending

## Objective

Prove the backend boundary with a deterministic mock.

## Requirements

- Define adapter lifecycle, health, capabilities, execute, inspect, render, export and cancellation contracts.
- Implement a typed operation registry with versioned schemas, validation and capability checks.
- Build a mock adapter for controlled success, failure, cancellation and unsupported capabilities.
- Ensure rejected operations do not change accepted state. Keep engine names out of core contracts.

## Scope boundaries

Mock renders and measurements must be labeled synthetic; no Blender compatibility claim.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Run shared backend contract tests against the mock.
- Test unknown operations, invalid inputs, missing capabilities and stale revision rejection.
- Demonstrate that namespaced extensions can be described without core importing adapter code.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-004/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
