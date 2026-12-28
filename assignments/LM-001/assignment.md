# LM-001 — Bootstrap the Rust workspace

**Milestone**  M0  
**Dependencies**  None  
**Design sections**  2, 3, 4, 14, 17  
**Status**  Pending

## Objective

Establish the repository foundation and a reproducible Rust build.

## Requirements

- Inspect existing repository instructions and files before changing anything. Preserve unrelated work.
- Create a minimal Rust workspace with a shared core library and CLI binary. Select a stable toolchain and record the choice and minimum supported Rust version.
- Add formatting, lint and test commands, a sensible .gitignore, and Linux-first CI configuration where the repository supports it.
- Record short architecture decisions for workspace boundaries and dependency selection. Document Windows as a target with verification still pending if unavailable.

## Scope boundaries

No AI provider, Blender bridge, GUI or TUI implementation.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- cargo build --workspace and cargo test --workspace pass.
- cargo fmt --all -- --check and cargo clippy --workspace --all-targets -- -D warnings pass.
- A clean checkout can follow the documented setup. Record actual OS and tool versions.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-001/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
