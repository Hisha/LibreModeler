# Project storage

**Implements:** LM-003 (DESIGN.md sections 6, 11, 13).
**Code:** `crates/core/src/storage.rs` (`ProjectStore`, `StorageError`).
**Contract rules:** `docs/contract-compatibility.md`.

This document describes the portable project format: layout, wire format,
atomic writes, the locking strategy, the migration policy and the path
security rules. It is normative for LM-003 behavior; crash reconciliation and
external-edit handling are LM-015 scope.

## 1. Layout

A project is a directory with the DESIGN.md 11.1 layout:

```text
project/
  project.json      versioned manifest (contract document)
  project.lock      exclusive writer lock (see section 4)
  references/       reference content
  revisions/        immutable revision records, one <revision_id>.json per file
  runs/             run records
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
  automatically. Deleting a live lock can allow two writers to commit
  conflicting revisions; safe stale-lock detection and recovery is LM-015
  crash-reconciliation scope. Until then, a stale lock must be removed
  manually after confirming no writer is alive.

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
   closing it fully (and handling external edits) is LM-015 scope.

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
as a structured error; prompting for explicit import or reconciliation is
LM-015 scope (DESIGN.md 11.2).

## 8. Limitations

- Locking is advisory and single-file; no lock queue, no fencing tokens.
- Stale-lock recovery and crash reconciliation are deferred to LM-015.
- Directory fsync durability is attempted on Unix only; Windows durability
  semantics are best-effort.
- Windows junction behavior is implemented via canonicalization but is not
  exercised by the automated tests in this environment (Linux CI).