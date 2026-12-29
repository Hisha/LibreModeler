# LM-015 — Progress

**Status** Complete

## Plan

Close the crash-recovery gaps the dependencies deliberately deferred:

1. **Action journal** (`run.rs` + `storage.rs`): persist action intent and
   completion records around side effects. New persisted document
   `runs/<run_id>/actions.json` (`ActionJournal`: contract version, run id,
   entries of embedded `PlannedAction` + `OperationStatus` + optional note).
   `RunEngine::schedule` persists the journal (intent before any side
   effect); `run_pending` marks the entry `running` before dispatching the
   operation and its terminal status after; `load` rebuilds the pending queue
   from the journal (queued → pending, terminal → skipped, running →
   reconciled against the event log).
2. **Resume reconciliation** (`run.rs`): a `running` journal entry with a
   persisted `action_finished` event is confirmed complete (event log is the
   durable audit record) and is not repeated. A `running` entry without a
   completion event has an uncertain outcome: `run_pending` refuses (records a
   `user_decision_requested` event and returns a structured error) until
   `resolve_interrupted(action_id, retry|skip)` records the user decision.
   Scheduled ids are rebuilt from the journal so restarts cannot re-schedule
   (and duplicate) completed or interrupted actions.
3. **Store recovery** (new `recovery.rs`):
   - `audit(store)` → read-only `RecoveryReport` collecting findings:
     externally edited artifacts (recorded hash ≠ actual), missing artifacts,
     unrecorded files under `revisions/<id>/` (staged but never committed),
     interrupted actions per run, corrupt documents (tolerated per-document so
     one corrupt file does not hide the rest), stale locks (holder pid
     verifiably dead) and orphaned atomic-write temp files (dead pid).
   - `import_artifact(store, revision_id, path)` → explicit import of an
     external edit: re-hash the file, update the artifact record atomically.
     Never writes the artifact file itself (DESIGN.md 11.2: never silently
     overwrite an edited native asset).
   - `process_alive(pid) -> Option<bool>`: `/proc` on Linux, `None` where no
     dependency-free check exists (Windows) — user confirmation gates recovery
     there.
   - `recover_stale_lock(store, observed_pid)`: explicit, user-confirmed
     stale-lock recovery. Refuses (`LockHeld`) when the lock names a different
     pid than inspected (TOCTOU guard) or the holder is verifiably alive;
     removes the lock only on match + not-alive (or unverifiable with the
     caller's explicit confirmation of the observed pid).
   - `cleanup_stale_temp_files(store)`: removes only files matching the
     atomic-write temp pattern `.<name>.<pid>.tmp` with a verifiably dead pid,
     in the directories atomic writes actually use; reports what was removed.
4. **Docs**: `docs/project-storage.md` (§4 stale locks, §6 residual window
   note, §7 audit/import, §8 limitations), `docs/run-state-machine.md` (§3
   actions.json + resume, §6/§7 scope updates), module docs in
   `storage.rs`/`run.rs`/`lib.rs`.
5. **Tests** (new `crates/core/tests/recovery.rs`, additions to
   `crates/core/tests/storage.rs`), then gates + evidence + two-commit
   close-out per the established workflow.

## Requirements register

| ID | Requirement (source) | Status | Evidence |
|---|---|---|---|
| LM015-R1 | Persist action intent and completion records around side effects | VERIFIED | `run.rs` journal checkpoints (`action_started` event → `running` marker → dispatch → `action_finished` event → terminal write; clone-commit); tests `crash_before_dispatch_resumes_without_repeating`, `crash_inside_adapter_uncertain_outcome_requires_decision`, `crash_after_running_marker_before_dispatch_is_interrupted_too`, `running_entry_confirmed_by_event_log_is_never_repeated`, `failed_journal_write_changes_nothing_in_memory_or_on_disk`; `cargo test -p libremodeler-core` green 2026-12-29 |
| LM015-R2 | Reconcile staged artifacts and action IDs on resume; uncertain outcome requires user action | VERIFIED | `RunEngine::load` reconciliation table + `resolve_interrupted` (Retry executes once at queue front with note preserved; Skip records `cancelled`, never repeated); refusal path records durable `UserDecisionRequested`, run stays `Executing`; `interrupted_actions()` diagnostic; tests cover all three branches |
| LM015-R3 | Detect external edits by hash; explicit import or reconciliation | VERIFIED | `recovery::audit` (`ExternallyEdited`, `MissingArtifact`, `UnrecordedRevisionFile`, `InterruptedAction`, `StaleLock`, `StaleTempFile`, `CorruptDocument`), `recovery::import_artifact` (record-only, atomic, file never written); tests `external_edit_is_detected_and_explicitly_imported`, `failed_import_leaves_the_revision_record_intact`, `missing_artifact_is_reported_and_never_recreated`, `unrecorded_revision_files_are_preserved_for_inspection` |
| LM015-R4 | Test atomic manifest updates, stale locks, safe cleanup on supported platforms | VERIFIED | `stale_lock_is_detected_and_recovered_explicitly`, `live_locks_are_never_recovered` (portable; liveness branch Linux-gated), `stale_temp_files_are_reported_and_cleaned_safely` + `live_and_foreign_files_survive_cleanup_on_every_platform`, `fresh_project_audits_clean`; dead-pid uses `u32::MAX` under `cfg(target_os = "linux")` |
| LM015-S1 | Scope: do not silently repair or delete user assets | VERIFIED | audit is read-only (no writes anywhere); cleanup deletes only the dead-pid temp pattern; import never writes artifact files; `resolve_interrupted` refuses non-interrupted actions; asserted by the preservation tests above |
| LM015-A1 | Interruption injected before and after backend execution and during manifest writes | VERIFIED | before dispatch: engine drop after `schedule`; inside: panic-in-adapter via `catch_unwind` (journal stuck `running` + started event); after: journal `running` + durable finished event (confirmed, no repeat); manifest-write window: hand-crafted statuses + read-only directory failed-write tests (nothing changes on failure) |
| LM015-A2 | Restart does not duplicate operations or overwrite external edits | VERIFIED | `crash_before_dispatch_resumes_without_repeating` (executed exactly once), Retry path (exactly once more), Skip path (never), confirmed-complete path (never repeated); external-edit test asserts edited file byte-preserved after import and after failed import |
| LM015-A3 | Corrupt/ambiguous state yields recoverable diagnostic with preserved evidence | VERIFIED | `corrupt_document_is_tolerated_per_document` (one corrupt file, rest audited; evidence bytes preserved; load fails closed), `corrupt_journal_is_reported_and_run_loading_still_fails_closed`, audit `CorruptDocument` findings carry the path + reason |
| LM015-V1 | Gates: fmt, clippy `-D warnings`, workspace tests, pack verify, targeted tests; evidence logs | VERIFIED | `evidence/00-fmt.log` exit=0; `evidence/01-clippy.log` exit=0; `evidence/02-test-workspace.log` exit=0 (30 suites, 0 failed); `evidence/03-pack-verify.log` exit=0; `evidence/04-recovery-tests.log` exit=0 (17/17) — all 2026-12-29. No live backend/provider test required: LM-015 is core-library-scoped (no CLI/provider changes). |
| LM015-V2 | Two-commit close-out (implementation → CI → register-only commit) | VERIFIED | implementation commit `c38948f`; CI run 52604273005 green (`evidence/05-ci.log`); this register-only commit closes the assignment |

## Preflight findings (driving the design)

- `storage.rs` header + `docs/project-storage.md` §4/§6/§8: stale locks and
  the residual TOCTOU window were explicitly deferred to LM-015.
- `run.rs` header + `docs/run-state-machine.md` §3/§7: pending actions are
  in-memory in LM-005; resumption after crash is LM-015.
- `RunEventKind` variant set is fixed (contract bump otherwise); recovery
  reuses existing variants (`action_started`/`action_finished`/
  `user_decision_requested`/`finding`) — no bump needed. New persisted
  document types are allowed without a bump (contract-compatibility §4).
- Existing building blocks reused: `atomic_write`, `hash_file`/`sha256_hex`,
  `parse_with_migration` (to be `pub(crate)` for the recovery module),
  `resolve_within` path security, `RUN_CANCEL_FILE` durable-marker pattern,
  `check_file_stem`.
- LM-010 workflow keeps `runs/<run_id>/work/` after success (staged candidate
  files persist as working artifacts) — the audit must NOT flag work-dir
  files; it targets `revisions/` orphans, interrupted actions, hash drift,
  stale locks and temp files.
- CI is Ubuntu-only; Windows stays source-portable (`cfg` guards, no new
  dependencies). `process_alive` returns `None` on Windows; stale-lock
  recovery there is gated by the caller's explicit observed-pid confirmation.
- No `assignment.json` for LM-015 → traditional register workflow.
- LM-015 is not the last pack assignment (LM-016…LM-034 exist); stop after
  LM-015 per the workflow convention.

## Work completed

- `crates/core/src/storage.rs`: `RUN_ACTIONS_FILE`; `save_action_journal` /
  `load_action_journal` (validate + run-id check, atomic write, NotFound on
  missing); `parse_with_migration` / `check_file_stem` made `pub(crate)`;
  lock docs now point at `recovery::recover_stale_lock`.
- `crates/core/src/run.rs`: `JournalEntry` / `ActionJournal` /
  `InterruptedResolution`; engine wired with journal + interrupted set;
  `schedule` persists intent (clone-commit); `run_pending` gates on
  interrupted actions (durable `UserDecisionRequested` + structured error,
  run stays `Executing`) and checkpoints the journal around every dispatch
  path; new `journal()`, `interrupted_actions()`, `resolve_interrupted()`,
  `journal_set_status()`; `load` rebuilds pending/skip/reconcile per the
  crash-window table (`docs/project-storage.md` §8.1).
- `crates/core/src/recovery.rs` (new): tolerant read-only `audit`,
  `import_artifact`, `recover_stale_lock` (TOCTOU re-read; refuses
  changed/live/unparseable locks; idempotent when absent),
  `cleanup_stale_temp_files` (dead-pid pattern only), `process_alive`
  (`/proc` on Linux, `None` elsewhere), `RecoveryReport` /
  `RecoveryFinding` / `FindingKind` (Serialize), lenient per-document
  parsers; unit tests for lock/temp pid parsing.
- `crates/core/tests/recovery.rs` (new): 17 integration tests covering the
  register rows R1–R4, S1, A1–A3 (crash windows, retry/skip, confirmed
  completion, failed writes, import/preservation, corrupt documents, locks,
  temp cleanup, workflow `work/` dir, fresh project).
- Docs: `docs/project-storage.md` (new §8 crash recovery/reconciliation,
  §4 stale-lock recovery, §3 journal atomicity, §7 audit/import),
  `docs/run-state-machine.md` (new §8 resume reconciliation; §3
  actions.json; §4 events; §7 scope), `docs/feedback-loop.md` §7 and
  `docs/adr/0004` forward references updated to delivered behavior.

## Verification

- `cargo test -p libremodeler-core --test recovery`: 17/17 pass.
- `cargo test -p libremodeler-core`: all suites green (238 unit + 67
  integration incl. recovery).
- `cargo test --workspace`: all suites green (2026-12-29).
- `cargo fmt --all -- --check`: clean. `cargo clippy --workspace --all-targets
  -- -D warnings`: clean.
- Final gates captured as numbered evidence logs (2026-12-29):
  `00-fmt.log`, `01-clippy.log`, `02-test-workspace.log`,
  `03-pack-verify.log`, `04-recovery-tests.log`, `05-ci.log` — all exit=0.

## Decisions and limitations

- Crash interruption is injected deterministically: (a) real lifecycle —
  drop the engine after `schedule` (intent persisted, backend never called);
  (b) panic-in-adapter unwinding through `run_pending` (journal stuck at
  `running` + `action_started` event, no completion — the exact on-disk state
  a process death leaves); (c) crafted orphan temp file for the
  mid-manifest-write window (tmp present, target intact — what a crash
  between fsync and rename leaves). No SIGKILL/self-kill in tests.
- Journal `running` + `action_finished` event on disk ⇒ confirmed complete
  (event log is fsync-durable before the journal update); no user action
  needed, no repeat. `running` without a completion event ⇒ uncertain ⇒ user
  decision required.
- `resolve_interrupted::retry` re-enqueues at the queue front (it was the
  in-flight action) and is an explicit user authorization to repeat the side
  effect; `skip` records `cancelled` with a note and does not repeat.
- Import updates the record only; the edited file is never rewritten. Restoring
  pre-edit content is a user action outside the tool (re-running the workflow
  produces a new revision).
- `recover_stale_lock` never breaks a lock automatically; it requires the
  observed pid and re-checks the lock content immediately before removal.
- Cleanup deletes only the atomic-write temp pattern with a dead pid;
  directories, live-pid and unknown-pid temps are preserved (evidence).
- State-file lag windows that already existed in LM-005 (crash between event
  append and state persist) are unchanged; the journal does not widen them.
- The transition table was NOT changed: there is no `Executing → Waiting`
  edge, so the interrupted-run refusal records a durable
  `UserDecisionRequested` event and returns a structured error while the run
  stays `Executing`. Fabricating the edge would weaken the enforced table.
- The event log is the fsync-durable authority for reconciliation: a
  surviving `action_finished` event confirms completion even though the
  journal's terminal write was lost. In-memory entry status is synced from
  the event; the on-disk journal is not rewritten during load (a later write
  persists it).
- `resolve_interrupted` persists the decision event BEFORE the journal
  update; a crash between the two leaves the action interrupted again and
  the decision is re-recorded (never silently lost). Covered by design; not
  separately injected in tests (no process kill in the suite).
- The journal `note` field is set on user decisions/cancellations and kept
  across later status updates (replaced only when a new note is passed).
- `schedule` and `journal_set_status` use clone-commit: a failed atomic
  write changes nothing in memory or on disk (tested via read-only dirs).
- The workflow's `runs/<run_id>/work/` staging area is deliberately NOT
  flagged by the audit (LM-010 working state, not recoverable evidence).
- `import_artifact` touches only the revision document; missing file →
  NotFound (no hash to import). `ProjectStore::validate` remains the strict
  fail-closed path; the audit is its tolerant complement.
- Process liveness is verifiable on Linux only (`/proc`); on Windows
  `process_alive` returns `None`, so `recover_stale_lock` requires the
  caller's explicit confirmation of the observed pid and temp cleanup
  conservatively removes nothing. CI is Ubuntu-only.
- No new event kinds: the `RunEventKind` variant set is contract-frozen at
  version 1; LM-015 reuses existing variants and persists the new journal
  document (allowed without a bump per contract-compatibility §4).

## Handoff

Read `assignment.md` and this file. LM-015 is complete: implementation
commit `c38948f`, CI run 52604273005 green, all register rows verified with
evidence under `evidence/` (git-ignored). LM-016 is the next eligible
assignment.