# LM-001 — Progress

**Status** Complete (2026-12-28)

## Plan

1. Inspect repository instructions, existing files and environment (AGENTS.md, DESIGN.md, assignment.md, README.md, .gitignore, assignment-manifest.json, tools/verify_assignment_pack.py; ran pack verifier; recorded toolchain state).
2. Create a minimal Rust virtual workspace: `crates/core` (shared library `libremodeler-core`) and `crates/cli` (binary `libremodeler`), zero external dependencies for reproducibility.
3. Record toolchain choice (stable; verified with Rust 1.93.1) and MSRV via `rust-version`, `rust-toolchain.toml`, and ADRs under `docs/adr/`.
4. Add Linux-first CI (GitHub Actions) covering fmt, clippy, build, test.
5. Rewrite README.md as a proper project README (status, build/test instructions, platform support, roadmap pointers, development process).
6. Run acceptance checks and save logs plus environment/tool versions under `evidence/`.
7. Update this file with results, decisions, limitations and handoff, then stop.

All plan steps completed.

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| R001 | Requirements | Inspect existing repository instructions and files before changing anything; preserve unrelated work | Inspection | Done; no unrelated files modified | Done; pack files untouched (DESIGN.md checksum re-verified after work by pack verifier) | 00-verify-pack.log | VERIFIED |
| R002 | Requirements | Minimal Rust workspace with shared core library and CLI binary | Inspection + `cargo build --workspace` | Workspace with `crates/core` lib and `crates/cli` bin builds | Virtual workspace; `libremodeler-core` lib + `libremodeler` bin; build exit 0 | 02-build.log | VERIFIED |
| R003 | Requirements | Select a stable toolchain and record the choice and minimum supported Rust version | Inspection | Toolchain + MSRV recorded | `rust-toolchain.toml` (stable + rustfmt/clippy components); `rust-version = "1.93"`; ADR 0002; README prerequisites | rust-toolchain.toml, docs/adr/0002 | VERIFIED |
| R004 | Requirements | Add formatting command | CLI | `cargo fmt --all -- --check` available and passes | exit 0 (after applying `cargo fmt --all`; see Decisions) | 04-fmt.log | VERIFIED |
| R005 | Requirements | Add lint command | CLI | `cargo clippy --workspace --all-targets -- -D warnings` available and passes | exit 0, no warnings | 05-clippy.log | VERIFIED |
| R006 | Requirements | Add test command | CLI | `cargo test --workspace` available and passes | exit 0; 8 tests pass (3 core unit, 5 CLI integration) | 03-test.log | VERIFIED |
| R007 | Requirements | Sensible .gitignore | Inspection | Existing .gitignore covers Rust artifacts and is retained | Pre-existing .gitignore retained unchanged; covers target/, secrets, model weights, evidence policy | .gitignore | VERIFIED |
| R008 | Requirements | Linux-first CI configuration where the repository supports it | Inspection | GitHub Actions workflow present (remote is GitHub); live run pending first push | `.github/workflows/ci.yml` added (fmt, clippy -D warnings, build, test on ubuntu-latest); live CI run not possible without push (not authorized) | .github/workflows/ci.yml | VERIFIED |
| R009 | Requirements | Record short architecture decisions for workspace boundaries and dependency selection | Inspection | ADRs under `docs/adr/` | `docs/adr/0001-workspace-boundaries.md`, `docs/adr/0002-toolchain-and-dependencies.md` | docs/adr/ | VERIFIED |
| R010 | Requirements | Document Windows as a target with verification still pending | Inspection | Platform support documented in README | README platform table: Windows target, verification pending | README.md | VERIFIED |
| R011 | Scope boundaries | No AI provider, Blender bridge, GUI or TUI implementation | Inspection | No such code or dependencies introduced | None; zero external dependencies | Cargo.toml, crates/ | VERIFIED |
| A001 | Acceptance criteria | `cargo build --workspace` passes | CLI | exit 0 | exit 0 | 02-build.log | VERIFIED |
| A002 | Acceptance criteria | `cargo test --workspace` passes | CLI | exit 0 | exit 0; 8/8 tests pass | 03-test.log | VERIFIED |
| A003 | Acceptance criteria | `cargo fmt --all -- --check` passes | CLI | exit 0 | exit 0 | 04-fmt.log | VERIFIED |
| A004 | Acceptance criteria | `cargo clippy --workspace --all-targets -- -D warnings` passes | CLI | exit 0 | exit 0 | 05-clippy.log | VERIFIED |
| A005 | Acceptance criteria | A clean checkout can follow the documented setup; record actual OS and tool versions | CLI + inspection | Setup documented; environment snapshot recorded | README documents prerequisites/commands; environment snapshot recorded; clean-checkout simulation (source copy without target/, .git/, assignments/) passes build, test, fmt, clippy | 01-environment.txt, 07-clean-checkout.log | VERIFIED |
| D001 | Deliverable | `assignment-progress.md` updated with status, decisions, limitations, handoff | Inspection | Updated file | This file | assignment-progress.md | VERIFIED |
| D002 | Deliverable | Verification evidence saved under `assignments/LM-001/evidence/` | Inspection | Logs, environment snapshot, artifact hashes | 8 evidence files saved (see list below); git-ignored per pack .gitignore policy, hashes and reproduction commands recorded here | evidence/ | VERIFIED |
| D003 | User request | Rewrite README.md as a proper project README | Inspection | Project-focused README replacing pack scaffolding text | README.md rewritten: overview, goals, layout, build/test, CI, platform support, roadmap, development process, license status | README.md | VERIFIED |

Note: no owner-approved `assignment.json` contract exists for this assignment (only the pack-level `assignment-manifest.json`), so the standard engineering-discipline workflow applied without EngineeringTools delegation.

## Work completed

- Rust workspace: `Cargo.toml` (virtual manifest, resolver 2, `rust-version = "1.93"`, edition 2024), `Cargo.lock`.
- `crates/core`: `libremodeler-core` library with `APP_NAME`, `version()`, `describe()` and 3 unit tests.
- `crates/cli`: `libremodeler-cli` package producing the `libremodeler` binary; help/version handling with stable exit codes (0 success, 2 usage error); 5 subprocess integration tests asserting exact exit codes with stdout/stderr captured separately.
- `rust-toolchain.toml`: stable channel with rustfmt/clippy components for rustup users.
- `.github/workflows/ci.yml`: Linux-first CI (fmt check, clippy `-D warnings`, build, test on ubuntu-latest).
- `docs/adr/0001-workspace-boundaries.md`, `docs/adr/0002-toolchain-and-dependencies.md`.
- `README.md` rewritten as a project README (user request).
- Evidence saved under `assignments/LM-001/evidence/`: `00-verify-pack.log`, `01-environment.txt`, `02-build.log`, `03-test.log`, `04-fmt.log`, `05-clippy.log`, `06-artifact-hashes.txt`, `07-clean-checkout.log`.

## Verification

All commands run on 2026-12-28 (Ubuntu 26.04.1 LTS, kernel 7.0.0-56-generic, x86_64; Rust/Cargo 1.93.1 distro packages; rustfmt 1.8.0, clippy 0.1.93; Python 3.14.4; git 2.53.0):

| Command | Result |
|---|---|
| `python3 tools/verify_assignment_pack.py` | exit 0 — "Pack valid: 34 assignments, ordered dependencies and design checksum" |
| `cargo build --workspace` | exit 0 |
| `cargo test --workspace` | exit 0 — 8 passed, 0 failed |
| `cargo fmt --all -- --check` | exit 0 (after formatting fixes below) |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0, no diagnostics |
| Clean-checkout simulation (source copy to `/tmp/opencode`, build/test/fmt/clippy) | all four exit 0; temp directory removed afterwards |

Agent-run evidence only; no owner-run or live backend/provider checks were required or attempted (none exist yet).

## Decisions and limitations

- Workspace layout: two crates only (`crates/core`, `crates/cli`); DESIGN.md 3.4 explicitly says not to split crates solely to match the example. Additional crates come with later assignments (ADR 0001).
- Zero external dependencies at bootstrap for reproducible, offline-capable builds; dependencies added later only when needed, with license review per DESIGN.md 3.3 (ADR 0002).
- Toolchain: stable recorded in `rust-toolchain.toml`; verified with distro-packaged Rust 1.93.1; MSRV `rust-version = "1.93"` is the only tested floor (ADR 0002).
- **Blocker resolved mid-task:** `rustfmt`/`clippy` were initially missing (distro Rust packages exclude them; sudo required interactive auth). The user installed `rustfmt` and `rust-clippy` (1.93.1ubuntu1) via apt; both tools then matched rustc 1.93.1.
- The first `cargo fmt --all -- --check` run failed with 4 formatting deviations (missing trailing newlines; one over-width assert). Applied `cargo fmt --all` (formatting-only changes), re-ran all checks: build, 8/8 tests, fmt check and clippy all pass; the debug binary SHA-256 was unchanged by the formatting.
- Evidence directory is git-ignored by the pre-existing pack `.gitignore` (`assignments/*/evidence/*`, only `.gitkeep` tracked). Per the assignment, reproduction commands and hashes are recorded here instead. Artifact hashes (2026-12-28):
  - `target/debug/libremodeler`: `38a48134f86e7a39099f0907a9c098f2f99ded8d429c16ab94966eccb5157bcf`
  - `Cargo.lock`: `f2585dafbf0b57b367b8a17483d2c0e6cb1be4a0c1c7abf4ab453ea6ded2482e`
  - Reproduction: `cargo build --workspace && cargo test --workspace && cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings`
- Limitations / unverified items:
  - CI configuration is added but has never executed (no commit/push authorized in this session; the repository currently has no commits). First verification happens on push.
  - Windows support is documented as a target only; no Windows verification exists.
  - The clean-checkout check used a source copy (no commits exist yet to clone); it exercised the documented commands from a pristine source tree.
  - No git commit was made; all work remains untracked in the working tree, as committing was not authorized.

## Handoff

LM-001 is complete. Next eligible assignment: **LM-002 — Define domain types and versioned contracts** (depends on LM-001).

For the next session:

1. Read `assignments/LM-002/assignment.md`, this progress file's conventions, `DESIGN.md` sections 3 and 7, and `AGENTS.md`.
2. Workspace conventions established here: virtual workspace at the root; members `crates/core` (library) and `crates/cli` (binary `libremodeler`); edition 2024; `rust-version = "1.93"`; zero-dependency policy unless a need is demonstrated (ADR 0002); core must not depend on UI or Blender code (ADR 0001).
3. CI (`.github/workflows/ci.yml`) runs fmt, clippy `-D warnings`, build and test; keep all four green locally before handing off.
4. The user installed `rustfmt`/`rust-clippy` via apt on this machine; they are available system-wide.