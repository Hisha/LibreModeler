# Project storage

**Implements:** LM-003 (DESIGN.md sections 6, 11, 13); LM-015 crash recovery
and revision reconciliation (DESIGN.md 7.3, 11, 13).
**Code:** `crates/core/src/storage.rs` (`ProjectStore`, `StorageError`);
`crates/core/src/recovery.rs` (`audit`, `import_artifact`,
`recover_stale_lock`, `cleanup_stale_temp_files`).
**Contract rules:** `docs/contract-compatibility.md`.

This document describes the portable project format: layout, wire format,
atomic writes, the locking strategy, the migration policy and the path
security rules. It is normative for LM-003 behavior; LM-015 adds the crash
reconciliation and external-edit handling of section 8.

## 1. Layout

A project is a directory with the DESIGN.md 11.1 layout:

```text
project/
  project.json      versioned manifest (contract document)
  project.lock      exclusive writer lock (see section 4)
  references/       reference content
  revisions/        immutable revision records, one <revision_id>.json per file
  runs/             run directories, one <run_id>/ per run:
                      run.json         run record
                      run_state.json   state cache (LM-005)
                      events.jsonl     append-only event log (LM-005)
                      actions.json     action journal (LM-015, section 8)
                      cancel           durable cancellation marker (LM-005)
                      work/            workflow working state (LM-010;
                                       deliberately retained)
  exports/          exported artifacts
  evidence/         evidence files
```

`ProjectStore::init` creates the five layout directories and writes
`project.json` atomically. It refuses to initialize over an existing manifest
(`StorageError::AlreadyInitialized`).

## 2. Wire format and versioning

- `project.json` and every `revisions/*.json` file is a JSON contract document
  from LM-002. Every document carries `contract_version`; readers dispatch on
  it before parsing (section 5).
- Revision files are named `<revision_id>.json`. On read, the file stem must
  equal the record's `revision_id` and the record's `project_id` must equal
  the manifest's project id; violations are `StorageError::CorruptManifest`.
- Artifact paths inside records are project-relative (section 6). Recorded
  `sha256` values are 64 lowercase hexadecimal characters (LM-002 format).
- Optional fields (`backend_version`, `artifacts`, `sha256`, `parent_revision`)
  are omitted from the wire form when unset, per
  `docs/contract-compatibility.md` section 2.

## 3. Atomic writes

Manifest and revision writes are atomic where the platform permits:

1. A sibling temporary file `.<name>.<pid>.tmp` is created in the target
   directory.
2. Contents are written, flushed and `sync_all`-ed.
3. The temporary file is renamed over the target (POSIX rename is atomic
   within a filesystem; on Windows `MoveFileEx`-equivalent rename replaces
   the target).
4. On Unix, the parent directory is fsync-ed for rename durability.

On any failure the temporary file is removed and the previous target is left
untouched. Failed writes surface as `StorageError::Io`
(category `internal_fault`); the project remains openable and valid.

The same mechanism persists the LM-015 action journal
(`runs/<run_id>/actions.json`), so a crash leaves either the previous journal
or the new one on disk — never a partially written journal. A crash between
the temporary write and the rename leaves the sibling temporary file behind;
the recovery audit (section 8) reports such orphaned residue and removes it
only explicitly, when the writer pid recorded in the file name is verifiably
not alive.

## 4. Locking strategy

Concurrent writers are coordinated with a single exclusive lock file,
`project.lock`, in the project root:

- **Acquire:** `ProjectStore::lock` opens `project.lock` with create-new
  semantics (`O_CREAT | O_EXCL`). Success means this process holds the lock;
  the holder records `pid=<id> started=<epoch seconds>` inside the file for
  diagnostics.
- **Conflict:** a second writer receives `StorageError::LockHeld`
  (category `resource_exhausted`) including the recorded holder information.
  Locks are advisory: they coordinate cooperating LibreModeler processes;
  they do not defend against foreign processes writing the directory.
- **Release:** dropping the `ProjectLock` guard removes the lock file.
- **Stale locks:** locks left by crashed processes are **not** broken
  automatically: deleting a live lock can allow two writers to commit
  conflicting revisions. LM-015 detection is evidence-based: the recovery
  audit (`recovery::audit`) flags a lock as stale only when the writer pid
  recorded inside it is verifiably not alive (`recovery::process_alive`;
  `/proc` on Linux, unverifiable elsewhere). Removal is explicit and
  user-confirmed: `recovery::recover_stale_lock` re-reads the lock first and
  refuses when the holder changed since inspection or is verifiably alive;
  it removes the lock only on an exact pid match with a dead holder (or,
  where liveness is unverifiable, on the caller's explicit confirmation of
  the observed pid).

Writes to `project.json` and revision files should be performed while holding
the lock; `save_revision` does not acquire the lock itself, so callers
(`init`-time writers, run executors) are responsible for lock discipline.

## 5. Migration policy

`contract_version` is dispatched before full parsing:

| Found version | Behavior |
|---|---|
| `== CONTRACT_VERSION` (1) | Parsed and validated normally. |
| `> CONTRACT_VERSION` | Rejected with `StorageError::FutureVersion` (category `unsupported_version`): this build cannot understand newer documents; upgrade LibreModeler. |
| `< CONTRACT_VERSION` | Migration dispatch. LM-003 registers no migrations (version 1 is the first contract version), so older documents are rejected with `StorageError::MigrationUnavailable`. A future assignment that bumps `CONTRACT_VERSION` registers `(from -> to)` migrations in `storage::migrate_version` and executes them. |
| Missing / out-of-range | `StorageError::CorruptManifest`. |

Readers never guess at unknown layouts: every rejection is structured and
fail-closed. Opening a project never modifies its documents.

## 6. Path security (DESIGN.md 13.1)

All artifact and evidence paths in contracts are project-relative. Storage
enforces, in order:

1. **Lexical rules** (LM-002 `validate_relative_path`): non-empty, no leading
   `/` or `\`, no drive-letter prefix, `/` as the only separator, no `..`
   segments, normalized (no empty segments). Violations are
   `StorageError::PathEscape` (category `invalid_input`).
2. **File-name rules:** identifiers used as file names (revision ids) must
   not contain path separators or be `.`/`..`, even though LM-002 token rules
   permit most characters. Violations are `StorageError::PathEscape`.
3. **Symlink/junction containment:** each resolved component is canonicalized
   and re-checked for containment in the canonical project root, so a symlink
   (or Windows junction) pointing outside the project is rejected. Symlinks
   entirely inside the project resolve normally. There is a residual
   time-of-check/time-of-use window between resolution and file access;
   external edits to recorded artifacts are detected by hash and handled
   explicitly by the LM-015 recovery audit (section 8).

Secrets and machine-specific paths never enter portable content: only
project-relative paths and content hashes are persisted. Executable locations,
credentials and absolute host paths belong outside the project directory.

## 7. Validation and hash verification

`ProjectStore::validate` checks:

- the manifest (version, project id, name);
- that all five layout directories exist;
- that every revision document parses, validates, and matches its file name
  and project;
- that every recorded artifact checksum matches: for each artifact with a
  recorded `sha256`, the file must exist inside the project and its contents
  must hash to the recorded value (`StorageError::HashMismatch` on
  difference, `StorageError::NotFound` when missing).

Hash mismatch means the file changed outside LibreModeler. LM-003 reports it
as a structured error. LM-015 adds the tolerant recovery audit
(`recovery::audit`, section 8), which detects external edits by hash without
failing closed on the rest of the project, and the explicit import
(`recovery::import_artifact`), which re-hashes the edited file and updates
its artifact record atomically; the edited file itself is never written
(DESIGN.md 11.2).

## 8. Crash recovery and reconciliation (LM-015)

DESIGN.md 11.3: "After interruption, inspect persisted artifacts and
operation IDs before retrying. Operations that cannot be safely repeated must
require reconciliation or restoration." The LM-015 layer around the storage
primitives implements this without ever silently repairing or deleting user
assets.

### 8.1 Action journal

Each run carries a durable action journal, `runs/<run_id>/actions.json`:
one entry per scheduled action, embedding the planned action (the intent
record) plus a lifecycle status:

- `queued` — intent persisted, operation not dispatched yet. Safe to execute
  exactly once on resume.
- `running` — dispatched; the operation may or may not have run.
- `succeeded` / `failed` / `cancelled` — completion confirmed and persisted;
  never repeated.

The engine writes the journal atomically at every lifecycle point, in this
order around each side effect: durable `action_started` event → journal
`running` marker → dispatch → durable `action_finished` event → journal
terminal write. Every crash window therefore leaves a decidable state:

| Crash between | Durable state | Resume behaviour |
|---|---|---|
| journal intent and dispatch | entry `queued`, no events | executes exactly once |
| `running` marker and dispatch | entry `running`, no completion event | uncertain — user decision required |
| dispatch and `action_finished` event | entry `running`, no completion event | uncertain — user decision required |
| `action_finished` event and journal write | entry `running`, completion event survives | confirmed complete — never repeated |

The whole journal is rewritten clone-commit: the in-memory journal changes
only when the atomic write succeeded, so a failed write changes nothing.

### 8.2 Resume reconciliation and user decisions

`RunEngine::load` rebuilds the pending queue from the journal and reconciles
`running` entries against the append-only event log (the fsync-durable
authority): a surviving `action_finished` event confirms the operation ran to
a terminal status before the interruption (no repeat); without one, the
outcome is uncertain.

A run with uncertain actions refuses to resume: `run_pending` records a
durable `UserDecisionRequested` event and returns a structured error. The
user resolves each action with `resolve_interrupted`:

- `Retry` — explicit authorization to repeat the side effect after
  inspecting the evidence; the action re-enters the pending queue at the
  front and executes exactly once more.
- `Skip` — the user accepts the uncertainty; the entry is recorded as
  `cancelled` with a note and the action is never repeated.

The decision event is persisted before the journal update, so a crash between
the two leaves the action interrupted again: the decision is re-recorded and
never silently lost.

### 8.3 Recovery audit

`recovery::audit` is a read-only, tolerant sweep: each persisted document is
parsed on its own, so one corrupt file never hides the rest, and nothing is
repaired or deleted. Finding kinds (`FindingKind`):

| Kind | Condition | Explicit remedy |
|---|---|---|
| `ExternallyEdited` | recorded artifact hash differs from file content | `import_artifact` or manual reconciliation |
| `MissingArtifact` | recorded artifact file is absent | evidence; never recreated |
| `UnrecordedRevisionFile` | file under `revisions/<id>/` referenced by no artifact record | evidence; preserved for inspection |
| `InterruptedAction` | journal entry `running` without a completion event | `resolve_interrupted` (section 8.2) |
| `StaleLock` | `project.lock` names a verifiably dead writer pid | `recover_stale_lock` (section 4) |
| `StaleTempFile` | atomic-write temp file names a verifiably dead writer pid | `cleanup_stale_temp_files` |
| `CorruptDocument` | document unreadable, invalid or misattributed | evidence; preserved byte-for-byte |

The workflow's `runs/<run_id>/work/` staging area is deliberately not
flagged: those files are working artifacts of the LM-010 flow, not
recoverable conditions.

### 8.4 Explicit import and safe cleanup

`recovery::import_artifact` imports an external edit: it re-hashes the file
at its recorded project-relative path and updates the artifact record's
`sha256` in the revision document, replaced atomically. The artifact file is
never written — restoring pre-edit content is a user action (for example
re-running the workflow, which produces a new revision). A missing file is
refused (there is no hash to import).

`recovery::cleanup_stale_temp_files` removes only regular files matching the
atomic-write pattern `.<name>.<pid>.tmp` whose writer pid is verifiably not
alive. Live-pid files, unverifiable-pid files (platforms without a
dependency-free liveness check), non-matching files and directories are
preserved as evidence.

## 9. Limitations

- Locking is advisory and single-file; no lock queue, no fencing tokens.
- Process liveness is verifiable on Linux only (`/proc`); on other supported
  platforms stale-lock recovery and temp-file cleanup are gated by the
  caller's explicit confirmation of the observed pid.
- Directory fsync durability is attempted on Unix only; Windows durability
  semantics are best-effort.
- Windows junction behavior is implemented via canonicalization but is not
  exercised by the automated tests in this environment (Linux CI).