//! Portable project storage (LM-003, LM-015; DESIGN.md 6, 11, 13).
//!
//! Implements the project layout, atomic manifest/revision writes, the
//! locking strategy, migration dispatch and path-security rules described in
//! `docs/project-storage.md`. Storage depends only on the LM-002 contract
//! types; it contains no engine-specific code.
//!
//! LM-015 adds the action journal (`runs/<run_id>/actions.json`): the durable
//! intent/completion records the run engine writes around every side effect
//! (DESIGN.md 11.3), persisted with the same atomic-write primitive as every
//! other document. Recovery policy (stale locks, hash reconciliation, safe
//! cleanup) lives in the [`crate::recovery`] module.
//!
//! Security notes (DESIGN.md 13.1):
//! - All artifact paths are project-relative; absolute paths, drive letters,
//!   backslash separators and `..` segments are rejected.
//! - Symlink and (on Windows) junction escapes are rejected by
//!   canonicalizing each resolved component and re-checking containment in
//!   the project root. A residual time-of-check/time-of-use window remains
//!   between resolution and file access; LM-015 reconciliation
//!   ([`crate::recovery::audit`]) re-validates resolved paths and detects
//!   content drift through recorded hashes rather than closing the window at
//!   the syscall layer.
//! - Secrets and machine-specific paths never enter portable content: only
//!   project-relative paths and hashes are persisted.

use std::cmp::Ordering;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use crate::contracts::CONTRACT_VERSION;
use crate::error::{ContractError, ErrorCategory};
use crate::feedback::FeedbackRecord;
use crate::id::{MaterialId, MaterialRevisionId, PlanId, ProjectId, ReferenceId, RunId};
use crate::material::MaterialRevisionRecord;
use crate::plan::{Plan, PlanSummary};
use crate::records::{ProjectManifest, Reference, Revision, RunRecord};
use crate::run::{ActionJournal, RunEvent, RunStateRecord};

/// Name of the versioned project manifest inside the project root.
pub const MANIFEST_FILE: &str = "project.json";
/// Name of the exclusive project lock file inside the project root.
pub const LOCK_FILE: &str = "project.lock";
/// Directory holding revision records.
pub const REVISIONS_DIR: &str = "revisions";
/// Directory holding one subdirectory per run (`runs/<run_id>/`; DESIGN.md 11.3).
pub const RUNS_DIR: &str = "runs";
/// Name of the run record inside a run directory.
pub const RUN_RECORD_FILE: &str = "run.json";
/// Name of the persisted run state cache inside a run directory.
pub const RUN_STATE_FILE: &str = "run_state.json";
/// Name of the persisted action journal inside a run directory (LM-015;
/// DESIGN.md 11.3: durable intent/completion records written around every
/// side effect). Created lazily on the first scheduled action; a run without
/// the file simply has no journaled actions.
pub const RUN_ACTIONS_FILE: &str = "actions.json";
/// Name of the append-only run event log inside a run directory.
pub const RUN_EVENTS_FILE: &str = "events.jsonl";
/// Name of the durable cancellation marker inside a run directory. Its
/// presence means cancellation was requested for that run (cross-process
/// cancellation hook; LM-005).
pub const RUN_CANCEL_FILE: &str = "cancel";
/// Directory holding one subdirectory per plan (`plans/<plan_id>/`;
/// LM-013, DESIGN.md 5.3: plans and summaries are persisted). Created
/// lazily on the first plan save; deliberately not part of
/// [`LAYOUT_DIRS`] so existing project layouts stay valid.
pub const PLANS_DIR: &str = "plans";
/// Name of the persisted plan document inside a plan directory.
pub const PLAN_FILE: &str = "plan.json";
/// Name of the persisted plan summary inside a plan directory.
pub const PLAN_SUMMARY_FILE: &str = "summary.json";
/// Directory holding one subdirectory per feedback-loop record
/// (`feedback/<run_id>/`; LM-014, DESIGN.md 3.5: the loop audit record).
/// Created lazily on the first record save; deliberately not part of
/// [`LAYOUT_DIRS`] so existing project layouts stay valid.
pub const FEEDBACK_DIR: &str = "feedback";
/// Name of the persisted feedback-record document inside a feedback
/// directory.
pub const FEEDBACK_RECORD_FILE: &str = "record.json";
/// Directory holding reference records and imported raster content
/// (`references/<reference_id>/`; LM-017, DESIGN.md 6.1). Part of
/// [`LAYOUT_DIRS`] (created by `init`); per-reference subdirectories are
/// created lazily on the first save.
pub const REFERENCES_DIR: &str = "references";
/// Name of the persisted reference record inside a reference directory.
pub const REFERENCE_RECORD_FILE: &str = "record.json";
/// Directory holding one subdirectory per material with its material
/// revision records
/// (`materials/<material_id>/revisions/<revision_id>.json`; LM-019,
/// DESIGN.md 9.1: base geometry and material revisions stay
/// independently traceable). Created lazily on the first material
/// revision save; deliberately not part of [`LAYOUT_DIRS`] so existing
/// project layouts stay valid (the plans/feedback precedent).
pub const MATERIALS_DIR: &str = "materials";
/// Directory holding one file per material revision inside a material
/// directory.
pub const MATERIAL_REVISIONS_DIR: &str = "revisions";
/// Layout directories created by [`ProjectStore::init`] (DESIGN.md 11.1).
pub const LAYOUT_DIRS: [&str; 5] = [
    REFERENCES_DIR,
    REVISIONS_DIR,
    RUNS_DIR,
    "exports",
    "evidence",
];

/// Structured storage error with a DESIGN.md 11.4 category mapping.
#[derive(Debug)]
pub enum StorageError {
    /// Filesystem I/O failed.
    Io {
        /// Path involved in the failed operation.
        path: PathBuf,
        /// Human-readable failure detail.
        detail: String,
    },
    /// A persisted document could not be parsed or failed an integrity check.
    CorruptManifest {
        /// Path of the corrupt document.
        path: PathBuf,
        /// Human-readable failure detail.
        detail: String,
    },
    /// A contract record supplied by the caller failed validation.
    InvalidContract {
        /// Human-readable validation failure detail.
        detail: String,
    },
    /// The project is already initialized at this location.
    AlreadyInitialized {
        /// Project root that already contains a manifest.
        path: PathBuf,
    },
    /// The document version is newer than any version this build understands.
    FutureVersion {
        /// Version found in the document.
        found: u32,
        /// Version supported by this build.
        supported: u32,
    },
    /// The document version is older than the supported version and no
    /// migration is registered for it.
    MigrationUnavailable {
        /// Version found in the document.
        found: u32,
        /// Version supported by this build.
        supported: u32,
    },
    /// Another writer holds the project lock.
    LockHeld {
        /// Path of the held lock file.
        path: PathBuf,
        /// Holder information recorded by the lock holder, if readable.
        holder: String,
    },
    /// A path would escape the project (traversal, absolute path, symlink or
    /// junction escape).
    PathEscape {
        /// The offending project-relative path.
        path: String,
        /// Human-readable reason.
        reason: String,
    },
    /// A required file does not exist.
    NotFound {
        /// Missing path.
        path: PathBuf,
    },
    /// A file's computed hash does not match the recorded hash.
    HashMismatch {
        /// Project-relative artifact path.
        path: String,
        /// Hash recorded in the contract.
        expected: String,
        /// Hash computed from the file contents.
        actual: String,
    },
}

impl StorageError {
    /// Returns the high-level category of this error (DESIGN.md 11.4).
    #[must_use]
    pub fn category(&self) -> ErrorCategory {
        match self {
            Self::Io { .. } => ErrorCategory::InternalFault,
            Self::CorruptManifest { .. }
            | Self::InvalidContract { .. }
            | Self::AlreadyInitialized { .. }
            | Self::PathEscape { .. }
            | Self::NotFound { .. }
            | Self::HashMismatch { .. } => ErrorCategory::InvalidInput,
            Self::FutureVersion { .. } | Self::MigrationUnavailable { .. } => {
                ErrorCategory::UnsupportedVersion
            }
            Self::LockHeld { .. } => ErrorCategory::ResourceExhausted,
        }
    }
}

impl From<ContractError> for StorageError {
    fn from(err: ContractError) -> Self {
        Self::InvalidContract {
            detail: err.to_string(),
        }
    }
}

impl std::error::Error for StorageError {}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io { path, detail } => write!(f, "I/O error at {}: {detail}", path.display()),
            Self::CorruptManifest { path, detail } => {
                write!(f, "corrupt document {}: {detail}", path.display())
            }
            Self::InvalidContract { detail } => write!(f, "invalid contract: {detail}"),
            Self::AlreadyInitialized { path } => {
                write!(f, "project already initialized at {}", path.display())
            }
            Self::FutureVersion { found, supported } => {
                write!(
                    f,
                    "document version {found} is newer than the newest supported version \
                     {supported}; upgrade LibreModeler"
                )
            }
            Self::MigrationUnavailable { found, supported } => {
                write!(
                    f,
                    "document version {found} is older than supported version {supported} \
                     and no migration is registered"
                )
            }
            Self::LockHeld { path, holder } => {
                write!(
                    f,
                    "project lock {} is held by another writer ({holder})",
                    path.display()
                )
            }
            Self::PathEscape { path, reason } => {
                write!(f, "path '{path}' escapes the project: {reason}")
            }
            Self::NotFound { path } => write!(f, "file not found: {}", path.display()),
            Self::HashMismatch {
                path,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "artifact '{path}' hash mismatch: recorded {expected}, found {actual}"
                )
            }
        }
    }
}

/// Computes the SHA-256 hex digest (64 lowercase characters) of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut acc, byte| {
            let _ = write!(acc, "{byte:02x}");
            acc
        })
}

/// Computes the SHA-256 hex digest of a file's contents.
///
/// # Errors
///
/// Returns [`StorageError::Io`] when the file cannot be read and
/// [`StorageError::NotFound`] when it does not exist.
pub fn hash_file(path: &Path) -> Result<String, StorageError> {
    let bytes = fs::read(path).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => StorageError::NotFound {
            path: path.to_path_buf(),
        },
        _ => StorageError::Io {
            path: path.to_path_buf(),
            detail: err.to_string(),
        },
    })?;
    Ok(sha256_hex(&bytes))
}

fn io_error(path: impl Into<PathBuf>, err: io::Error) -> StorageError {
    StorageError::Io {
        path: path.into(),
        detail: err.to_string(),
    }
}

fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Checks that `relative` is a safe project-relative path (lexical rules).
///
/// # Errors
///
/// Returns [`StorageError::PathEscape`] when the path is absolute, carries a
/// drive letter, uses backslashes, contains `..` or empty segments, or is
/// empty.
fn check_relative(relative: &str) -> Result<(), StorageError> {
    crate::evidence::validate_relative_path(relative).map_err(|err| StorageError::PathEscape {
        path: relative.to_owned(),
        reason: err.to_string(),
    })
}

/// Resolves a project-relative path against `root`, rejecting escapes through
/// symlinks or junctions (DESIGN.md 13.1).
///
/// Each component is canonicalized as soon as it exists; a resolved path that
/// leaves the canonical project root is rejected. The returned path is the
/// fully resolved location, safe to read or hash.
///
/// # Errors
///
/// Returns [`StorageError::PathEscape`] for lexical escapes or symlink/junction
/// escapes, and [`StorageError::Io`] when the project root cannot be
/// canonicalized.
fn resolve_within(root: &Path, relative: &str) -> Result<PathBuf, StorageError> {
    check_relative(relative)?;
    let root = root.canonicalize().map_err(|err| io_error(root, err))?;
    let mut current = root.clone();
    for segment in relative.split('/') {
        current = current.join(segment);
        if let Ok(resolved) = current.canonicalize() {
            if !resolved.starts_with(&root) {
                return Err(StorageError::PathEscape {
                    path: relative.to_owned(),
                    reason: "path resolves outside the project root".to_owned(),
                });
            }
            current = resolved;
        }
    }
    Ok(current)
}

/// Writes `bytes` to `path` atomically: a sibling temporary file is written,
/// flushed and synced, then renamed over the target. On any failure the
/// temporary file is removed and the original target is left untouched.
///
/// # Errors
///
/// Returns [`StorageError::Io`] when the temporary file cannot be written or
/// renamed. Directory durability (fsync of the parent directory) is attempted
/// on Unix where the platform supports it.
/// Crate-internal: the reference interpretation module (LM-017) copies
/// imported raster content with the same atomic write semantics.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| io_error(parent, err))?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| StorageError::Io {
            path: path.to_path_buf(),
            detail: "path has no file name component".to_owned(),
        })?;
    let tmp = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));

    let write_result = (|| -> io::Result<()> {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(io_error(&tmp, err));
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(io_error(path, err));
    }
    // Best-effort directory durability on Unix (POSIX rename durability).
    #[cfg(unix)]
    if let Some(dir) = path.parent().and_then(|parent| File::open(parent).ok()) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Checks that an identifier is safe to use as a file name stem.
///
/// Identifier token rules (LM-002) allow most characters; storage additionally
/// rejects path separators and the special directory names `.` and `..`.
///
/// # Errors
///
/// Returns [`StorageError::PathEscape`] when the identifier is not safe as a
/// file name.
///
/// Crate-internal: the recovery module (LM-015) resolves revision record
/// paths with the same stem safety rules.
pub(crate) fn check_file_stem(kind: &str, id: &str) -> Result<(), StorageError> {
    if id.contains('/') || id.contains('\\') || id == "." || id == ".." {
        return Err(StorageError::PathEscape {
            path: id.to_owned(),
            reason: format!("{kind} id is not safe to use as a file name"),
        });
    }
    Ok(())
}

/// Dispatches document-version migration (DESIGN.md 11.1).
///
/// - `found == CONTRACT_VERSION`: accepted as-is.
/// - `found > CONTRACT_VERSION`: clear [`StorageError::FutureVersion`]
///   rejection; this build cannot understand newer documents.
/// - `found < CONTRACT_VERSION`: migration dispatch. LM-003 registers no
///   migrations (version 1 is the first), so older documents are rejected with
///   [`StorageError::MigrationUnavailable`]. Future assignments register
///   migrations here.
fn migrate_version(found: u32) -> Result<(), StorageError> {
    match found.cmp(&CONTRACT_VERSION) {
        Ordering::Equal => Ok(()),
        Ordering::Greater => Err(StorageError::FutureVersion {
            found,
            supported: CONTRACT_VERSION,
        }),
        Ordering::Less => {
            // Migration dispatch: this build registers no migrations because
            // version 1 is the first contract version. A future assignment that
            // bumps CONTRACT_VERSION registers (from -> to) migrations here and
            // executes them; until one exists, fail closed with a structured
            // error rather than guessing at older layouts.
            Err(StorageError::MigrationUnavailable {
                found,
                supported: CONTRACT_VERSION,
            })
        }
    }
}

/// Parses `bytes` as `T`, dispatching on the document's `contract_version`
/// before full deserialization so version problems get structured errors.
///
/// Crate-internal: the recovery module (LM-015) parses documents with
/// per-document tolerance, outside the strict loaders in this module.
pub(crate) fn parse_with_migration<T>(path: &Path, bytes: &[u8]) -> Result<T, StorageError>
where
    T: serde::de::DeserializeOwned,
{
    let probe: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|err| StorageError::CorruptManifest {
            path: path.to_path_buf(),
            detail: format!("not valid JSON: {err}"),
        })?;
    let found = probe
        .get("contract_version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| StorageError::CorruptManifest {
            path: path.to_path_buf(),
            detail: "missing 'contract_version' field".to_owned(),
        })?;
    let found = u32::try_from(found).map_err(|_| StorageError::CorruptManifest {
        path: path.to_path_buf(),
        detail: "'contract_version' is out of range".to_owned(),
    })?;
    migrate_version(found)?;
    serde_json::from_slice(bytes).map_err(|err| StorageError::CorruptManifest {
        path: path.to_path_buf(),
        detail: err.to_string(),
    })
}

/// An exclusive advisory lock on a project (see `docs/project-storage.md`).
///
/// The lock is released when the guard is dropped (the lock file is removed).
/// Locks held by crashed processes are **not** automatically broken; LM-015
/// removes them only via the explicit, user-confirmed
/// [`crate::recovery::recover_stale_lock`].
#[derive(Debug)]
pub struct ProjectLock {
    path: PathBuf,
}

impl ProjectLock {
    /// Returns the path of the lock file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ProjectLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// A portable project on disk (DESIGN.md 11.1, 11.2).
#[derive(Debug)]
pub struct ProjectStore {
    root: PathBuf,
    manifest: ProjectManifest,
}

impl ProjectStore {
    /// Initializes a new project at `root`.
    ///
    /// Creates the DESIGN.md 11.1 layout (`project.json`, `references/`,
    /// `revisions/`, `runs/`, `exports/`, `evidence/`) and writes the versioned
    /// manifest atomically. Refuses to clobber an existing manifest.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::AlreadyInitialized`] when a manifest already
    /// exists, [`StorageError::InvalidContract`] for an invalid project name,
    /// or [`StorageError::Io`] on filesystem failures.
    pub fn init(
        root: impl Into<PathBuf>,
        project_id: ProjectId,
        name: impl Into<String>,
    ) -> Result<Self, StorageError> {
        let root = root.into();
        let manifest_path = root.join(MANIFEST_FILE);
        if manifest_path.exists() {
            return Err(StorageError::AlreadyInitialized { path: root });
        }
        fs::create_dir_all(&root).map_err(|err| io_error(&root, err))?;
        if manifest_path.exists() {
            // Another writer initialized between the check and the create.
            return Err(StorageError::AlreadyInitialized { path: root });
        }
        for dir in LAYOUT_DIRS {
            fs::create_dir_all(root.join(dir)).map_err(|err| io_error(root.join(dir), err))?;
        }
        let manifest = ProjectManifest::try_new(project_id, name).map_err(StorageError::from)?;
        let bytes = serde_json::to_vec_pretty(&manifest).map_err(|err| StorageError::Io {
            path: manifest_path.clone(),
            detail: err.to_string(),
        })?;
        atomic_write(&manifest_path, &bytes)?;
        Ok(Self { root, manifest })
    }

    /// Reopens an existing project at `root`.
    ///
    /// Reads and validates the manifest through migration dispatch; a future
    /// version is rejected clearly and no migration is attempted for unknown
    /// older versions.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] when the manifest is missing,
    /// [`StorageError::FutureVersion`] / [`StorageError::MigrationUnavailable`]
    /// for unsupported versions, [`StorageError::CorruptManifest`] for invalid
    /// documents, or [`StorageError::Io`] on read failures.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StorageError> {
        let root = root.into();
        let manifest_path = root.join(MANIFEST_FILE);
        let bytes = fs::read(&manifest_path).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => StorageError::NotFound {
                path: manifest_path.clone(),
            },
            _ => io_error(&manifest_path, err),
        })?;
        let manifest: ProjectManifest = parse_with_migration(&manifest_path, &bytes)?;
        manifest.validate()?;
        Ok(Self { root, manifest })
    }

    /// Returns the project root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the loaded project manifest.
    #[must_use]
    pub fn manifest(&self) -> &ProjectManifest {
        &self.manifest
    }

    /// Returns the project identifier from the manifest.
    #[must_use]
    pub fn project_id(&self) -> &ProjectId {
        &self.manifest.project_id
    }

    /// Acquires the exclusive project lock.
    ///
    /// The lock is an exclusive `project.lock` file created with
    /// create-new semantics; the holder records its process id and start time
    /// for diagnostics. A conflicting writer receives
    /// [`StorageError::LockHeld`] with the holder information. Stale locks
    /// from crashed processes are not broken automatically; remove them with
    /// [`crate::recovery::recover_stale_lock`] after confirming the holder.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::LockHeld`] when another writer holds the lock
    /// and [`StorageError::Io`] on other filesystem failures.
    pub fn lock(&self) -> Result<ProjectLock, StorageError> {
        let path = self.root.join(LOCK_FILE);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let holder = format!("pid={} started={}s", std::process::id(), unix_seconds());
                let _ = file.write_all(holder.as_bytes());
                let _ = file.flush();
                Ok(ProjectLock { path })
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                let holder = fs::read_to_string(&path)
                    .unwrap_or_else(|_| "unknown holder".to_owned())
                    .trim()
                    .to_owned();
                Err(StorageError::LockHeld {
                    path,
                    holder: if holder.is_empty() {
                        "unknown holder".to_owned()
                    } else {
                        holder
                    },
                })
            }
            Err(err) => Err(io_error(&path, err)),
        }
    }

    /// Saves a revision record atomically to `revisions/<id>.json`.
    ///
    /// The revision must belong to this project and every artifact it lists
    /// must be owned by it (record validation).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidContract`] for invalid or foreign
    /// revisions, [`StorageError::PathEscape`] for unsafe revision ids and
    /// [`StorageError::Io`] on write failures. On failure the previously
    /// stored revision (if any) is left intact.
    pub fn save_revision(&self, revision: &Revision) -> Result<(), StorageError> {
        revision.validate()?;
        if revision.project_id != self.manifest.project_id {
            return Err(StorageError::InvalidContract {
                detail: "revision does not belong to this project".to_owned(),
            });
        }
        check_file_stem("revision", revision.revision_id.as_str())?;
        let path = self
            .root
            .join(REVISIONS_DIR)
            .join(format!("{}.json", revision.revision_id.as_str()));
        let bytes = serde_json::to_vec_pretty(revision).map_err(|err| StorageError::Io {
            path: path.clone(),
            detail: err.to_string(),
        })?;
        atomic_write(&path, &bytes)
    }

    /// Reads all revision records from `revisions/`, in file-name order.
    ///
    /// Each record is parsed through migration dispatch and checked for
    /// integrity: its file name must match its revision id and it must belong
    /// to this project.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CorruptManifest`] for unreadable, future-version,
    /// un-migratable, misnamed or foreign revision documents, and
    /// [`StorageError::Io`] on read failures.
    pub fn revisions(&self) -> Result<Vec<Revision>, StorageError> {
        let dir = self.root.join(REVISIONS_DIR);
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
            .map_err(|err| io_error(&dir, err))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        entries.sort();
        let mut revisions = Vec::new();
        for path in entries {
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let bytes = fs::read(&path).map_err(|err| io_error(&path, err))?;
            let revision: Revision = parse_with_migration(&path, &bytes)?;
            revision.validate()?;
            let stem = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            if stem != revision.revision_id.as_str() {
                let detail = format!(
                    "file name '{stem}' does not match revision id '{}'",
                    revision.revision_id
                );
                return Err(StorageError::CorruptManifest { path, detail });
            }
            if revision.project_id != self.manifest.project_id {
                return Err(StorageError::CorruptManifest {
                    path,
                    detail: "revision belongs to a different project".to_owned(),
                });
            }
            revisions.push(revision);
        }
        Ok(revisions)
    }

    /// Resolves the directory of run `run_id` inside `runs/`, applying the
    /// file-name stem safety rules (run ids are token-checked ids and may
    /// contain characters like `/` or `..`).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::PathEscape`] when the run id is not safe as a
    /// file name.
    fn run_dir(&self, run_id: &RunId) -> Result<PathBuf, StorageError> {
        check_file_stem("run", run_id.as_str())?;
        Ok(self.root.join(RUNS_DIR).join(run_id.as_str()))
    }

    /// Saves a run record atomically to `runs/<run_id>/run.json`.
    ///
    /// The run must belong to this project (record validation).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidContract`] for invalid or foreign
    /// records, [`StorageError::PathEscape`] for unsafe run ids and
    /// [`StorageError::Io`] on write failures.
    pub fn save_run(&self, record: &RunRecord) -> Result<(), StorageError> {
        record.validate()?;
        if record.project_id != self.manifest.project_id {
            return Err(StorageError::InvalidContract {
                detail: "run record does not belong to this project".to_owned(),
            });
        }
        let dir = self.run_dir(&record.run_id)?;
        let path = dir.join(RUN_RECORD_FILE);
        let bytes = serde_json::to_vec_pretty(record).map_err(|err| StorageError::Io {
            path: path.clone(),
            detail: err.to_string(),
        })?;
        atomic_write(&path, &bytes)
    }

    /// Saves the run state cache atomically to `runs/<run_id>/run_state.json`.
    ///
    /// The state must belong to the same run as `record`; the run record is
    /// not rewritten here.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidContract`] for invalid states or a
    /// run-id mismatch, [`StorageError::PathEscape`] for unsafe run ids and
    /// [`StorageError::Io`] on write failures.
    pub fn save_run_state(
        &self,
        record: &RunRecord,
        state: &RunStateRecord,
    ) -> Result<(), StorageError> {
        state.validate()?;
        if state.run_id != record.run_id {
            return Err(StorageError::InvalidContract {
                detail: format!(
                    "run state belongs to run '{}' but the record is for run '{}'",
                    state.run_id, record.run_id
                ),
            });
        }
        let dir = self.run_dir(&record.run_id)?;
        let path = dir.join(RUN_STATE_FILE);
        let bytes = serde_json::to_vec_pretty(state).map_err(|err| StorageError::Io {
            path: path.clone(),
            detail: err.to_string(),
        })?;
        atomic_write(&path, &bytes)
    }

    /// Reads the run record from `runs/<run_id>/run.json`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] when the record is missing,
    /// [`StorageError::CorruptManifest`] for unreadable, future-version,
    /// un-migratable, misnamed or foreign documents, and
    /// [`StorageError::Io`] on read failures.
    pub fn load_run_record(&self, run_id: &RunId) -> Result<RunRecord, StorageError> {
        let dir = self.run_dir(run_id)?;
        let path = dir.join(RUN_RECORD_FILE);
        let bytes = fs::read(&path).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => StorageError::NotFound { path: path.clone() },
            _ => io_error(&path, err),
        })?;
        let record: RunRecord = parse_with_migration(&path, &bytes)?;
        record.validate()?;
        if record.run_id != *run_id {
            let detail = format!(
                "file content names run '{}' but '{RUN_RECORD_FILE}' was requested for run '{}'",
                record.run_id, run_id
            );
            return Err(StorageError::CorruptManifest { path, detail });
        }
        if record.project_id != self.manifest.project_id {
            return Err(StorageError::CorruptManifest {
                path,
                detail: "run record belongs to a different project".to_owned(),
            });
        }
        Ok(record)
    }

    /// Reads the run state cache from `runs/<run_id>/run_state.json`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] when the state file is missing,
    /// [`StorageError::CorruptManifest`] for unreadable, future-version,
    /// un-migratable or foreign documents, and [`StorageError::Io`] on read
    /// failures.
    pub fn load_run_state(&self, run_id: &RunId) -> Result<RunStateRecord, StorageError> {
        let dir = self.run_dir(run_id)?;
        let path = dir.join(RUN_STATE_FILE);
        let bytes = fs::read(&path).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => StorageError::NotFound { path: path.clone() },
            _ => io_error(&path, err),
        })?;
        let state: RunStateRecord = parse_with_migration(&path, &bytes)?;
        state.validate()?;
        if state.run_id != *run_id {
            let detail = format!(
                "file content names run '{}' but '{RUN_STATE_FILE}' was requested for run '{}'",
                state.run_id, run_id
            );
            return Err(StorageError::CorruptManifest { path, detail });
        }
        Ok(state)
    }

    /// Saves the action journal atomically to `runs/<run_id>/actions.json`
    /// (LM-015; DESIGN.md 11.3: "Persist checkpoints before and after side
    /// effects").
    ///
    /// The journal must belong to the same run as its entries; the whole
    /// journal is replaced atomically, so a crash leaves either the previous
    /// journal or the new one on disk, never a mixture.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidContract`] for an invalid journal or a
    /// run-id mismatch, [`StorageError::PathEscape`] for unsafe run ids and
    /// [`StorageError::Io`] on write failures.
    pub fn save_action_journal(&self, journal: &ActionJournal) -> Result<(), StorageError> {
        journal.validate()?;
        let dir = self.run_dir(&journal.run_id)?;
        let path = dir.join(RUN_ACTIONS_FILE);
        let bytes = serde_json::to_vec_pretty(journal).map_err(|err| StorageError::Io {
            path: path.clone(),
            detail: err.to_string(),
        })?;
        atomic_write(&path, &bytes)
    }

    /// Reads the action journal from `runs/<run_id>/actions.json`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] when the journal is missing (a run
    /// may not have scheduled any action yet),
    /// [`StorageError::CorruptManifest`] for unreadable, future-version,
    /// un-migratable or foreign documents, and [`StorageError::Io`] on read
    /// failures.
    pub fn load_action_journal(&self, run_id: &RunId) -> Result<ActionJournal, StorageError> {
        let dir = self.run_dir(run_id)?;
        let path = dir.join(RUN_ACTIONS_FILE);
        let bytes = fs::read(&path).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => StorageError::NotFound { path: path.clone() },
            _ => io_error(&path, err),
        })?;
        let journal: ActionJournal = parse_with_migration(&path, &bytes)?;
        journal.validate()?;
        if journal.run_id != *run_id {
            let detail = format!(
                "file content names run '{}' but '{RUN_ACTIONS_FILE}' was requested for run '{}'",
                journal.run_id, run_id
            );
            return Err(StorageError::CorruptManifest { path, detail });
        }
        Ok(journal)
    }

    /// Resolves the directory of plan `plan_id` inside `plans/`, applying
    /// the file-name stem safety rules (plan ids are token-checked ids and
    /// may contain characters like `/` or `..`).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::PathEscape`] when the plan id is not safe as
    /// a file name.
    fn plan_dir(&self, plan_id: &PlanId) -> Result<PathBuf, StorageError> {
        check_file_stem("plan", plan_id.as_str())?;
        Ok(self.root.join(PLANS_DIR).join(plan_id.as_str()))
    }

    /// Saves a plan atomically to `plans/<plan_id>/plan.json`.
    ///
    /// The plan must belong to this project (plan validation).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidContract`] for invalid or foreign
    /// plans, [`StorageError::PathEscape`] for unsafe plan ids and
    /// [`StorageError::Io`] on write failures.
    pub fn save_plan(&self, plan: &Plan) -> Result<(), StorageError> {
        plan.validate()?;
        if plan.project_id != self.manifest.project_id {
            return Err(StorageError::InvalidContract {
                detail: "plan does not belong to this project".to_owned(),
            });
        }
        let dir = self.plan_dir(&plan.plan_id)?;
        let path = dir.join(PLAN_FILE);
        let bytes = serde_json::to_vec_pretty(plan).map_err(|err| StorageError::Io {
            path: path.clone(),
            detail: err.to_string(),
        })?;
        atomic_write(&path, &bytes)
    }

    /// Reads the plan from `plans/<plan_id>/plan.json`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] when the plan is missing,
    /// [`StorageError::CorruptManifest`] for unreadable, future-version,
    /// un-migratable, misnamed or foreign documents, and
    /// [`StorageError::Io`] on read failures.
    pub fn load_plan(&self, plan_id: &PlanId) -> Result<Plan, StorageError> {
        let dir = self.plan_dir(plan_id)?;
        let path = dir.join(PLAN_FILE);
        let bytes = fs::read(&path).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => StorageError::NotFound { path: path.clone() },
            _ => io_error(&path, err),
        })?;
        let plan: Plan = parse_with_migration(&path, &bytes)?;
        plan.validate()?;
        if plan.plan_id != *plan_id {
            let detail = format!(
                "file content names plan '{}' but '{PLAN_FILE}' was requested for plan '{}'",
                plan.plan_id, plan_id
            );
            return Err(StorageError::CorruptManifest { path, detail });
        }
        if plan.project_id != self.manifest.project_id {
            return Err(StorageError::CorruptManifest {
                path,
                detail: "plan belongs to a different project".to_owned(),
            });
        }
        Ok(plan)
    }

    /// Saves a plan summary atomically to `plans/<plan_id>/summary.json`.
    ///
    /// The summary must belong to this project (summary validation).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidContract`] for invalid or foreign
    /// summaries, [`StorageError::PathEscape`] for unsafe plan ids and
    /// [`StorageError::Io`] on write failures.
    pub fn save_plan_summary(&self, summary: &PlanSummary) -> Result<(), StorageError> {
        summary.validate()?;
        if summary.project_id != self.manifest.project_id {
            return Err(StorageError::InvalidContract {
                detail: "plan summary does not belong to this project".to_owned(),
            });
        }
        let dir = self.plan_dir(&summary.plan_id)?;
        let path = dir.join(PLAN_SUMMARY_FILE);
        let bytes = serde_json::to_vec_pretty(summary).map_err(|err| StorageError::Io {
            path: path.clone(),
            detail: err.to_string(),
        })?;
        atomic_write(&path, &bytes)
    }

    /// Reads the plan summary from `plans/<plan_id>/summary.json`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] when the summary is missing,
    /// [`StorageError::CorruptManifest`] for unreadable, future-version,
    /// un-migratable, misnamed or foreign documents, and
    /// [`StorageError::Io`] on read failures.
    pub fn load_plan_summary(&self, plan_id: &PlanId) -> Result<PlanSummary, StorageError> {
        let dir = self.plan_dir(plan_id)?;
        let path = dir.join(PLAN_SUMMARY_FILE);
        let bytes = fs::read(&path).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => StorageError::NotFound { path: path.clone() },
            _ => io_error(&path, err),
        })?;
        let summary: PlanSummary = parse_with_migration(&path, &bytes)?;
        summary.validate()?;
        if summary.plan_id != *plan_id {
            let detail = format!(
                "file content names plan '{}' but '{PLAN_SUMMARY_FILE}' was requested for plan '{}'",
                summary.plan_id, plan_id
            );
            return Err(StorageError::CorruptManifest { path, detail });
        }
        if summary.project_id != self.manifest.project_id {
            return Err(StorageError::CorruptManifest {
                path,
                detail: "plan summary belongs to a different project".to_owned(),
            });
        }
        Ok(summary)
    }

    /// Resolves the directory of feedback record `run_id` inside
    /// `feedback/`, applying the same path-security rules as the plan
    /// directories.
    fn feedback_dir(&self, run_id: &RunId) -> Result<PathBuf, StorageError> {
        check_file_stem("feedback", run_id.as_str())?;
        Ok(self.root.join(FEEDBACK_DIR).join(run_id.as_str()))
    }

    /// Saves a feedback-loop record atomically to
    /// `feedback/<run_id>/record.json` (LM-014: the loop audit document —
    /// outcome, cycles, findings, interventions).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidContract`] for an invalid record,
    /// [`StorageError::PathEscape`] for unsafe run ids and
    /// [`StorageError::Io`] on write failures.
    pub fn save_feedback_record(&self, record: &FeedbackRecord) -> Result<(), StorageError> {
        record
            .validate()
            .map_err(|err| StorageError::InvalidContract {
                detail: err.to_string(),
            })?;
        let dir = self.feedback_dir(&record.run_id)?;
        let path = dir.join(FEEDBACK_RECORD_FILE);
        let bytes = serde_json::to_vec_pretty(record).map_err(|err| StorageError::Io {
            path: path.clone(),
            detail: err.to_string(),
        })?;
        atomic_write(&path, &bytes)
    }

    /// Reads a feedback-loop record from `feedback/<run_id>/record.json`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] when the record is missing,
    /// [`StorageError::CorruptManifest`] for unreadable, future-version or
    /// misnamed documents, and [`StorageError::Io`] on read failures.
    pub fn load_feedback_record(&self, run_id: &RunId) -> Result<FeedbackRecord, StorageError> {
        let dir = self.feedback_dir(run_id)?;
        let path = dir.join(FEEDBACK_RECORD_FILE);
        let bytes = fs::read(&path).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => StorageError::NotFound { path: path.clone() },
            _ => io_error(&path, err),
        })?;
        let record: FeedbackRecord = parse_with_migration(&path, &bytes)?;
        record
            .validate()
            .map_err(|err| StorageError::InvalidContract {
                detail: err.to_string(),
            })?;
        if record.run_id != *run_id {
            let detail = format!(
                "file content names run '{}' but '{FEEDBACK_RECORD_FILE}' was requested for run '{}'",
                record.run_id, run_id
            );
            return Err(StorageError::CorruptManifest { path, detail });
        }
        Ok(record)
    }

    /// Resolves the directory of reference `reference_id` inside
    /// `references/`, applying the file-name stem safety rules (reference
    /// ids are token-checked ids and may contain characters like `/` or
    /// `..`).
    ///
    /// The directory holds the reference record ([`REFERENCE_RECORD_FILE`])
    /// and, for raster imports (LM-017), the copied original content.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::PathEscape`] when the reference id is not
    /// safe as a file name.
    pub fn reference_dir(&self, reference_id: &ReferenceId) -> Result<PathBuf, StorageError> {
        check_file_stem("reference", reference_id.as_str())?;
        Ok(self.root.join(REFERENCES_DIR).join(reference_id.as_str()))
    }

    /// Saves a reference record atomically to
    /// `references/<reference_id>/record.json` (LM-017: DESIGN.md 6.1
    /// reference records with provenance).
    ///
    /// The reference must belong to this project (reference validation).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidContract`] for invalid or foreign
    /// references, [`StorageError::PathEscape`] for unsafe reference ids and
    /// [`StorageError::Io`] on write failures.
    pub fn save_reference(&self, reference: &Reference) -> Result<(), StorageError> {
        reference.validate()?;
        if reference.project_id != self.manifest.project_id {
            return Err(StorageError::InvalidContract {
                detail: "reference does not belong to this project".to_owned(),
            });
        }
        let dir = self.reference_dir(&reference.reference_id)?;
        let path = dir.join(REFERENCE_RECORD_FILE);
        let bytes = serde_json::to_vec_pretty(reference).map_err(|err| StorageError::Io {
            path: path.clone(),
            detail: err.to_string(),
        })?;
        atomic_write(&path, &bytes)
    }

    /// Reads a reference record from `references/<reference_id>/record.json`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] when the reference is missing,
    /// [`StorageError::CorruptManifest`] for unreadable, future-version,
    /// un-migratable, misnamed or foreign documents, and
    /// [`StorageError::Io`] on read failures.
    pub fn load_reference(&self, reference_id: &ReferenceId) -> Result<Reference, StorageError> {
        let dir = self.reference_dir(reference_id)?;
        let path = dir.join(REFERENCE_RECORD_FILE);
        let bytes = fs::read(&path).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => StorageError::NotFound { path: path.clone() },
            _ => io_error(&path, err),
        })?;
        let reference: Reference = parse_with_migration(&path, &bytes)?;
        reference.validate()?;
        if reference.reference_id != *reference_id {
            let detail = format!(
                "file content names reference '{}' but '{REFERENCE_RECORD_FILE}' was requested for reference '{}'",
                reference.reference_id, reference_id
            );
            return Err(StorageError::CorruptManifest { path, detail });
        }
        if reference.project_id != self.manifest.project_id {
            return Err(StorageError::CorruptManifest {
                path,
                detail: "reference belongs to a different project".to_owned(),
            });
        }
        Ok(reference)
    }

    /// Lists all reference records in `references/`, sorted by directory
    /// name.
    ///
    /// Only subdirectories holding a `record.json` document are read; files
    /// directly under `references/` and directories without a record are
    /// user-placed content and are skipped. Corrupt, misnamed or foreign
    /// records fail closed, mirroring [`Self::revisions`].
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CorruptManifest`] for unreadable,
    /// future-version, un-migratable, misnamed or foreign reference
    /// documents, and [`StorageError::Io`] on read failures.
    pub fn references(&self) -> Result<Vec<Reference>, StorageError> {
        let dir = self.root.join(REFERENCES_DIR);
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
            .map_err(|err| io_error(&dir, err))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        entries.sort();
        let mut references = Vec::new();
        for path in entries {
            if !path.is_dir() {
                continue;
            }
            let record_path = path.join(REFERENCE_RECORD_FILE);
            if !record_path.is_file() {
                continue;
            }
            let bytes = fs::read(&record_path).map_err(|err| io_error(&record_path, err))?;
            let reference: Reference = parse_with_migration(&record_path, &bytes)?;
            reference.validate()?;
            let stem = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if stem != reference.reference_id.as_str() {
                let detail = format!(
                    "directory name '{stem}' does not match reference id '{}'",
                    reference.reference_id
                );
                return Err(StorageError::CorruptManifest {
                    path: record_path,
                    detail,
                });
            }
            if reference.project_id != self.manifest.project_id {
                return Err(StorageError::CorruptManifest {
                    path: record_path,
                    detail: "reference belongs to a different project".to_owned(),
                });
            }
            references.push(reference);
        }
        Ok(references)
    }

    /// Resolves the revisions directory of material `material_id` inside
    /// `materials/`, applying the same path-security rules as the plan
    /// directories (material ids are token-checked ids and may contain
    /// characters like `/` or `..`).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::PathEscape`] when the material id is not
    /// safe as a file name.
    fn material_revisions_dir(&self, material_id: &MaterialId) -> Result<PathBuf, StorageError> {
        check_file_stem("material", material_id.as_str())?;
        Ok(self
            .root
            .join(MATERIALS_DIR)
            .join(material_id.as_str())
            .join(MATERIAL_REVISIONS_DIR))
    }

    /// Atomically saves a material revision record to
    /// `materials/<material_id>/revisions/<revision_id>.json`
    /// (LM-019; DESIGN.md 9.1: material revisions are traceable
    /// independently of base geometry).
    ///
    /// The record must belong to this project and must validate (contract
    /// version, lineage, intent).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidContract`] for invalid or foreign
    /// records, [`StorageError::PathEscape`] for unsafe material ids and
    /// [`StorageError::Io`] on write failures.
    pub fn save_material_revision(
        &self,
        record: &MaterialRevisionRecord,
    ) -> Result<(), StorageError> {
        record
            .validate()
            .map_err(|err| StorageError::InvalidContract {
                detail: err.to_string(),
            })?;
        if record.project_id != self.manifest.project_id {
            return Err(StorageError::InvalidContract {
                detail: "material revision does not belong to this project".to_owned(),
            });
        }
        let dir = self.material_revisions_dir(&record.material_id)?;
        check_file_stem("material revision", record.revision_id.as_str())?;
        let path = dir.join(format!("{}.json", record.revision_id.as_str()));
        let bytes = serde_json::to_vec_pretty(record).map_err(|err| StorageError::Io {
            path: path.clone(),
            detail: err.to_string(),
        })?;
        atomic_write(&path, &bytes)
    }

    /// Reads one material revision record from
    /// `materials/<material_id>/revisions/<revision_id>.json`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] when the revision is missing,
    /// [`StorageError::CorruptManifest`] for unreadable, future-version,
    /// un-migratable, misnamed or foreign documents,
    /// [`StorageError::PathEscape`] for unsafe ids and
    /// [`StorageError::Io`] on read failures.
    pub fn load_material_revision(
        &self,
        material_id: &MaterialId,
        revision_id: &MaterialRevisionId,
    ) -> Result<MaterialRevisionRecord, StorageError> {
        let dir = self.material_revisions_dir(material_id)?;
        check_file_stem("material revision", revision_id.as_str())?;
        let path = dir.join(format!("{}.json", revision_id.as_str()));
        let bytes = fs::read(&path).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => StorageError::NotFound { path: path.clone() },
            _ => io_error(&path, err),
        })?;
        let record: MaterialRevisionRecord = parse_with_migration(&path, &bytes)?;
        record
            .validate()
            .map_err(|err| StorageError::InvalidContract {
                detail: err.to_string(),
            })?;
        if record.material_id != *material_id {
            let detail = format!(
                "file content names material '{}' but the file was requested for material '{}'",
                record.material_id, material_id
            );
            return Err(StorageError::CorruptManifest { path, detail });
        }
        if record.revision_id != *revision_id {
            let detail = format!(
                "file content names revision '{}' but '{}' was requested",
                record.revision_id, revision_id
            );
            return Err(StorageError::CorruptManifest { path, detail });
        }
        if record.project_id != self.manifest.project_id {
            return Err(StorageError::CorruptManifest {
                path,
                detail: "material revision belongs to a different project".to_owned(),
            });
        }
        Ok(record)
    }

    /// Lists every material revision of `material_id`, sorted by revision
    /// id (file name order).
    ///
    /// Only `*.json` files directly under the material's revisions
    /// directory are read; other content is user-placed and skipped.
    /// Corrupt, misnamed or foreign records fail closed, mirroring
    /// [`Self::references`].
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CorruptManifest`] for unreadable,
    /// future-version, un-migratable, misnamed or foreign revision
    /// documents, [`StorageError::PathEscape`] for unsafe ids and
    /// [`StorageError::Io`] on read failures.
    pub fn material_revisions(
        &self,
        material_id: &MaterialId,
    ) -> Result<Vec<MaterialRevisionRecord>, StorageError> {
        let dir = self.material_revisions_dir(material_id)?;
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
            .map_err(|err| io_error(&dir, err))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        entries.sort();
        let mut revisions = Vec::new();
        for path in entries {
            if !path.is_file() {
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let bytes = fs::read(&path).map_err(|err| io_error(&path, err))?;
            let record: MaterialRevisionRecord = parse_with_migration(&path, &bytes)?;
            record
                .validate()
                .map_err(|err| StorageError::InvalidContract {
                    detail: err.to_string(),
                })?;
            if record.material_id != *material_id {
                let detail = format!(
                    "file content names material '{}' but the file is in material '{}'",
                    record.material_id, material_id
                );
                return Err(StorageError::CorruptManifest { path, detail });
            }
            let stem = path
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if stem != record.revision_id.as_str() {
                let detail = format!(
                    "file name '{stem}' does not match revision id '{}'",
                    record.revision_id
                );
                return Err(StorageError::CorruptManifest { path, detail });
            }
            if record.project_id != self.manifest.project_id {
                return Err(StorageError::CorruptManifest {
                    path,
                    detail: "material revision belongs to a different project".to_owned(),
                });
            }
            revisions.push(record);
        }
        Ok(revisions)
    }

    /// Appends events to the append-only log `runs/<run_id>/events.jsonl`.
    ///
    /// Each event is written as one compact JSON line. Events must belong to
    /// `run_id`, validate, and continue the sequence contiguously from the
    /// events already on disk (append-only integrity: duplicate or gapped
    /// sequence numbers are rejected). Events are flushed and synced before
    /// this returns, so a later state-file write observes a complete log.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidContract`] for foreign or invalid
    /// events or a non-contiguous sequence, [`StorageError::PathEscape`] for
    /// unsafe run ids, [`StorageError::CorruptManifest`] when the existing
    /// log cannot be parsed, and [`StorageError::Io`] on append failures.
    pub fn append_run_events(
        &self,
        run_id: &RunId,
        events: &[RunEvent],
    ) -> Result<(), StorageError> {
        if events.is_empty() {
            return Ok(());
        }
        let dir = self.run_dir(run_id)?;
        let path = dir.join(RUN_EVENTS_FILE);

        // Integrity: the batch must continue the on-disk sequence.
        let existing = self.run_events(run_id)?;
        let next_seq = existing.len() as u64 + 1;
        for (index, event) in events.iter().enumerate() {
            event.validate()?;
            if event.run_id != *run_id {
                return Err(StorageError::InvalidContract {
                    detail: format!(
                        "event {index} belongs to run '{}' but the log is for run '{}'",
                        event.run_id, run_id
                    ),
                });
            }
            if event.seq != next_seq + index as u64 {
                return Err(StorageError::InvalidContract {
                    detail: format!(
                        "event {index} has seq {} but the log expects seq {}",
                        event.seq,
                        next_seq + index as u64
                    ),
                });
            }
        }

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|err| io_error(&path, err))?;
        for record in events {
            let mut line = serde_json::to_vec(record).map_err(|err| StorageError::Io {
                path: path.clone(),
                detail: err.to_string(),
            })?;
            line.push(b'\n');
            file.write_all(&line).map_err(|err| io_error(&path, err))?;
        }
        file.flush().map_err(|err| io_error(&path, err))?;
        file.sync_all().map_err(|err| io_error(&path, err))?;
        Ok(())
    }

    /// Reads the event log `runs/<run_id>/events.jsonl` in append order.
    ///
    /// Every line is parsed through migration dispatch and validated. A
    /// missing log reads as empty (a run may not have events yet).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::PathEscape`] for unsafe run ids,
    /// [`StorageError::CorruptManifest`] for unreadable or invalid lines and
    /// [`StorageError::Io`] on read failures.
    pub fn run_events(&self, run_id: &RunId) -> Result<Vec<RunEvent>, StorageError> {
        let dir = self.run_dir(run_id)?;
        let path = dir.join(RUN_EVENTS_FILE);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_error(&path, err)),
        };
        let mut events = Vec::new();
        for (index, line) in bytes.split(|byte| *byte == b'\n').enumerate() {
            if line.is_empty() {
                continue;
            }
            let line_path = path.clone();
            let event: RunEvent = parse_with_migration(&line_path, line).map_err(|err| {
                let detail = format!("line {}: {err}", index + 1);
                match err {
                    StorageError::CorruptManifest { .. } => StorageError::CorruptManifest {
                        path: path.clone(),
                        detail,
                    },
                    other => other,
                }
            })?;
            event.validate()?;
            if event.run_id != *run_id {
                return Err(StorageError::CorruptManifest {
                    path,
                    detail: format!(
                        "line {} belongs to run '{}' but the log is for run '{}'",
                        index + 1,
                        event.run_id,
                        run_id
                    ),
                });
            }
            events.push(event);
        }
        Ok(events)
    }

    /// Lists the run ids stored under `runs/`, in name order.
    ///
    /// Only subdirectories containing a [`RUN_RECORD_FILE`] are reported;
    /// other entries are ignored.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Io`] when the runs directory cannot be read.
    pub fn runs(&self) -> Result<Vec<RunId>, StorageError> {
        let dir = self.root.join(RUNS_DIR);
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
            .map_err(|err| io_error(&dir, err))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_dir() && path.join(RUN_RECORD_FILE).is_file())
            .collect();
        entries.sort();
        let mut runs = Vec::new();
        for path in entries {
            let stem = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let run_id = RunId::new(stem).map_err(|err| StorageError::CorruptManifest {
                path,
                detail: err.to_string(),
            })?;
            runs.push(run_id);
        }
        Ok(runs)
    }

    /// Requests cancellation of a run by writing the durable marker
    /// `runs/<run_id>/cancel` (cross-process cancellation hook; LM-005).
    ///
    /// Idempotent: requesting cancellation twice succeeds. The marker is
    /// observed by [`ProjectStore::run_cancellation_requested`] and honored
    /// by the run engine at its next check point.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::PathEscape`] for unsafe run ids and
    /// [`StorageError::Io`] on write failures.
    pub fn request_run_cancellation(&self, run_id: &RunId) -> Result<(), StorageError> {
        let dir = self.run_dir(run_id)?;
        let path = dir.join(RUN_CANCEL_FILE);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let holder = format!("pid={} started={}s", std::process::id(), unix_seconds());
                let _ = file.write_all(holder.as_bytes());
                let _ = file.flush();
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(err) => Err(io_error(&path, err)),
        }
    }

    /// Returns whether cancellation was requested for a run, via the durable
    /// marker `runs/<run_id>/cancel`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::PathEscape`] for unsafe run ids and
    /// [`StorageError::Io`] on unexpected read failures.
    pub fn run_cancellation_requested(&self, run_id: &RunId) -> Result<bool, StorageError> {
        let dir = self.run_dir(run_id)?;
        let path = dir.join(RUN_CANCEL_FILE);
        match fs::symlink_metadata(&path) {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(io_error(&path, err)),
        }
    }

    /// Computes the SHA-256 checksum of a project-relative artifact file.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::PathEscape`] for unsafe paths or symlink
    /// escapes, [`StorageError::NotFound`] for missing files and
    /// [`StorageError::Io`] on read failures.
    pub fn hash_artifact(&self, relative: &str) -> Result<String, StorageError> {
        let path = resolve_within(&self.root, relative)?;
        if !path.is_file() {
            return Err(StorageError::NotFound { path });
        }
        hash_file(&path)
    }

    /// Resolves a project-relative artifact path safely (symlink-aware).
    fn resolve_artifact(&self, relative: &str) -> Result<PathBuf, StorageError> {
        resolve_within(&self.root, relative)
    }

    /// Fully validates the project (DESIGN.md 11.1, 11.2).
    ///
    /// Checks the manifest, the layout directories, every revision document,
    /// every recorded artifact checksum, and every run: for each run with a
    /// state cache, `last_event_seq` must not exceed the number of events on
    /// disk (a crash between event append and state write leaves the state
    /// file one event behind, which stays valid), and the state cache must
    /// reference the same run as its record.
    ///
    /// # Errors
    ///
    /// Returns the first structured error found: [`StorageError::NotFound`]
    /// for missing layout/artifact files, [`StorageError::HashMismatch`] for
    /// altered artifacts, [`StorageError::CorruptManifest`] for invalid
    /// revision or run documents, or [`StorageError::InvalidContract`] for a
    /// state cache that outruns its event log.
    pub fn validate(&self) -> Result<(), StorageError> {
        self.manifest.validate()?;
        for dir in LAYOUT_DIRS {
            let path = self.root.join(dir);
            if !path.is_dir() {
                return Err(StorageError::NotFound { path });
            }
        }
        for revision in self.revisions()? {
            for artifact in &revision.artifacts {
                let Some(expected) = &artifact.sha256 else {
                    continue;
                };
                let path = self.resolve_artifact(&artifact.path)?;
                if !path.is_file() {
                    return Err(StorageError::NotFound { path });
                }
                let actual = hash_file(&path)?;
                if &actual != expected {
                    return Err(StorageError::HashMismatch {
                        path: artifact.path.clone(),
                        expected: expected.clone(),
                        actual,
                    });
                }
            }
        }
        self.validate_runs()?;
        Ok(())
    }

    /// Validates every run directory under `runs/` (LM-005).
    ///
    /// Checks record/state integrity and the event-log invariant:
    /// `last_event_seq` must not exceed the number of persisted events.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CorruptManifest`] for invalid run documents
    /// and [`StorageError::InvalidContract`] when a state cache references
    /// more events than the log holds.
    fn validate_runs(&self) -> Result<(), StorageError> {
        let runs_dir = self.root.join(RUNS_DIR);
        if !runs_dir.is_dir() {
            return Ok(());
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(&runs_dir)
            .map_err(|err| io_error(&runs_dir, err))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_dir())
            .collect();
        entries.sort();
        for dir in entries {
            let record_path = dir.join(RUN_RECORD_FILE);
            if !record_path.is_file() {
                // Not a run directory (or a partially created one): skipped
                // by `runs()`; validation only covers recorded runs.
                continue;
            }
            let bytes = fs::read(&record_path).map_err(|err| io_error(&record_path, err))?;
            let record: RunRecord = parse_with_migration(&record_path, &bytes)?;
            record.validate()?;
            let Some(stem) = dir.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if stem != record.run_id.as_str() {
                let detail = format!(
                    "directory name '{stem}' does not match run id '{}'",
                    record.run_id
                );
                return Err(StorageError::CorruptManifest {
                    path: record_path,
                    detail,
                });
            }
            if record.project_id != self.manifest.project_id {
                return Err(StorageError::CorruptManifest {
                    path: record_path,
                    detail: "run record belongs to a different project".to_owned(),
                });
            }
            let state_path = dir.join(RUN_STATE_FILE);
            if !state_path.is_file() {
                continue;
            }
            let bytes = fs::read(&state_path).map_err(|err| io_error(&state_path, err))?;
            let state: RunStateRecord = parse_with_migration(&state_path, &bytes)?;
            state.validate()?;
            if state.run_id != record.run_id {
                let detail = format!(
                    "state cache names run '{}' but the record is for run '{}'",
                    state.run_id, record.run_id
                );
                return Err(StorageError::CorruptManifest {
                    path: state_path,
                    detail,
                });
            }
            let event_count = self.run_events(&record.run_id)?.len() as u64;
            if state.last_event_seq > event_count {
                return Err(StorageError::InvalidContract {
                    detail: format!(
                        "run '{}' state cache claims seq {} but the event log holds {} event(s)",
                        record.run_id, state.last_event_seq, event_count
                    ),
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_hex_matches_known_vectors() {
        // Known SHA-256 test vectors.
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn migration_dispatch_classifies_versions() {
        assert!(migrate_version(CONTRACT_VERSION).is_ok());

        let err = migrate_version(CONTRACT_VERSION + 1).unwrap_err();
        assert_eq!(err.category(), ErrorCategory::UnsupportedVersion);
        match err {
            StorageError::FutureVersion { found, supported } => {
                assert_eq!(found, CONTRACT_VERSION + 1);
                assert_eq!(supported, CONTRACT_VERSION);
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        let err = migrate_version(0).unwrap_err();
        assert_eq!(err.category(), ErrorCategory::UnsupportedVersion);
        assert!(matches!(err, StorageError::MigrationUnavailable { .. }));
    }

    #[test]
    fn categories_map_to_design_error_categories() {
        let cases = vec![
            (
                StorageError::Io {
                    path: PathBuf::from("x"),
                    detail: "d".into(),
                },
                ErrorCategory::InternalFault,
            ),
            (
                StorageError::LockHeld {
                    path: PathBuf::from("x"),
                    holder: "h".into(),
                },
                ErrorCategory::ResourceExhausted,
            ),
            (
                StorageError::PathEscape {
                    path: "x".into(),
                    reason: "r".into(),
                },
                ErrorCategory::InvalidInput,
            ),
        ];
        for (err, expected) in cases {
            assert_eq!(err.category(), expected, "for error: {err}");
            assert!(!err.to_string().is_empty());
        }
    }

    #[test]
    fn file_stem_rules_reject_separators() {
        assert!(check_file_stem("revision", "rev-1").is_ok());
        assert!(check_file_stem("revision", "rev..1").is_ok());
        assert!(check_file_stem("revision", "../evil").is_err());
        assert!(check_file_stem("revision", "..").is_err());
        assert!(check_file_stem("revision", ".").is_err());
        assert!(check_file_stem("revision", "a/b").is_err());
        assert!(check_file_stem("revision", "a\\b").is_err());
    }

    #[test]
    fn contract_errors_convert_to_storage_errors() {
        let err = StorageError::from(ContractError::invalid_field("name", "bad"));
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(matches!(err, StorageError::InvalidContract { .. }));
    }
}
