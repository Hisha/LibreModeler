//! Crash recovery and revision reconciliation (LM-015; DESIGN.md 7.3, 11, 13).
//!
//! DESIGN.md 11.3: "After interruption, inspect persisted artifacts and
//! operation IDs before retrying. Operations that cannot be safely repeated
//! must require reconciliation or restoration. Resume from a verified
//! checkpoint and retain the previous history." DESIGN.md 7.3: "If the
//! backend cannot roll back a change, restore from the last checkpoint or
//! mark the failed revision unusable. Preserve diagnostic evidence."
//!
//! This module provides the read-only and explicitly-invoked recovery
//! operations around the LM-003 storage primitives:
//!
//! - [`audit`]: a tolerant, read-only sweep collecting every recoverable
//!   condition as a [`RecoveryFinding`] (external edits, missing artifacts,
//!   unrecorded revision files, interrupted actions, stale locks, orphaned
//!   atomic-write temp files, corrupt documents). One corrupt document never
//!   hides the rest; nothing is repaired or deleted.
//! - [`import_artifact`]: explicit import of an external edit — the artifact
//!   record's SHA-256 is updated to the current content; the artifact file
//!   itself is never written (DESIGN.md 11.2: recorded hashes exist so
//!   external edits can be detected, not silently absorbed).
//! - [`recover_stale_lock`]: explicit, user-confirmed removal of a
//!   `project.lock` left by a crashed process (never automatic;
//!   `docs/project-storage.md` §4).
//! - [`cleanup_stale_temp_files`]: safe cleanup — removes only regular files
//!   matching the atomic-write temp pattern `.<name>.<pid>.tmp` whose writer
//!   pid is verifiably dead. Everything else is preserved as evidence.
//! - [`process_alive`]: dependency-free liveness check (`/proc` on Linux;
//!   unverifiable elsewhere, where recovery is gated by caller confirmation).
//!
//! Scope boundary (LM-015): nothing here silently repairs or deletes user
//! assets. The strict all-or-nothing integrity check remains
//! [`ProjectStore::validate`](crate::storage::ProjectStore::validate); this
//! module is the tolerant diagnostic and explicit-recovery layer around it.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::id::{ArtifactId, RevisionId};
use crate::operations::OperationStatus;
use crate::records::{Revision, RunRecord};
use crate::run::{RunEventKind, RunStateRecord};
use crate::storage::{
    LOCK_FILE, ProjectStore, REVISIONS_DIR, RUN_ACTIONS_FILE, RUN_RECORD_FILE, RUN_STATE_FILE,
    RUNS_DIR, StorageError, check_file_stem, parse_with_migration,
};

/// The kind of a recovery finding ([`audit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// A recorded artifact file differs from its recorded SHA-256: an
    /// external edit was detected by hash (DESIGN.md 11.2). Import it
    /// explicitly with [`import_artifact`] or reconcile by other means; the
    /// edited file is never overwritten automatically.
    ExternallyEdited,
    /// A recorded artifact file is missing. Evidence of an incomplete state;
    /// preserved and reported, never recreated.
    MissingArtifact,
    /// A file under `revisions/<id>/` is not referenced by any artifact
    /// record of that revision: staged output that was never committed, or
    /// an externally added file. Preserved for inspection (DESIGN.md 7.3:
    /// "Preserve diagnostic evidence").
    UnrecordedRevisionFile,
    /// A run action journal entry is stuck at `running` without a durable
    /// `action_finished` event: the operation may or may not have run. The
    /// outcome is uncertain and requires a user decision
    /// ([`RunEngine::resolve_interrupted`](crate::run::RunEngine::resolve_interrupted));
    /// it is never repeated automatically (DESIGN.md 11.3).
    InterruptedAction,
    /// `project.lock` names a writer pid that is verifiably not alive: a
    /// stale lock left by a crashed process. Removed only by the explicit,
    /// user-confirmed [`recover_stale_lock`].
    StaleLock,
    /// An atomic-write temp file (`.<name>.<pid>.tmp`) names a writer pid
    /// that is verifiably not alive: orphaned residue of an interrupted
    /// write (a crash between the temp write and the rename). Removed only
    /// by the explicit [`cleanup_stale_temp_files`].
    StaleTempFile,
    /// A persisted document could not be read, parsed or validated. Reported
    /// per document so one corrupt file does not hide the rest; the corrupt
    /// file is preserved as evidence, never rewritten.
    CorruptDocument,
}

/// One audit finding: a recoverable condition with its preserved evidence
/// reference. Paths are project-relative (portable content only;
/// DESIGN.md 13.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecoveryFinding {
    /// What was found.
    pub kind: FindingKind,
    /// Project-relative path of the evidence (artifact path, journal path,
    /// lock file, temp file, ...).
    pub path: String,
    /// Human-readable diagnostic with enough context to act on the finding.
    pub detail: String,
}

/// The read-only result of [`audit`]: every recoverable condition found in
/// the project, in deterministic order (revisions, runs, lock, temp files).
/// An empty report means no recoverable condition was detected.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecoveryReport {
    /// All findings, in deterministic order.
    pub findings: Vec<RecoveryFinding>,
}

impl RecoveryReport {
    /// Returns whether the audit found nothing recoverable.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }

    /// Returns the findings of one kind, in report order.
    #[must_use]
    pub fn findings_of(&self, kind: FindingKind) -> Vec<&RecoveryFinding> {
        self.findings
            .iter()
            .filter(|finding| finding.kind == kind)
            .collect()
    }
}

/// Whether a process with `pid` is alive, when the platform allows a
/// dependency-free check.
///
/// Linux inspects `/proc/<pid>`. On other supported platforms (Windows) no
/// dependency-free check exists, so this returns `None`: stale-lock recovery
/// and temp-file cleanup there are gated by the caller's explicit
/// confirmation of the observed pid instead (LM-015 keeps the core
/// dependency-free; `docs/project-storage.md` §4).
#[must_use]
pub fn process_alive(pid: u32) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        Some(Path::new("/proc").join(pid.to_string()).exists())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// Audits the project for recoverable conditions (LM-015; DESIGN.md 11.3:
/// "inspect persisted artifacts and operation IDs before retrying").
///
/// The sweep is read-only and tolerant: each persisted document is parsed on
/// its own, so one corrupt file does not hide the rest, and nothing is
/// repaired or deleted. Detected conditions ([`FindingKind`]):
///
/// - recorded artifact hashes that no longer match (external edits) and
///   missing artifact files;
/// - files under `revisions/<id>/` that no artifact record references
///   (staged output never committed; the LM-010 workflow's `runs/<run_id>/
///   work/` staging area is deliberately not flagged — those files persist as
///   working artifacts);
/// - run journal entries stuck at `running` without a durable completion
///   event (uncertain outcomes requiring a user decision);
/// - `project.lock` files whose writer pid is verifiably dead (stale locks);
/// - atomic-write temp files whose writer pid is verifiably dead (orphaned
///   interrupted writes);
/// - unreadable or invalid persisted documents.
///
/// # Errors
///
/// Returns [`StorageError::Io`] only for structural read failures (e.g. the
/// project root or a directory cannot be listed); document-level problems
/// become [`FindingKind::CorruptDocument`] findings.
pub fn audit(store: &ProjectStore) -> Result<RecoveryReport, StorageError> {
    let mut findings = Vec::new();
    audit_revisions(store, &mut findings)?;
    audit_runs(store, &mut findings)?;
    audit_lock(store, &mut findings);
    audit_temp_files(store, &mut findings)?;
    Ok(RecoveryReport { findings })
}

/// Checks every revision record's artifacts against their recorded hashes
/// and flags files under `revisions/<id>/` no record references.
fn audit_revisions(
    store: &ProjectStore,
    findings: &mut Vec<RecoveryFinding>,
) -> Result<(), StorageError> {
    let revisions_dir = store.root().join(REVISIONS_DIR);
    if !revisions_dir.is_dir() {
        return Ok(());
    }
    let mut paths = fs::read_dir(&revisions_dir)
        .map_err(|err| io_error(&revisions_dir, err))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("json")
        })
        .collect::<Vec<_>>();
    paths.sort();
    for path in paths {
        let revision = match parse_revision_document(store, &path) {
            Ok(revision) => revision,
            Err(detail) => {
                findings.push(finding(FindingKind::CorruptDocument, store, &path, detail));
                continue;
            }
        };
        let recorded: HashSet<String> = revision
            .artifacts
            .iter()
            .map(|artifact| artifact.path.clone())
            .collect();
        for artifact in &revision.artifacts {
            let Some(expected) = &artifact.sha256 else {
                // No recorded hash: nothing to reconcile against.
                continue;
            };
            match store.hash_artifact(&artifact.path) {
                Ok(actual) if &actual == expected => {}
                Ok(actual) => findings.push(finding(
                    FindingKind::ExternallyEdited,
                    store,
                    Path::new(&artifact.path),
                    format!(
                        "artifact '{}' content hash {} does not match the recorded hash {}; \
                         the file was edited outside the tool",
                        artifact.artifact_id, actual, expected
                    ),
                )),
                Err(StorageError::NotFound { .. }) => findings.push(finding(
                    FindingKind::MissingArtifact,
                    store,
                    Path::new(&artifact.path),
                    format!(
                        "artifact '{}' is recorded but its file is missing",
                        artifact.artifact_id
                    ),
                )),
                Err(err) => findings.push(finding(
                    FindingKind::CorruptDocument,
                    store,
                    Path::new(&artifact.path),
                    format!(
                        "artifact path of '{}' cannot be resolved: {err}",
                        artifact.artifact_id
                    ),
                )),
            }
        }
        // Unrecorded files under `revisions/<id>/`: staged output never
        // committed, or externally added files. Preserved, never removed.
        let revision_dir = path.with_extension("");
        if revision_dir.is_dir() {
            let mut files = Vec::new();
            collect_files(&revision_dir, &mut files)?;
            files.sort();
            for file in files {
                let relative = relative_path(store, &file);
                if !recorded.contains(&relative) {
                    findings.push(finding(
                        FindingKind::UnrecordedRevisionFile,
                        store,
                        &file,
                        format!(
                            "file under '{REVISIONS_DIR}/{}' is not referenced by any artifact \
                             record of revision '{}'",
                            revision.revision_id, revision.revision_id
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Checks every run for interrupted actions (journal entries stuck at
/// `running` without a durable completion event) and corrupt documents.
fn audit_runs(
    store: &ProjectStore,
    findings: &mut Vec<RecoveryFinding>,
) -> Result<(), StorageError> {
    let runs_dir = store.root().join(RUNS_DIR);
    if !runs_dir.is_dir() {
        return Ok(());
    }
    let mut dirs = fs::read_dir(&runs_dir)
        .map_err(|err| io_error(&runs_dir, err))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    dirs.sort();
    for dir in dirs {
        // Run directories are identified by their record file; directories
        // without one are not runs (or partially created) and are skipped.
        let record_path = dir.join(RUN_RECORD_FILE);
        if !record_path.is_file() {
            continue;
        }
        let record = match parse_run_record(store, &record_path) {
            Ok(record) => record,
            Err(detail) => {
                findings.push(finding(
                    FindingKind::CorruptDocument,
                    store,
                    &record_path,
                    detail,
                ));
                continue;
            }
        };
        // The state cache: reported when unreadable (its consistency with
        // the event log is the strict `validate` job).
        let state_path = dir.join(RUN_STATE_FILE);
        if state_path.is_file() && parse_run_state(&state_path).is_err() {
            findings.push(finding(
                FindingKind::CorruptDocument,
                store,
                &state_path,
                "run state cache could not be read or validated".to_owned(),
            ));
        }
        // The action journal: interrupted actions are uncertain outcomes
        // requiring a user decision (DESIGN.md 11.3).
        let journal_path = dir.join(RUN_ACTIONS_FILE);
        if !journal_path.is_file() {
            continue;
        }
        let journal = match store.load_action_journal(&record.run_id) {
            Ok(journal) => journal,
            Err(StorageError::NotFound { .. }) => continue,
            Err(err) => {
                findings.push(finding(
                    FindingKind::CorruptDocument,
                    store,
                    &journal_path,
                    format!("action journal could not be read or validated: {err}"),
                ));
                continue;
            }
        };
        let running: Vec<_> = journal
            .entries
            .iter()
            .filter(|entry| entry.status == OperationStatus::Running)
            .collect();
        if running.is_empty() {
            continue;
        }
        let events = store.run_events(&record.run_id);
        for entry in running {
            let action_id = &entry.action.action_id;
            match &events {
                Ok(events) if events.iter().any(|event| matches!(
                    &event.kind,
                    RunEventKind::ActionFinished { action_id: finished, .. } if finished == action_id
                )) => {
                    // Confirmed complete before the interruption: the event
                    // log is the durable authority; not a finding.
                }
                Ok(_) => findings.push(finding(
                    FindingKind::InterruptedAction,
                    store,
                    &journal_path,
                    format!(
                        "action '{action_id}' was running at the interruption and the event log \
                         holds no completion event; the outcome is uncertain and requires a user \
                         decision (retry or skip) before the run resumes"
                    ),
                )),
                Err(err) => findings.push(finding(
                    FindingKind::InterruptedAction,
                    store,
                    &journal_path,
                    format!(
                        "action '{action_id}' was running at the interruption and the event log \
                         cannot be read ({err}); the outcome is uncertain and requires a user \
                         decision before the run resumes"
                    ),
                )),
            }
        }
    }
    Ok(())
}

/// Flags `project.lock` when its writer pid is verifiably dead (a stale
/// lock; removal is the explicit [`recover_stale_lock`] job). A live or
/// unverifiable holder produces no finding: a lock is never declared stale
/// without evidence.
fn audit_lock(store: &ProjectStore, findings: &mut Vec<RecoveryFinding>) {
    let path = store.root().join(LOCK_FILE);
    let Ok(content) = fs::read_to_string(&path) else {
        return;
    };
    let Some(pid) = parse_lock_pid(&content) else {
        return;
    };
    if process_alive(pid) == Some(false) {
        findings.push(finding(
            FindingKind::StaleLock,
            store,
            &path,
            format!(
                "lock names writer pid {pid}, which is not alive; the lock is stale and can be \
                 recovered explicitly with recover_stale_lock({pid})"
            ),
        ));
    }
}

/// Flags atomic-write temp files whose writer pid is verifiably dead
/// (orphaned interrupted writes). Files with a live or unverifiable pid,
/// and everything not matching the atomic-write pattern, are preserved.
fn audit_temp_files(
    store: &ProjectStore,
    findings: &mut Vec<RecoveryFinding>,
) -> Result<(), StorageError> {
    let mut candidates = Vec::new();
    collect_temp_files(store.root(), &mut candidates)?;
    candidates.sort();
    for (path, pid) in candidates {
        if process_alive(pid) == Some(false) {
            findings.push(finding(
                FindingKind::StaleTempFile,
                store,
                &path,
                format!(
                    "orphaned atomic-write temp file from writer pid {pid}, which is not alive; \
                     cleanup_stale_temp_files removes it explicitly"
                ),
            ));
        }
    }
    Ok(())
}

/// Imports an external edit of a recorded artifact (LM-015; DESIGN.md 11.2:
/// artifact records carry SHA-256 "so external edits can be detected"; the
/// edit is then imported explicitly, never silently absorbed).
///
/// Re-hashes the artifact file at its recorded project-relative path and
/// updates the artifact record's `sha256` in the revision document, which is
/// replaced atomically (a crash leaves the previous record intact). The
/// artifact file itself is never written: restoring pre-edit content is a
/// user action (for example re-running the workflow, which produces a new
/// revision).
///
/// # Errors
///
/// - [`StorageError::NotFound`] when the revision record or the artifact
///   file is missing (a missing file is never imported);
/// - [`StorageError::InvalidContract`] when the artifact id is not recorded
///   in the revision or the updated revision would be invalid;
/// - [`StorageError::PathEscape`] for unsafe revision ids or artifact paths;
/// - [`StorageError::CorruptManifest`] for an unreadable or invalid revision
///   record;
/// - [`StorageError::Io`] on read/write failures (the previous record is
///   left intact).
pub fn import_artifact(
    store: &ProjectStore,
    revision_id: &RevisionId,
    artifact_id: &ArtifactId,
) -> Result<Revision, StorageError> {
    let path = revision_path(store, revision_id)?;
    let bytes = fs::read(&path).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => StorageError::NotFound { path: path.clone() },
        _ => io_error(&path, err),
    })?;
    let revision: Revision = parse_with_migration(&path, &bytes)?;
    revision
        .validate()
        .map_err(|err| StorageError::InvalidContract {
            detail: err.to_string(),
        })?;
    let Some(artifact) = revision
        .artifacts
        .iter()
        .find(|artifact| &artifact.artifact_id == artifact_id)
    else {
        return Err(StorageError::InvalidContract {
            detail: format!("artifact '{artifact_id}' is not recorded in revision '{revision_id}'"),
        });
    };
    // Resolve the recorded path safely and hash the current content; a
    // missing file is refused (importing it would erase the hash record).
    let actual = store.hash_artifact(&artifact.path)?;
    let mut updated = revision.clone();
    let entry = updated
        .artifacts
        .iter_mut()
        .find(|artifact| &artifact.artifact_id == artifact_id)
        .expect("artifact presence checked above");
    entry.sha256 = Some(actual.clone());
    updated
        .validate()
        .map_err(|err| StorageError::InvalidContract {
            detail: err.to_string(),
        })?;
    store.save_revision(&updated)?;
    Ok(updated)
}

/// Recovers a stale `project.lock` explicitly (LM-015;
/// `docs/project-storage.md` §4: locks are never broken automatically;
/// detection is evidence-based and removal requires an exact pid match
/// with a dead — or caller-confirmed — holder).
///
/// The caller must have inspected the lock and observed `observed_pid` as
/// the recorded holder. The lock file is re-read immediately before removal
/// (TOCTOU guard):
///
/// - a missing lock is already recovered (idempotent success);
/// - a lock naming a different pid is refused: the lock changed since the
///   caller inspected it (a new writer took over), so re-inspect;
/// - a lock naming a pid that is verifiably alive is refused;
/// - a lock naming `observed_pid` whose holder is verifiably dead is
///   removed;
/// - on platforms without a dependency-free liveness check (Windows) the
///   caller's explicit confirmation is the gate: the lock must still name
///   `observed_pid` (see [`process_alive`]).
///
/// # Errors
///
/// Returns [`StorageError::LockHeld`] when the lock must not be removed
/// (changed holder, live holder, unparseable content) and
/// [`StorageError::Io`] on read or removal failures.
pub fn recover_stale_lock(store: &ProjectStore, observed_pid: u32) -> Result<(), StorageError> {
    let path = store.root().join(LOCK_FILE);
    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(io_error(&path, err)),
    };
    let Some(pid) = parse_lock_pid(&content) else {
        // Unparseable holder information: never attribute a lock we cannot
        // read; the caller must resolve it out of band.
        return Err(StorageError::LockHeld {
            path,
            holder: format!("unparseable holder information: {}", content.trim()),
        });
    };
    if pid != observed_pid {
        return Err(StorageError::LockHeld {
            path,
            holder: format!(
                "pid={pid} started (caller observed pid={observed_pid}; the lock changed, \
                 re-inspect)"
            ),
        });
    }
    if process_alive(pid) == Some(true) {
        return Err(StorageError::LockHeld {
            path,
            holder: format!("pid={pid} is alive"),
        });
    }
    fs::remove_file(&path).map_err(|err| io_error(&path, err))?;
    Ok(())
}

/// Removes orphaned atomic-write temp files (LM-015 safe cleanup; DESIGN.md
/// 7.3: "Preserve diagnostic evidence" — only residue this tool's own
/// interrupted writes could have left is removed, and only with evidence).
///
/// Removes only regular files matching the atomic-write temp pattern
/// `.<file-name>.<pid>.tmp` whose `pid` is verifiably not alive (see
/// [`process_alive`]). Live-pid files, unverifiable-pid files (Windows),
/// non-matching files, directories and symlinked paths are preserved.
/// Returns the project-relative paths removed, in deterministic order.
///
/// # Errors
///
/// Returns [`StorageError::Io`] when the project tree cannot be listed or a
/// stale temp file cannot be removed.
pub fn cleanup_stale_temp_files(store: &ProjectStore) -> Result<Vec<String>, StorageError> {
    let mut candidates = Vec::new();
    collect_temp_files(store.root(), &mut candidates)?;
    candidates.sort();
    let mut removed = Vec::new();
    for (path, pid) in candidates {
        if process_alive(pid) == Some(false) {
            fs::remove_file(&path).map_err(|err| io_error(&path, err))?;
            removed.push(relative_path(store, &path));
        }
    }
    Ok(removed)
}

/// Parses a revision document from disk strictly: migration dispatch, record
/// validation, file-name match and project ownership (the same checks
/// [`ProjectStore::revisions`](crate::storage::ProjectStore::revisions)
/// applies, for a single document).
///
/// # Errors
///
/// Returns a human-readable diagnostic on any violation.
fn parse_revision_document(store: &ProjectStore, path: &Path) -> Result<Revision, String> {
    let bytes = fs::read(path).map_err(|err| format!("cannot be read: {err}"))?;
    let revision: Revision =
        parse_with_migration(path, &bytes).map_err(|err| format!("cannot be parsed: {err}"))?;
    revision
        .validate()
        .map_err(|err| format!("invalid record: {err}"))?;
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    if stem != revision.revision_id.as_str() {
        return Err(format!(
            "file name '{stem}' does not match revision id '{}'",
            revision.revision_id
        ));
    }
    if revision.project_id != *store.project_id() {
        return Err(format!(
            "revision belongs to project '{}' instead of '{}'",
            revision.project_id,
            store.project_id()
        ));
    }
    Ok(revision)
}

/// Reads and validates one run record with the integrity checks
/// [`ProjectStore::validate`](crate::storage::ProjectStore::validate) applies
/// (record validity, directory-name match, project ownership), tolerantly.
///
/// # Errors
///
/// Returns a human-readable diagnostic on any violation.
fn parse_run_record(store: &ProjectStore, path: &Path) -> Result<RunRecord, String> {
    let bytes = fs::read(path).map_err(|err| format!("cannot be read: {err}"))?;
    let record: RunRecord =
        parse_with_migration(path, &bytes).map_err(|err| format!("cannot be parsed: {err}"))?;
    record
        .validate()
        .map_err(|err| format!("invalid record: {err}"))?;
    let stem = path
        .parent()
        .and_then(|parent| parent.file_stem())
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    if stem != record.run_id.as_str() {
        return Err(format!(
            "directory name '{stem}' does not match run id '{}'",
            record.run_id
        ));
    }
    if record.project_id != *store.project_id() {
        return Err(format!(
            "run record belongs to project '{}' instead of '{}'",
            record.project_id,
            store.project_id()
        ));
    }
    Ok(record)
}

/// Reads and validates one run state cache, tolerantly.
///
/// # Errors
///
/// Returns a human-readable diagnostic on any violation.
fn parse_run_state(path: &Path) -> Result<RunStateRecord, String> {
    let bytes = fs::read(path).map_err(|err| format!("cannot be read: {err}"))?;
    let state: RunStateRecord =
        parse_with_migration(path, &bytes).map_err(|err| format!("cannot be parsed: {err}"))?;
    state
        .validate()
        .map_err(|err| format!("invalid record: {err}"))?;
    Ok(state)
}

/// Resolves the revision record path `revisions/<id>.json` for `revision_id`
/// with the file-name stem safety rules.
fn revision_path(store: &ProjectStore, revision_id: &RevisionId) -> Result<PathBuf, StorageError> {
    check_file_stem("revision", revision_id.as_str())?;
    Ok(store
        .root()
        .join(REVISIONS_DIR)
        .join(format!("{}.json", revision_id.as_str())))
}

/// Builds one finding with a project-relative evidence path.
fn finding(
    kind: FindingKind,
    store: &ProjectStore,
    path: &Path,
    detail: String,
) -> RecoveryFinding {
    RecoveryFinding {
        kind,
        path: relative_path(store, path),
        detail,
    }
}

/// Renders `path` project-relative (portable diagnostics only; DESIGN.md
/// 13.1). Paths outside the project root are rendered lossily as-is.
fn relative_path(store: &ProjectStore, path: &Path) -> String {
    path.strip_prefix(store.root())
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// Parses the writer pid from lock content (`pid=<id> started=<epoch>s`).
fn parse_lock_pid(content: &str) -> Option<u32> {
    content
        .split_whitespace()
        .find_map(|token| token.strip_prefix("pid="))
        .and_then(|value| value.parse().ok())
}

/// Parses the writer pid from an atomic-write temp file name
/// (`.<file-name>.<pid>.tmp`; the same pattern
/// [`atomic_write`](crate::storage) produces). Files that do not match the
/// pattern exactly are not reported (`None`): only this tool's own orphaned
/// writes are candidates.
fn parse_temp_pid(path: &Path) -> Option<u32> {
    let name = path.file_name()?.to_str()?;
    let rest = name.strip_prefix('.')?.strip_suffix(".tmp")?;
    let (_, pid) = rest.rsplit_once('.')?;
    pid.parse().ok()
}

/// Collects every regular file under `dir` (not following symlinked
/// directories or files), in unspecified order.
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), StorageError> {
    let entries = fs::read_dir(dir).map_err(|err| io_error(dir, err))?;
    for entry in entries {
        let entry = entry.map_err(|err| io_error(dir, err))?;
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_files(&path, out)?;
        } else if file_type.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

/// Collects every regular file under `dir` matching the atomic-write temp
/// pattern, paired with its writer pid (not following symlinks).
fn collect_temp_files(dir: &Path, out: &mut Vec<(PathBuf, u32)>) -> Result<(), StorageError> {
    let entries = fs::read_dir(dir).map_err(|err| io_error(dir, err))?;
    for entry in entries {
        let entry = entry.map_err(|err| io_error(dir, err))?;
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_temp_files(&path, out)?;
        } else if file_type.is_file()
            && let Some(pid) = parse_temp_pid(&path)
        {
            out.push((path, pid));
        }
    }
    Ok(())
}

fn io_error(path: impl Into<PathBuf>, err: io::Error) -> StorageError {
    StorageError::Io {
        path: path.into(),
        detail: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_pid_parsing_matches_the_lock_format() {
        assert_eq!(parse_lock_pid("pid=4242 started=1735366800s"), Some(4242));
        assert_eq!(parse_lock_pid("  pid=7 started=1s extra"), Some(7));
        assert_eq!(parse_lock_pid("unknown holder"), None);
        assert_eq!(parse_lock_pid("pid=abc started=1s"), None);
    }

    #[test]
    fn temp_file_parsing_matches_atomic_write_names() {
        // atomic_write produces `.<file-name>.<pid>.tmp` siblings.
        assert_eq!(
            parse_temp_pid(Path::new("/p/.project.json.42.tmp")),
            Some(42)
        );
        assert_eq!(parse_temp_pid(Path::new("/p/.actions.json.7.tmp")), Some(7));
        // Not the pattern: preserved.
        assert_eq!(parse_temp_pid(Path::new("/p/.hidden.tmp")), None);
        assert_eq!(parse_temp_pid(Path::new("/p/notes.txt")), None);
        assert_eq!(parse_temp_pid(Path::new("/p/.a.b.notmp")), None);
    }
}
