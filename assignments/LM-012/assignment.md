# LM-012 — Implement visual observation service

**Milestone**  M2  
**Dependencies**  LM-009, LM-011  
**Design sections**  5.1, 6, 10  
**Status**  Pending

## Objective

Ground model observations in references and generated render images.

## Requirements

- Support a native multimodal provider or a separately configured vision provider through the same observation contract.
- Pass actual images with identifiers and view metadata. Validate structured observations and retain image provenance.
- Represent discrepancy region, uncertainty and suggested action without treating confidence as measurement.
- Return inconclusive when images are missing, incompatible or insufficient.

## Scope boundaries

No universal reconstruction or guaranteed image similarity.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Contract tests verify image payloads and observation validation.
- A live vision smoke test compares a known reference/render pair and records evidence when configured.
- A text-only provider cannot pass autonomous visual acceptance.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-012/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
