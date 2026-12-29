# Command-line interface

**Implements:** LM-005 (DESIGN.md sections 11.3, 12.2, 13); LM-010 adds
`run workflow` (DESIGN.md M1 vertical slice).
**Code:** `crates/cli/src/main.rs`, `crates/backends/src/workflow.rs`.
**Run lifecycle:** `docs/run-state-machine.md`.
**Workflow:** `docs/workflow.md`.
**Contract rules:** `docs/contract-compatibility.md`.

This document is normative for the LM-005 command surface: command syntax,
exit codes, and the exact shapes of the structured output. The CLI is
deterministic and headless. The LM-005 backend commands operate on the
synthetic mock (DESIGN.md 8.3), so their backend results are synthetic; the
LM-010 `run workflow` command (section 3.6) instead drives a real Blender
runtime headlessly and is the deterministic baseline described in
`docs/workflow.md`.

## 1. Output channels and separation

- **stdout** carries exactly one structured JSON value per command
  invocation (one line). This is the machine-readable channel.
- **stderr** carries diagnostics, logs and usage errors only.
- The two channels never mix: a command that logs to stderr still emits
  parseable JSON on stdout, and usage errors (exit 2) leave stdout empty.

## 2. Exit codes

| Code | Meaning | stdout | stderr |
|------|---------|--------|--------|
| 0 | Success | JSON result (or help text) | empty (except help on stderr for `--help`-style errors, which do not exist at M0) |
| 1 | Operational error (invalid project, missing run, illegal transition, unknown backend, ...) | JSON error envelope | `error: <detail>` diagnostic |
| 2 | Usage error (unknown command, unknown option, missing required option, extra positional) | empty | `error: <detail>` plus help text |

The operational error envelope (DESIGN.md 11.4 error categories) is:

```json
{"category": "invalid_input", "detail": "human-readable reason"}
```

`category` is one of `invalid_input`, `unsupported_version`,
`missing_capability`, `backend_failure`, `resource_exhausted`, `cancelled`,
`internal_fault`.

## 3. Commands

Global options: `-h`, `--help` (print help, exit 0) and `-V`, `--version`
(print `LibreModeler <name> <version>`, exit 0). Invoking the binary with no
arguments prints the top-level help and exits 0.

### 3.1 `project init`

```text
libremodeler project init [--project <path>] [--id <id>] [--name <name>]
```

Initializes a project at `--project <path>` (default `.`). `--id` and
`--name` default to the target directory's name. Identifiers follow the
LM-002 token rules (non-empty, at most 128 characters, no whitespace or
control characters).

Success output (exit 0):

```json
{"project_id": "demo", "name": "demo", "root": "/abs/path/to/demo"}
```

Re-initializing an existing project is an operational error (exit 1,
category `invalid_input`).

### 3.2 `project validate`

```text
libremodeler project validate [--project <path>]
```

Validates project storage and contract integrity (manifest, revision files,
run records and event streams; see `docs/project-storage.md`).

Success output (exit 0):

```json
{"valid": true}
```

Failure output (exit 1) — note the envelope is nested, because the command
itself succeeded in producing a verdict:

```json
{"valid": false, "error": {"category": "invalid_input", "detail": "..."}}
```

### 3.3 `backend inspect`

```text
libremodeler backend inspect [<id>]
```

Without `<id>`, lists all compiled-in backends (exit 0):

```json
{"backends": [{"backend_id": "mock", "backend_version": "0.1.0",
  "display_name": "Mock backend", "synthetic": true,
  "capabilities": [{"contract_version": 1, "operation": "mesh.create_cylinder",
    "description": "...", "idempotent": false}]}]}
```

With a known id (`mock`), inspects that backend (exit 0) under the
`backend` key with the same object. An unknown id is an operational error
(exit 1, category `invalid_input`).

`synthetic: true` marks backends whose output is not real geometry
(DESIGN.md 8.3 scope boundary).

### 3.4 `run status`

```text
libremodeler run status [--project <path>] [--run <id>]
```

Without `--run`, summarizes every run in the project (exit 0):

```json
{"runs": [{"run_id": "run-1", "state": "completed",
  "actions_executed": 2, "last_event_seq": 9}]}
```

With `--run`, reports one run (exit 0):

```json
{"run_id": "run-1", "project_id": "demo", "state": "completed",
 "base_revision": "rev-000000", "current_revision": "rev-000002",
 "actions_executed": 2,
 "budget": {"max_actions": null, "max_runtime_secs": null},
 "last_event_seq": 9, "cancellation_requested": false,
 "events": [ ... ]}
```

- `state` is a run state from `docs/run-state-machine.md`.
- `current_revision` is `null` until an action produced a revision.
- Budget limits render with explicit `null`s when unbounded.
- `events` is the persisted run event stream (section 4).
- A missing project or run is an operational error (exit 1).

### 3.5 `run cancel`

```text
libremodeler run cancel --project <path> --run <id>
```

The externally visible cancellation hook (DESIGN.md 12.2, 13.2). Writes the
durable `cancel` marker — a runner executing the run in another process
observes it at its next check point — and transitions the persisted run
state to `cancelled` from any non-terminal state.

Success output (exit 0):

```json
{"run_id": "run-1", "state": "cancelled", "cancellation_requested": true}
```

Idempotent on already-cancelled runs (same output, exit 0). Cancelling a
run in any other terminal state (`completed`, `incomplete`, `failed`) is an
illegal transition: operational error (exit 1, category `invalid_input`).
`--run` is required; omitting it is a usage error (exit 2).

LM-005 has no run-start command: runs are created and driven by the core
engine (covered by `crates/core/tests/run.rs` and
`crates/backends/tests/run_engine_mock.rs`), and the CLI observes, reports
and cancels them.

### 3.6 `run workflow`

```text
libremodeler run workflow [OPTIONS]
```

The deterministic headless model → inspect → save workflow (LM-010; the
DESIGN.md M1 vertical slice). It builds a fixture with a staged Blender
operation, saves it, reopens and measures it, evaluates the geometry check
plan and promotes the revision only when every required check passes. No AI
provider is involved — this is the deterministic baseline. The end-to-end
command sequence and the on-disk layout are documented in
`docs/workflow.md`; this section is normative for the command surface.

Options:

| Flag | Meaning | Default |
|------|---------|---------|
| `--project <path>` | Project root to run against | `.` |
| `--blender <path>` | Blender executable; otherwise resolved via `LIBREMODELOR_BLENDER`, then `PATH` | resolved |
| `--fixture <kind>` | Fixture to build: `cube`, `open_plane`, `nonfinite_cube` | `cube` |
| `--size <meters>` | Fixture size in meters | `1.0` |
| `--width <pixels>` | Inspection render width | `256` |
| `--height <pixels>` | Inspection render height | `192` |
| `--device <cpu\|gpu>` | Render device | `cpu` |

Progress logs go to stderr (inside the workflow); the structured run report
is the single stdout JSON document. The report carries the outcome, the
accepted revision (id, hash, native file and seven inspection renders with
digests), measurements, per-check results, version provenance, warnings and
reopen evidence:

```json
{
  "contract_version": 1,
  "outcome": "accepted",
  "run_id": "run-000001",
  "project_id": "my-project",
  "fixture": {"kind": "cube", "size_m": 1.0, "object_id": "fixture"},
  "previous_accepted_revision": null,
  "revision": {
    "revision_id": "rev-000001",
    "revision_hash": "<sha256 of the native file>",
    "parent_revision": null,
    "native_file": "revisions/rev-000001/scene.blend",
    "native_file_sha256": "<sha256 of the native file>",
    "backend_version": "5.3.0",
    "renders": [
      {"view": "front", "path": "revisions/rev-000001/views/front.png",
       "sha256": "<sha256>", "width_px": 256, "height_px": 192,
       "device": "cpu", "camera": {"...": "..."}, "framing": {"...": "..."},
       "settings": {"...": "..."}, "lighting": {"...": "..."}}
    ]
  },
  "blocking_reasons": [],
  "scene_reopened": true,
  "measurements": {
    "bounds_min_m": [-0.5, -0.5, -0.5], "bounds_max_m": [0.5, 0.5, 0.5],
    "vertex_count": 8, "edge_count": 12, "face_count": 6,
    "nonfinite_coordinate_count": 0, "boundary_edge_count": 0,
    "nonmanifold_edge_count": 0, "loose_edge_count": 0,
    "loose_vertex_count": 0, "connected_component_count": 1
  },
  "checks": [
    {"kind": "bounds", "object_id": "fixture", "status": "pass",
     "required": true, "measured": null, "expected": null,
     "tolerance_m": null, "reason": null}
  ],
  "warnings": ["self-intersection check skipped: capability gap"],
  "versions": {
    "app": "libremodeler ...", "contract": 1, "bridge_protocol": 1,
    "blender": {"major": 5, "minor": 3, "patch": 0, "raw": "5.3.0"}
  },
  "work_dir": "runs/run-000001/work",
  "staged_scene": "runs/run-000001/work/scene.blend"
}
```

The `checks` array holds one entry per evaluated check (`bounds`,
`dimensions`, `finite_coordinates`, `manifold`, `self_intersection`);
`status` is `pass`, `fail`, `inconclusive` or `skipped`. The
`self_intersection` check is a declared capability gap and is always
`skipped` (recorded as a warning), so it never blocks promotion. Every path
is project-relative, so report references resolve from the project root.

Exit codes:

| Code | Meaning | stdout |
|------|---------|--------|
| 0 | `accepted` **or** `rejected` — a rejection is recorded evidence (blocking reasons; the previous accepted revision is unchanged), not an operational error | the run report |
| 1 | Operational error (missing/uninitialized project, missing Blender executable, bridge failure) | JSON error envelope |
| 2 | Usage error (unknown flag, bad fixture/size/width/height/device, extra positional, flag without value) | empty |

The same report is persisted byte-identically at
`runs/<run-id>/report.json` (see `docs/workflow.md`).

## 4. Run event shape

Each entry of `events` is a persisted `RunEvent` (one JSON object per line
in `runs/<run_id>/events.jsonl`):

```json
{"contract_version": 1, "run_id": "run-1", "seq": 1,
 "kind": {"type": "state_changed", "from": "prepared", "to": "planning"}}
```

- `seq` is 1-based and contiguous per run; `last_event_seq` equals the
  number of events.
- `at` (Unix seconds) is omitted by the deterministic engine.
- `kind.type` is one of:
  - `state_changed` — `{from, to}` run states;
  - `action_started` — `{action_id, operation}`;
  - `action_finished` — `{action_id, status, error?}` where `status` is
    `succeeded`, `failed` or `cancelled` and `error` is the structured
    failure (present only for `failed`);
  - `finding` — `{action_id?, message}`;
  - `budget_used` — `{resource, used}` where `resource` is `actions` or
    `runtime`;
  - `user_decision_requested` — `{prompt}`.

New event kinds and fields are additions, not replacements
(`docs/contract-compatibility.md` §5); the `kind` payload is deliberately
extensible so later milestones do not need to break the stream.

## 5. Parsing guidance

Machine consumers should:

1. read exit code first (section 2);
2. parse stdout as one JSON value — it is never empty for exit 0 or 1, and
   always empty for exit 2;
3. treat stderr as log/diagnostic text and never parse it.

The shapes above are the LM-005 interface contract. They are not LM-002
contract fixtures; changes to them do not bump `contract_version`, but
removing a documented field or changing its type is still a breaking
interface change for consumers.