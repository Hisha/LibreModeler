# LM-019 — Implement material intent and Blender shading

**Milestone**  M4  
**Dependencies**  LM-016  
**Design sections**  9.1, 10  
**Status**  Pending

## Objective

Create portable material intent with backend-specific shader realization.

## Requirements

- Model base color, roughness, metallic, normal maps and assignments with explicit color spaces.
- Resolve image references safely and report missing dependencies.
- Translate supported intent to Blender materials and record unsupported features.
- Keep material revisions traceable independently of base geometry.

## Scope boundaries

Advanced shader graphs and automatic texture creation are deferred.

## Work sequence

1. Read `DESIGN.md`, `AGENTS.md` and this assignment. Inspect existing code and dependency evidence.
2. Record a brief implementation plan in `assignment-progress.md`. Resolve routine implementation choices within the design.
3. Implement the requirements in small, testable changes. Preserve unrelated work.
4. Run the applicable checks below and capture actual commands, results and artifacts under `evidence/`.
5. Update `assignment-progress.md` with status, decisions, limitations and the next handoff. Stop after this assignment unless the user explicitly requests continued execution.

## Acceptance criteria

- Blender integration tests assign materials and reopen the native file.
- Test missing textures, invalid ranges and color-space metadata.
- Render a material inspection fixture with recorded settings.

## Verification and evidence

Run the applicable repository checks, including `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` once the workspace exists. Add the targeted tests needed for the criteria above. Run real backend or provider checks only in a configured environment. Record missing prerequisites as unverified or blocked, with the exact reason.

Save test logs, relevant reports and generated fixture artifacts in `assignments/LM-019/evidence/`. Large generated assets may be excluded from Git with documented reproduction commands and hashes. Never record credentials or private endpoint secrets.

## Completion rules

Mark complete only when required criteria have evidence. If a required live test cannot run, record the remaining blocker and leave the assignment incomplete. Continue independent work only if its own dependencies are satisfied. Escalate changes to architectural requirements or destructive actions to the user. Routine tests and changes within this assignment are already authorized.
