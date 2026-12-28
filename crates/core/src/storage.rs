//! Portable project storage (LM-003; DESIGN.md 6, 11, 13).
//!
//! Implements the project layout, atomic manifest/revision writes, the
//! locking strategy, migration dispatch and path-security rules described in
//! `docs/project-storage.md`. Storage depends only on the LM-002 contract
//! types; it contains no engine-specific code.
//!
//! Security notes (DESIGN.md 13.1):
//! - All artifact paths are project-relative; absolute paths, drive letters,
//!   backslash separators and `..` segments are rejected.
//! - Symlink and (on Windows) junction escapes are rejected by
//!   canonicalizing each resolved component and re-checking containment in
//!   the project root. There is a residual time-of-check/time-of-use window
//!   between resolution and file access, which full reconciliation handles in
//!   LM-015.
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
use crate::id::ProjectId;
use crate::records::{ProjectManifest, Revision};

/// Name of the versioned project manifest inside the project root.
pub const MANIFEST_FILE: &str = "project.json";
/// Name of the exclusive project lock file inside the project root.
pub const LOCK_FILE: &str = "project.lock";
/// Directory holding revision records.
pub const REVISIONS_DIR: &str = "revisions";
/// Layout directories created by [`ProjectStore::init`] (DESIGN.md 11.1).
pub const LAYOUT_DIRS: [&str; 5] = ["references", REVISIONS_DIR, "runs", "exports", "evidence"];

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
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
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
fn check_file_stem(kind: &str, id: &str) -> Result<(), StorageError> {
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
fn parse_with_migration<T>(path: &Path, bytes: &[u8]) -> Result<T, StorageError>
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
/// Locks held by crashed processes are **not** automatically broken; that is
/// LM-015 crash-reconciliation scope.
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
    /// from crashed processes are not broken automatically (LM-015 scope).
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
    /// and every recorded artifact checksum: for each artifact with a recorded
    /// `sha256`, the file must exist inside the project and its contents must
    /// hash to the recorded value.
    ///
    /// # Errors
    ///
    /// Returns the first structured error found: [`StorageError::NotFound`]
    /// for missing layout/artifact files, [`StorageError::HashMismatch`] for
    /// altered artifacts, or [`StorageError::CorruptManifest`] for invalid
    /// revision documents.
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
