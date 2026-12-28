# LM-011 — Add model provider contracts and local transport

**Milestone**  M2  
**Dependencies**  LM-005  
**Design sections**  5, 13  
**Status**  Pending

## Objective

Connect a configurable local OpenAI-compatible inference endpoint through an adapter.

## Requirements

- Define provider requests, responses, capability descriptors and structured failures.
- Implement configurable endpoint, model identifier, timeouts, cancellation and secret handling.
- Support text and image request payloads and validated structured responses where the endpoint supports them.
- Probe or explicitly verify capabilities. Treat unsupported vision or tool features as unavailable.

## Scope boundaries

No dependency on Qwen4 or any hosted service. Live tests require a configured endpoint.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Use a mock HTTP server to test successful, malformed, timeout and unsupported responses.
- Provide an opt-in live endpoint smoke test without committing credentials.
- Document differences between configured and verified capabilities.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-011/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
