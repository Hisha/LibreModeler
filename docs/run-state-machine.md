# Run state machine

**Implements:** LM-005 (DESIGN.md sections 3.5, 11.3, 13); LM-015 crash
recovery and resume reconciliation (DESIGN.md 7.3, 11, 13).
**Code:** `crates/core/src/run.rs` (`RunState`, `RunEngine`, `ActionJournal`),
`crates/core/src/storage.rs` (persistence under `runs/<run_id>/`),
`crates/core/src/recovery.rs` (recovery audit and reconciliation).
**CLI surface:** `docs/cli.md`.

A run records its task, constraints, current step, plan, budget usage and
event stream (DESIGN.md 11.3). This document is normative for the LM-005 run
lifecycle: the states, the legal transitions, persistence and the budget and
cancellation semantics. LM-015 adds crash recovery and resume reconciliation
(section 8): runs resume from the persisted action journal, and operations
whose outcome is uncertain require an explicit user decision before the run
continues.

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
  actions.json      action journal: intent and completion records (LM-015)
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
- `actions.json` (LM-015) is validated when loaded: contract version, unique
  action ids and the run id must match the owning run. A corrupt journal
  fails the run load closed; the recovery audit reports it as a
  `CorruptDocument` finding without touching the file
  (`docs/project-storage.md` §8.3).

Planned actions are journaled (LM-015): `actions.json` carries the intent
record and lifecycle status of every action ever scheduled in the run
(section 8). The event stream remains the durable audit record of everything
that happened.

## 4. Events

Every state change and every action lifecycle point appends a `RunEvent`
before the state file is updated (section 3). Event shapes are documented in
`docs/cli.md` §4. The engine leaves the optional `at` timestamp unset so
persisted streams stay deterministic; a real clock stamp is a later concern.

Event kinds: `state_changed`, `action_started`, `action_finished`,
`finding`, `budget_used`, `user_decision_requested`. LM-015 uses
`user_decision_requested` to record the refusal of a run with uncertain
interrupted actions (section 8), and `finding` to record each retry/skip
decision.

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
resumed run observes it at its next check point (section 8).

**Expected revisions.** Each planned action may carry an `expected_revision`
(DESIGN.md 11.2 concurrency). Before dispatch, the engine compares it with
the run's current revision; a stale expectation rejects the action
(`invalid_field` on `expected_revision`) and fails the run rather than
operating on an edited scene. Successful operations chain the backend's
returned revision into the run state, so later actions can chain onto it.

## 7. Scope boundaries

- No model calls: execution goes through backend adapters only; at M0 the
  mock adapter is the only compiled-in backend.
- No run-start CLI command: runs are created and driven through the engine
  API; the CLI reports status and cancels (section surface in
  `docs/cli.md`).
- Recovery never repeats side effects silently: uncertain operations require
  an explicit user decision (section 8; LM-015).

## 8. Crash recovery and resume reconciliation (LM-015)

DESIGN.md 11.3: "After interruption, inspect persisted artifacts and
operation IDs before retrying. Operations that cannot be safely repeated
must require reconciliation or restoration." The storage-level mechanics
(the action journal wire format, the crash-window table, the recovery audit)
are normative in `docs/project-storage.md` §8; this section documents the
engine behaviour.

**Journal checkpoints.** `schedule` persists the action intent (`queued`)
before the action can execute. Around each dispatch, `run_pending` writes:
durable `action_started` event → journal `running` marker → dispatch →
durable `action_finished` event → journal terminal write. Every journal
write is atomic and clone-commit: a failed write changes nothing in memory
or on disk.

**Resume reconciliation.** `RunEngine::load` rebuilds the pending queue from
the journal:

- `queued` entries are pending again — the intent survived and the operation
  never dispatched, so executing them exactly once repeats nothing;
- terminal entries are skipped — never repeated;
- `running` entries are reconciled against the append-only event log (the
  fsync-durable authority): a surviving `action_finished` event confirms the
  operation reached a terminal status before the interruption (no repeat, no
  user decision); without one, the outcome is uncertain and the action is
  interrupted.

**Uncertain outcomes require a user decision.** A run with interrupted
actions refuses to resume: `run_pending` records a durable
`user_decision_requested` event and returns a structured error; the run keeps
its current state (the transition table has no edge fabricating a waiting
state here). Each interrupted action is resolved with
`resolve_interrupted`:

- `Retry` — the user, after inspecting the evidence, authorizes repeating the
  side effect; the action re-enters the pending queue at the front (it was
  the in-flight action) and executes exactly once more.
- `Skip` — the user accepts the uncertainty; the entry is recorded as
  `cancelled` with a note and the action is never repeated.

The decision event is persisted before the journal update, so a crash between
the two leaves the action interrupted again: the decision is re-recorded and
never silently lost. Resolving an action that is not interrupted is rejected
(`invalid_field` on the action id).

**Diagnostics.** `recovery::audit` reports interrupted actions (journal
entries stuck at `running` without a completion event), stale locks,
orphaned atomic-write residue, externally edited or missing artifacts,
unrecorded revision files and corrupt documents as recoverable findings —
read-only, per-document tolerant, nothing repaired or deleted. External
edits are imported explicitly (`recovery::import_artifact`); the edited file
is never overwritten. The LM-010 workflow's `runs/<run_id>/work/` staging
area is deliberately not flagged.