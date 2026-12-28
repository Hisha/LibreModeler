# Command-line interface

**Implements:** LM-005 (DESIGN.md sections 11.3, 12.2, 13).
**Code:** `crates/cli/src/main.rs`.
**Run lifecycle:** `docs/run-state-machine.md`.
**Contract rules:** `docs/contract-compatibility.md`.

This document is normative for the LM-005 command surface: command syntax,
exit codes, and the exact shapes of the structured output. The CLI is
deterministic and headless; at milestone M0 the only compiled-in backend is
the synthetic mock (DESIGN.md 8.3), so every backend result is synthetic.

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