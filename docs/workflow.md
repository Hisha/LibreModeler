# Deterministic Blender workflow

**Implements:** LM-010 (DESIGN.md sections 1.3, 8, 10, 12, 15 — the M1
vertical slice).
**Code:** `crates/backends/src/workflow.rs` (orchestration),
`crates/cli/src/main.rs` (`run workflow`).
**CLI surface:** `docs/cli.md` section 3.6.
**Bridge and checks:** `docs/blender-setup.md`.

This document is normative for the repeatable headless model → inspect →
save workflow and records **how to run it without an AI provider**. The
workflow is the deterministic baseline of milestone M1: a fixture is built
with staged Blender operations, saved, reopened, measured, rendered and
promoted to an accepted revision only when every required geometry check
passes. No model, prompt or provider is involved at any step.

## 1. Prerequisites

- **A Blender executable.** The workflow resolves it from the
  `--blender` flag, then the `LIBREMODELOR_BLENDER` environment variable,
  then `PATH` (see `docs/blender-setup.md`). If no executable is found, the
  run fails with a clear invalid-input error *before* any run state is
  written, so a missing Blender never leaves partial state behind.
- **An initialized project** (section 2, step 1). The workflow refuses to
  run against an uninitialized project directory.
- The `libremodeler` binary, built with `cargo build --release` (the Python
  bridge is embedded into the binary at build time).

## 2. Command sequence

The full sequence is four commands. It is deterministic: the same fixture
and the same Blender version produce byte-identical native files and
images, so the recorded SHA-256 digests are reproducible.

```sh
# 1. Initialize a project (id/name default to the directory name).
libremodeler project init --project ./my-project --id my-project

# 2. Run the deterministic workflow. Builds a unit cube, saves, reopens,
#    measures, renders seven inspection views and promotes the revision.
#    Progress logs go to stderr; the run report is the stdout JSON document.
libremodeler run workflow --project ./my-project

# 3. Inspect the persisted run (state, budget, revision chain, events).
libremodeler run status --project ./my-project --run run-000001

# 4. Validate the whole project (manifest, revision records, digests).
libremodeler project validate --project ./my-project
```

Useful `run workflow` flags (full reference in `docs/cli.md` section 3.6):

```sh
# A different fixture, size and render geometry, on an explicit executable:
libremodeler run workflow \
  --project ./my-project \
  --blender /usr/local/bin/blender \
  --fixture cube --size 1.0 \
  --width 256 --height 192 --device cpu
```

Fixtures: `cube` (a closed unit mesh), `open_plane` (an open mesh that
fails the `dimensions`/`manifold` checks) and `nonfinite_cube` (a mesh with
a non-finite coordinate that fails the `bounds` and `finite_coordinates`
checks). The latter two are reproducible *rejection* fixtures: they
demonstrate the promotion gate and the preservation of the previous
accepted revision (section 5).

## 3. On-disk layout

Each accepted run materializes artifacts under the project root. Run
records and reports live under `runs/`; accepted revisions live under
`revisions/` (see `docs/project-storage.md` for the base layout):

```text
project/
  project.json
  revisions/
    rev-000001.json                    revision record (contract document)
    rev-000001/
      scene.blend                      native file (the accepted revision)
      views/
        front.png  back.png  left.png  right.png
        top.png    bottom.png  perspective.png
  runs/
    run-000001/
      run.json                         run record
      run_state.json                   run state cache
      events.jsonl                     append-only event log
      report.json                      the run report (section 4)
      work/
        scene.blend                    staged candidate scene
        <per-job bridge diagnostics>
```

Every path recorded in the report is project-relative, so report references
resolve from the project root. The native file's SHA-256 is the accepted
revision hash; it is recorded in the report, the revision record and the
persisted revision artifact, and all three agree.

## 4. The run report

`runs/<run-id>/report.json` (also the single stdout JSON document of
`run workflow`) carries everything the assignment requires — native file,
measurements, images, versions and warnings:

- **outcome** — `accepted` or `rejected`;
- **revision** — when accepted: the revision id, its hash, the project-relative
  native file, the parent revision and the seven inspection renders, each
  with its path, SHA-256, pixel size, device, camera pose, framing, settings
  and lighting rig;
- **measurements** — bounds, dimensions, vertex/edge/face counts,
  non-finite coordinate count, boundary/nonmanifold/loose edge and vertex
  counts and connected-component count, collected by `mesh.inspect` after
  the scene was reopened from disk (`scene_reopened: true`);
- **checks** — one result per evaluated check (`bounds`, `dimensions`,
  `finite_coordinates`, `manifold`, `self_intersection`) with status,
  measured/expected values and reason;
- **versions** — app version, contract version, bridge protocol version and
  the probed Blender version;
- **warnings** — non-blocking warnings (e.g. the skipped
  `self_intersection` check, a declared capability gap);
- **blocking_reasons** — one entry per required fail/inconclusive check when
  rejected; empty when accepted;
- **previous_accepted_revision** — the revision this run built on, so a
  rejection can be traced against the last accepted state.

The persisted `report.json` is byte-identical to the serialization of the
report the command returns.

## 5. Failed checks preserve the accepted revision

The promotion gate is conservative: a candidate revision is promoted only
when **every required check passes**. If any required check fails or is
inconclusive, the run is `rejected`:

- nothing is copied, rendered or saved as a revision;
- the previous accepted revision is left byte-identical (its native file and
  record are untouched);
- the run is persisted `failed` with `current_revision` still pointing at the
  previous accepted revision, and the report records the blocking reasons.

This is exercised end to end by the real-Blender test
`failed_check_preserves_previous_accepted_revision`: an accepted cube run
followed by a rejected `nonfinite_cube` run leaves exactly one revision and
an unchanged native file.

## 6. Running without an AI provider

The workflow above is the no-AI-provider path: it uses only the deterministic
Blender bridge, the geometry-check evaluator and the project store. There is
no model download, no prompt, no network call and no provider credential at
any step. The `backend inspect` command lists the compiled-in backends; at
this milestone the only backend the core engine drives is the synthetic mock,
while `run workflow` drives the real Blender runtime directly through the
staged-operation bridge. Either way, the command sequence in section 2 runs
fully offline on a machine with a Blender executable installed.

## 7. Verification

The workflow is covered by:

- `crates/backends/src/workflow.rs` unit tests (report round-trip, id
  sequencing, fixture and config builders);
- `crates/backends/tests/workflow_real.rs` — real-Blender acceptance tests
  (end-to-end create → save → reopen → measure → render → report; failed-check
  revision preservation; missing-Blender reporting). These skip loudly when no
  Blender executable is available; a skip counts as *not run* for assignment
  evidence;
- `crates/cli/tests/commands.rs` — the `run workflow` CLI surface (usage
  errors, missing project/Blender envelopes, real-Blender happy path).

Run them with the repository checks:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
timeout --kill-after=5s 580s cargo test --workspace
```

The real-Blender tests require a configured environment (section 1); in CI,
where no Blender executable is present, they skip and the deterministic unit
and mock-backed tests still run.