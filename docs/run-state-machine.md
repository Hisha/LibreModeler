# Run state machine

**Implements:** LM-005 (DESIGN.md sections 3.5, 11.3, 13).
**Code:** `crates/core/src/run.rs` (`RunState`, `RunEngine`),
`crates/core/src/storage.rs` (persistence under `runs/<run_id>/`).
**CLI surface:** `docs/cli.md`.

A run records its task, constraints, current step, plan, budget usage and
event stream (DESIGN.md 11.3). This document is normative for the LM-005 run
lifecycle: the states, the legal transitions, persistence and the budget and
cancellation semantics. Crash recovery from persisted state is LM-015 scope;
LM-005 persists everything needed for it but does not resume runs.

## 1. States

| State | Meaning |
|-------|---------|
| `prepared` | Run record created; nothing scheduled or executed yet. |
| `planning` | The engine is building or revising the action plan. |
| `executing` | Scheduled actions are being dispatched to the backend. |
| `inspecting` | Results are being inspected (observations collected). |
| `evaluating` | Findings are evaluated against the task and budget. |
| `waiting` | A user decision was requested; the run is parked. |
| `completed` | Terminal: the task finished successfully. |
| `incomplete` | Terminal: the task stopped early (budget exhausted or evaluation deferred it). |
| `failed` | Terminal: an operation or the engine reported a failure. |
| `cancelled` | Terminal: cancellation was requested and honored. |

Terminal states stick: no transition leaves a terminal state, including via
`run cancel` (the CLI rejects it with category `invalid_input`).

## 2. Transition table

`RunState::can_transition` is the single source of truth; the table below is
its documentation.

| From | Allowed next states |
|------|---------------------|
| `prepared` | `planning`, `failed`, `cancelled` |
| `planning` | `executing`, `failed`, `cancelled` |
| `executing` | `inspecting`, `incomplete`, `failed`, `cancelled` |
| `inspecting` | `evaluating`, `failed`, `cancelled` |
| `evaluating` | `executing`, `completed`, `incomplete`, `waiting`, `failed`, `cancelled` |
| `waiting` | `planning`, `executing`, `failed`, `cancelled` |
| `completed` | — (terminal) |
| `incomplete` | — (terminal) |
| `failed` | — (terminal) |
| `cancelled` | — (terminal) |

Any transition attempts an illegal edge and the engine rejects it with a
`ContractError` (`invalid_field` on the target state); the persisted state
is unchanged.

Typical flows:

- Happy path: `prepared → planning → executing → inspecting → evaluating →
  completed`.
- Iteration: `evaluating → executing` loops back for another action round.
- User decision: `evaluating → waiting`, later `waiting → planning` or
  `waiting → executing`.
- Budget exhaustion: `executing → incomplete` (or `evaluating → incomplete`),
  preceded by a `budget_used` event.
- Cancellation: any non-terminal state → `cancelled`.
- Failure: any non-terminal state → `failed`.

## 3. Persistence

Each run lives under `runs/<run_id>/` in the project (DESIGN.md 11.1):

```text
runs/<run_id>/
  run.json          run record (task, base revision, budget)
  run_state.json    current state, counters, current revision, last_event_seq
  events.jsonl      append-only event stream, one JSON object per line
  cancel            durable cancellation marker (created by run cancel)
```

Invariants enforced by `ProjectStore::validate`:

- `run.json` exists for every directory under `runs/`, and its `run_id`
  matches the directory name (stem-checked; unsafe ids are rejected).
- `events.jsonl` sequence numbers are 1-based and contiguous; appending must
  continue from the on-disk count and may not cross runs.
- `run_state.json.last_event_seq` never exceeds the number of events; the
  state file is written only after its events are durable.
- Run records and state records belong to the project (foreign records are
  rejected).

Planned actions are in-memory engine state in LM-005 (persisted plan
snapshots are a later milestone); the event stream is the durable audit
record of everything that happened.

## 4. Events

Every state change and every action lifecycle point appends a `RunEvent`
before the state file is updated (section 3). Event shapes are documented in
`docs/cli.md` §4. The engine leaves the optional `at` timestamp unset so
persisted streams stay deterministic; a real clock stamp is a later concern.

Event kinds: `state_changed`, `action_started`, `action_finished`,
`finding`, `budget_used`, `user_decision_requested`.

## 5. Budgets

`RunBudget` carries two optional limits (DESIGN.md 13):

- `max_actions` — maximum number of dispatched actions;
- `max_runtime_secs` — maximum wall-clock runtime.

The engine checks both before dispatching each action. Exhaustion ends the
run as `incomplete` and records a `budget_used` event (`resource` is
`actions` or `runtime`, `used` is the value at exhaustion) immediately
before the `state_changed` event. Unbounded budgets are `null` in the CLI
output (`docs/cli.md` §3.4).

## 6. Cancellation and expected revisions

**Cancellation hook.** `run cancel` (CLI) and `RunEngine::cancel` write the
durable `cancel` marker and signal the engine's cancellation token, which is
handed to adapters. Check points occur before each action: a cancelled run
stops as `cancelled` with the in-flight action recorded as `cancelled` (no
`action_finished/succeeded`). The marker survives process death, so a
restart can observe it (resumption itself is LM-015).

**Expected revisions.** Each planned action may carry an `expected_revision`
(DESIGN.md 11.2 concurrency). Before dispatch, the engine compares it with
the run's current revision; a stale expectation rejects the action
(`invalid_field` on `expected_revision`) and fails the run rather than
operating on an edited scene. Successful operations chain the backend's
returned revision into the run state, so later actions can chain onto it.

## 7. Scope boundaries (LM-005)

- No model calls: execution goes through backend adapters only; at M0 the
  mock adapter is the only compiled-in backend.
- No crash recovery: state is persisted completely, but resuming a run from
  `run_state.json` after a crash is LM-015.
- No run-start CLI command: runs are created and driven through the engine
  API; the CLI reports status and cancels (section surface in
  `docs/cli.md`).