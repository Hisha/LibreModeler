# LM-023 — Add keyframe animation and motion inspection

**Milestone**  M5  
**Dependencies**  LM-022  
**Design sections**  9.3, 10  
**Status**  Pending

## Objective

Animate the articulated fixture with explicit time and interpolation.

## Requirements

- Implement keyframe channels, frame rate, time ranges and interpolation contracts.
- Support transform and joint keyframes on the Blender backend.
- Sample poses and generate inspection previews with revision and time metadata.
- Validate timing, defined joint limits and discontinuities where applicable.

## Scope boundaries

Motion capture, simulation and advanced IK solvers are deferred.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Reopen an animated fixture and verify sampled transforms at known times.
- Reject invalid frame rates and out-of-range keys according to the contract.
- Record inconclusive quality findings separately from deterministic checks.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-023/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
