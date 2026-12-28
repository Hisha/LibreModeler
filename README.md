# LibreModeler

LibreModeler is a standalone, local-first, vision-enabled application for
creating, editing, inspecting, validating, and exporting 3D models and
animations. It coordinates AI models and modeling engines, maintains project
state, and uses visual and geometric evidence to guide iterative work.

The application core is written in Rust. Blender is the first modeling
backend, integrated through a Python bridge. Linux and Windows are the target
platforms.

> **Status: early development (milestone M0).** This repository currently
> contains the master design ([DESIGN.md](DESIGN.md)), a dependency-ordered
> assignment plan ([assignments/](assignments/)), and a bootstrapped Rust
> workspace. No modeling functionality is available yet. See
> [Roadmap](#roadmap) below.

## Goals

- Create previously unseen 3D assets by composing general modeling operations
  and constraints.
- Make visual inspection and geometric checks part of the task loop.
- Work with interchangeable AI providers and modeling backends.
- Run locally without a hosted AI service when suitable local components are
  available.
- Preserve editable project files, provenance, checkpoints, and evidence.

## Repository layout

```text
Cargo.toml            Rust workspace manifest (members: crates/core, crates/cli)
crates/core/          libremodeler-core: shared application core (library)
crates/cli/           libremodeler-cli: command-line entry point (bin: libremodeler)
docs/adr/             Architecture decision records
.github/workflows/    CI configuration
adapters/             (planned) backend bridges, e.g. Blender Python adapter
schemas/              (planned) versioned external contracts
fixtures/             (planned) original test assets and references
assignments/          Development assignments, progress and evidence
tools/                Repository maintenance scripts
DESIGN.md             Master design document (source of direction)
AGENTS.md             Repository-wide instructions for coding agents
```

## Building and running

### Prerequisites

- A stable Rust toolchain (1.93 or newer; verified locally with Rust/Cargo
  1.93.1 on Ubuntu 26.04 LTS).
  - With [rustup](https://rustup.rs): the included `rust-toolchain.toml`
    selects the stable channel and the `rustfmt` and `clippy` components
    automatically.
  - Note: some distribution Rust packages ship without `rustfmt`/`clippy`.
    Install them separately (on Ubuntu: `sudo apt install rustfmt
    rust-clippy`) or use rustup, otherwise the formatting and lint checks
    below cannot run.
- No other prerequisites for the current milestone. Blender and a local AI
  endpoint are external prerequisites for later assignments only (LM-006
  onward) and are not bundled with this repository.

### Commands

| Purpose | Command |
|---|---|
| Build | `cargo build --workspace` |
| Test | `cargo test --workspace` |
| Format check | `cargo fmt --all -- --check` |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` |
| Run the CLI | `cargo run --bin libremodeler -- --help` |

The CLI currently provides only `--help` and `--version` with stable exit
codes (0 success, 2 usage error). Modeling commands arrive with later
assignments.

### Continuous integration

[GitHub Actions](.github/workflows/ci.yml) runs the formatting check, clippy
(with `-D warnings`), build and test steps on Ubuntu. This is the Linux-first
CI configuration; Windows verification is pending (see below).

## Platform support

| Platform | Status |
|---|---|
| Linux (Ubuntu 26.04, Rust 1.93.1) | Verified for the LM-001 checks |
| Windows | Target platform; verification pending |
| macOS | Not a target |

Per the design, Windows release readiness requires actual Windows testing and
documented results. Until then, Windows support is planned, not verified.

## Roadmap

Development proceeds through milestones M0–M7:

- **M0** — Architecture and contracts: workspace, domain types, project
  storage, operation registry, mock backend, CLI. *(LM-001 complete; more in
  progress.)*
- **M1** — Blender vertical slice: bridge, mesh operations, measurement,
  save/reopen, inspection renders.
- **M2** — AI planning and mandatory vision: provider integration, visual
  inspection, correction loop.
- **M3** — Iterative hard-surface modeling with correction budgets and
  unseen-shape evaluation.
- **M4** — Materials, UVs and asset delivery.
- **M5** — Rigging and animation.
- **M6** — Organic workflows and additional backends.
- **M7** — Interfaces (TUI/GUI), packaging and release hardening.

The full dependency-ordered plan lives in
[assignments/](assignments/) and [assignment-manifest.json](assignment-manifest.json).

## Development process

- [DESIGN.md](DESIGN.md) is the master design and source of direction;
  architectural changes are reviewed there.
- Each development task is an assignment under `assignments/LM-xxx/` with
  `assignment.md` (scope and acceptance criteria), `assignment-progress.md`
  (status and handoff) and an `evidence/` directory for verification
  artifacts. Evidence files are git-ignored by default; reproduction commands
  and hashes are recorded in the progress file.
- Coding agents follow [AGENTS.md](AGENTS.md).
- `python3 tools/verify_assignment_pack.py` validates the assignment pack
  structure (design checksum, ordering, required files).

## License

LibreModeler is distributed under the MIT License. See [LICENSE](LICENSE)
for the full text.

Copyright (c) 2026 LibreModeler contributors.