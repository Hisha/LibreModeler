//! LM-003 integration tests: portable project storage (DESIGN.md 6, 11, 13).
//!
//! Covers the acceptance criteria:
//! - A001: create, reopen and validate a project in temporary directories.
//! - A002: corrupt manifests, path escape attempts, conflicting writers and
//!   failed writes produce structured errors and leave projects intact.
//! - A003: revision records retain parent IDs and artifact hashes across
//!   reopen.
//!
//! All tests run in unique temporary directories and clean up after themselves.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use libremodeler_core::CONTRACT_VERSION;
use libremodeler_core::error::ErrorCategory;
use libremodeler_core::id::{
    ArtifactId, ConstraintId, MaterialId, MaterialRevisionId, PlanId, PlanStepId, ProjectId,
    RevisionId, RunId,
};
use libremodeler_core::material::{MaterialIntent, MaterialRevisionRecord};
use libremodeler_core::operations::OperationName;
use libremodeler_core::plan::{
    ContextBudget, ContextRecord, Plan, PlanProviderInfo, PlanSummary, PlannedStep, UserConstraint,
};
use libremodeler_core::records::{ArtifactRecord, ProjectManifest, Revision};
use libremodeler_core::storage::{
    LAYOUT_DIRS, LOCK_FILE, MANIFEST_FILE, ProjectStore, StorageError, hash_file, sha256_hex,
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A unique temporary directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let mut path = std::env::temp_dir();
        path.push(format!(
            "libremodeler-lm003-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn project_id() -> ProjectId {
    ProjectId::new("lm003-project").unwrap()
}

fn revision_id(value: &str) -> RevisionId {
    RevisionId::new(value).unwrap()
}

// ---------------------------------------------------------------------------
// A001 — create, reopen, validate
// ---------------------------------------------------------------------------

#[test]
fn create_reopen_and_validate_round_trip() {
    let tmp = TempDir::new("roundtrip");
    let root = tmp.path().join("project");

    let store = ProjectStore::init(&root, project_id(), "Storage test project").unwrap();

    // The DESIGN.md 11.1 layout exists.
    for dir in LAYOUT_DIRS {
        assert!(
            root.join(dir).is_dir(),
            "layout directory '{dir}' was not created"
        );
    }
    assert!(
        root.join(MANIFEST_FILE).is_file(),
        "manifest was not written"
    );

    // The manifest on disk is the versioned contract, in canonical form.
    let text = fs::read_to_string(root.join(MANIFEST_FILE)).unwrap();
    let manifest: ProjectManifest = serde_json::from_str(&text).unwrap();
    manifest.validate().unwrap();
    assert_eq!(manifest.contract_version, CONTRACT_VERSION);
    assert_eq!(manifest.project_id, *store.project_id());
    assert_eq!(manifest.name, "Storage test project");
    assert_eq!(
        serde_json::to_value(&manifest).unwrap(),
        serde_json::from_str::<serde_json::Value>(&text).unwrap(),
        "manifest is not in canonical serialized form"
    );

    // Initializing again refuses to clobber.
    let err = ProjectStore::init(&root, project_id(), "clobber").unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InvalidInput);
    assert!(matches!(err, StorageError::AlreadyInitialized { .. }));

    // Reopen and full validation succeed.
    let reopened = ProjectStore::open(&root).unwrap();
    assert_eq!(reopened.manifest(), store.manifest());
    assert_eq!(reopened.project_id(), store.project_id());
    reopened.validate().unwrap();
    assert!(reopened.revisions().unwrap().is_empty());
}

#[test]
fn init_refuses_invalid_project_names() {
    let tmp = TempDir::new("badname");
    let root = tmp.path().join("project");
    let err = ProjectStore::init(&root, project_id(), "").unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InvalidInput);
    assert!(matches!(err, StorageError::InvalidContract { .. }));
    assert!(!root.join(MANIFEST_FILE).exists());
}

// ---------------------------------------------------------------------------
// A002 — corrupt manifests, future/older versions
// ---------------------------------------------------------------------------

#[test]
fn corrupt_manifests_are_rejected_with_structured_errors() {
    let tmp = TempDir::new("corrupt");
    let root = tmp.path().join("project");
    ProjectStore::init(&root, project_id(), "Corrupt test").unwrap();
    let manifest_path = root.join(MANIFEST_FILE);

    // Not JSON at all.
    fs::write(&manifest_path, b"{{{not json").unwrap();
    let err = ProjectStore::open(&root).unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InvalidInput);
    assert!(matches!(err, StorageError::CorruptManifest { .. }));

    // Valid JSON but missing the version field.
    fs::write(&manifest_path, br#"{"project_id":"p","name":"x"}"#).unwrap();
    let err = ProjectStore::open(&root).unwrap_err();
    assert!(matches!(err, StorageError::CorruptManifest { .. }));

    // Version number out of range for u32.
    fs::write(
        &manifest_path,
        br#"{"contract_version":18446744073709551615,"project_id":"p","name":"x"}"#,
    )
    .unwrap();
    let err = ProjectStore::open(&root).unwrap_err();
    assert!(matches!(err, StorageError::CorruptManifest { .. }));

    // The project documents are never modified by failed opens.
    let bytes = fs::read(&manifest_path).unwrap();
    ProjectStore::open(&root).unwrap_err();
    assert_eq!(fs::read(&manifest_path).unwrap(), bytes);
}

#[test]
fn future_and_older_versions_are_rejected_clearly() {
    let tmp = TempDir::new("versions");
    let root = tmp.path().join("project");
    ProjectStore::init(&root, project_id(), "Version test").unwrap();
    let manifest_path = root.join(MANIFEST_FILE);

    // Future version: clear rejection, no attempt to parse.
    fs::write(
        &manifest_path,
        format!(
            r#"{{"contract_version":99,"project_id":"{}","name":"x"}}"#,
            project_id().as_str()
        ),
    )
    .unwrap();
    let err = ProjectStore::open(&root).unwrap_err();
    assert_eq!(err.category(), ErrorCategory::UnsupportedVersion);
    assert!(
        matches!(err, StorageError::FutureVersion { found: 99, supported } if supported == CONTRACT_VERSION),
        "unexpected error: {err:?}"
    );

    // Older version: no migration registered yet, structured rejection.
    fs::write(
        &manifest_path,
        format!(
            r#"{{"contract_version":0,"project_id":"{}","name":"x"}}"#,
            project_id().as_str()
        ),
    )
    .unwrap();
    let err = ProjectStore::open(&root).unwrap_err();
    assert_eq!(err.category(), ErrorCategory::UnsupportedVersion);
    assert!(
        matches!(err, StorageError::MigrationUnavailable { found: 0, supported } if supported == CONTRACT_VERSION),
        "unexpected error: {err:?}"
    );

    // A missing manifest is reported, not treated as a new project.
    fs::remove_file(&manifest_path).unwrap();
    let err = ProjectStore::open(&root).unwrap_err();
    assert!(matches!(err, StorageError::NotFound { .. }));
}

// ---------------------------------------------------------------------------
// A002 — path escape attempts
// ---------------------------------------------------------------------------

#[test]
fn lexical_path_escapes_are_rejected() {
    let tmp = TempDir::new("escape");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Escape test").unwrap();

    for bad in [
        "../outside.txt",
        "exports/../outside.txt",
        "/etc/passwd",
        "C:/projects/x.txt",
        "exports\\x.txt",
        "exports//double.txt",
        "",
    ] {
        let err = store.hash_artifact(bad).unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput, "for {bad:?}");
        assert!(
            matches!(err, StorageError::PathEscape { .. }),
            "expected PathEscape for {bad:?}, got {err:?}"
        );
    }

    // A missing file inside the project is NotFound, not PathEscape.
    let err = store.hash_artifact("exports/missing.txt").unwrap_err();
    assert!(matches!(err, StorageError::NotFound { .. }));
}

#[cfg(unix)]
#[test]
fn symlink_escapes_are_rejected_but_inner_symlinks_work() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("symlink");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Symlink test").unwrap();

    // A directory outside the project with a file inside it.
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), b"secret").unwrap();

    // Symlink from inside the project to the outside directory: escape.
    symlink(&outside, root.join("exports").join("escape-link")).unwrap();
    let err = store
        .hash_artifact("exports/escape-link/secret.txt")
        .unwrap_err();
    assert!(
        matches!(err, StorageError::PathEscape { .. }),
        "symlink escape must be rejected: {err:?}"
    );

    // A symlink pointing at a file inside the project is fine.
    fs::write(root.join("exports").join("real.txt"), b"content").unwrap();
    symlink("real.txt", root.join("exports").join("inner-link.txt")).unwrap();
    let hash = store.hash_artifact("exports/inner-link.txt").unwrap();
    assert_eq!(hash, sha256_hex(b"content"));
}

#[test]
fn unsafe_revision_ids_are_refused_as_file_names() {
    let tmp = TempDir::new("stem");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Stem test").unwrap();

    // Token rules allow most characters; storage must refuse path-unsafe ids.
    for id in ["../evil", ".", "..", "a/b", "a\\b"] {
        let revision = Revision::try_new(RevisionId::new(id).unwrap(), project_id(), None).unwrap();
        let err = store.save_revision(&revision).unwrap_err();
        assert!(
            matches!(err, StorageError::PathEscape { .. }),
            "expected PathEscape for id {id:?}, got {err:?}"
        );
    }
}

#[test]
fn foreign_revisions_are_refused() {
    let tmp = TempDir::new("foreign");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Foreign test").unwrap();

    let other = ProjectId::new("other-project").unwrap();
    let revision = Revision::try_new(revision_id("rev-1"), other, None).unwrap();
    let err = store.save_revision(&revision).unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InvalidInput);
    assert!(matches!(err, StorageError::InvalidContract { .. }));
}

// ---------------------------------------------------------------------------
// A002 — conflicting writers and failed writes
// ---------------------------------------------------------------------------

#[test]
fn conflicting_writers_are_rejected_by_the_lock() {
    let tmp = TempDir::new("lock");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Lock test").unwrap();

    let lock = store.lock().unwrap();
    assert!(root.join(LOCK_FILE).is_file());
    let holder = fs::read_to_string(root.join(LOCK_FILE)).unwrap();
    assert!(
        holder.contains("pid="),
        "holder diagnostics must be recorded, got: {holder:?}"
    );

    // A second writer is rejected with holder information.
    let err = store.lock().unwrap_err();
    assert_eq!(err.category(), ErrorCategory::ResourceExhausted);
    match err {
        StorageError::LockHeld { holder, .. } => {
            assert!(holder.contains("pid="), "holder info: {holder:?}");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // Dropping the guard releases the lock.
    drop(lock);
    assert!(!root.join(LOCK_FILE).exists());
    drop(store.lock().unwrap());

    // Stale locks from crashed processes are NOT auto-broken (LM-015:
    // removed only via the explicit recovery::recover_stale_lock).
    fs::write(root.join(LOCK_FILE), b"pid=424242 started=0s").unwrap();
    let err = store.lock().unwrap_err();
    assert!(matches!(err, StorageError::LockHeld { .. }));
    fs::remove_file(root.join(LOCK_FILE)).unwrap();
}

#[cfg(unix)]
#[test]
fn failed_write_leaves_the_project_intact() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new("readonly");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "ReadOnly test").unwrap();

    let revision = Revision::try_new(revision_id("rev-1"), project_id(), None).unwrap();
    store.save_revision(&revision).unwrap();
    let original = fs::read(root.join("revisions").join("rev-1.json")).unwrap();

    // Make the revisions directory read-only so the atomic write fails.
    let revisions_dir = root.join("revisions");
    fs::set_permissions(&revisions_dir, fs::Permissions::from_mode(0o555)).unwrap();

    // If the filesystem ignores permission bits (e.g. running as root), the
    // scenario cannot be exercised; restore and skip.
    if fs::File::create(revisions_dir.join(".probe")).is_ok() {
        fs::remove_file(revisions_dir.join(".probe")).ok();
        fs::set_permissions(&revisions_dir, fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipping: permission bits are not enforced for this user");
        return;
    }

    let next = Revision::try_new(
        revision_id("rev-2"),
        project_id(),
        Some(revision_id("rev-1")),
    )
    .unwrap();
    let err = store.save_revision(&next).unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InternalFault);
    assert!(matches!(err, StorageError::Io { .. }), "got {err:?}");

    // Restore permissions before any cleanup assertion.
    fs::set_permissions(&revisions_dir, fs::Permissions::from_mode(0o755)).unwrap();

    // The original revision is intact and no temporary files leaked.
    assert_eq!(
        fs::read(root.join("revisions").join("rev-1.json")).unwrap(),
        original
    );
    let entries: Vec<_> = fs::read_dir(&revisions_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .collect();
    assert_eq!(entries.len(), 1, "no leftover temp files: {entries:?}");

    // The project still opens and validates.
    let reopened = ProjectStore::open(&root).unwrap();
    reopened.validate().unwrap();
    assert_eq!(reopened.revisions().unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// A003 — revision records retain parent IDs and hashes across reopen
// ---------------------------------------------------------------------------

#[test]
fn revisions_retain_parent_ids_and_hashes_across_reopen() {
    let tmp = TempDir::new("revisions");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Revision test").unwrap();

    // An artifact file with known contents and recorded hash.
    let artifact_rel = "revisions/rev-1/bracket.blend";
    fs::create_dir_all(root.join("revisions").join("rev-1")).unwrap();
    fs::write(root.join(artifact_rel), b"bracket v1 contents").unwrap();
    let expected = store.hash_artifact(artifact_rel).unwrap();
    assert_eq!(expected, sha256_hex(b"bracket v1 contents"));

    let rev1 = Revision::try_new_with_artifacts(
        revision_id("rev-1"),
        project_id(),
        None,
        Some("blender-4.2".into()),
        vec![
            ArtifactRecord::try_new_with_hash(
                ArtifactId::new("art-1").unwrap(),
                revision_id("rev-1"),
                "mesh",
                artifact_rel,
                Some(expected.clone()),
            )
            .unwrap(),
        ],
    )
    .unwrap();
    store.save_revision(&rev1).unwrap();

    let rev2 = Revision::try_new(
        revision_id("rev-2"),
        project_id(),
        Some(revision_id("rev-1")),
    )
    .unwrap();
    store.save_revision(&rev2).unwrap();

    // Reopen: parent IDs, backend version and artifact hashes are retained.
    let reopened = ProjectStore::open(&root).unwrap();
    let revisions = reopened.revisions().unwrap();
    assert_eq!(revisions.len(), 2);

    let r1 = revisions
        .iter()
        .find(|r| r.revision_id.as_str() == "rev-1")
        .expect("rev-1 present");
    assert_eq!(r1.parent_revision, None);
    assert_eq!(r1.backend_version.as_deref(), Some("blender-4.2"));
    assert_eq!(r1.artifacts.len(), 1);
    assert_eq!(r1.artifacts[0].sha256.as_deref(), Some(expected.as_str()));

    let r2 = revisions
        .iter()
        .find(|r| r.revision_id.as_str() == "rev-2")
        .expect("rev-2 present");
    assert_eq!(
        r2.parent_revision.as_ref().map(RevisionId::as_str),
        Some("rev-1")
    );

    reopened.validate().unwrap();

    // An external edit changes the hash: validation reports HashMismatch
    // (LM-015: recovery::audit detects it; recovery::import_artifact
    // imports it explicitly).
    fs::write(root.join(artifact_rel), b"tampered contents").unwrap();
    let err = reopened.validate().unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InvalidInput);
    match err {
        StorageError::HashMismatch { path, .. } => assert_eq!(path, artifact_rel),
        other => panic!("unexpected error: {other:?}"),
    }

    // Restoring the contents validates again; deleting the file is NotFound.
    fs::write(root.join(artifact_rel), b"bracket v1 contents").unwrap();
    reopened.validate().unwrap();
    fs::remove_file(root.join(artifact_rel)).unwrap();
    let err = reopened.validate().unwrap_err();
    assert!(matches!(err, StorageError::NotFound { .. }));
}

#[test]
fn revision_file_name_must_match_revision_id() {
    let tmp = TempDir::new("mismatch");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Mismatch test").unwrap();

    let revision = Revision::try_new(revision_id("rev-1"), project_id(), None).unwrap();
    store.save_revision(&revision).unwrap();

    // Rename the file so its stem no longer matches the record's id.
    fs::rename(
        root.join("revisions").join("rev-1.json"),
        root.join("revisions").join("renamed.json"),
    )
    .unwrap();
    let err = store.revisions().unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InvalidInput);
    assert!(matches!(err, StorageError::CorruptManifest { .. }));
}

#[test]
fn hash_file_matches_sha256_hex_of_contents() {
    let tmp = TempDir::new("hashfile");
    let path = tmp.path().join("file.bin");
    fs::write(&path, b"abc").unwrap();
    assert_eq!(
        hash_file(&path).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

// ---------------------------------------------------------------------------
// LM-013 — plan and summary persistence
// ---------------------------------------------------------------------------

fn plan_id(value: &str) -> PlanId {
    PlanId::new(value).unwrap()
}

fn run_id(value: &str) -> RunId {
    RunId::new(value).unwrap()
}

fn test_plan(id: &str) -> Plan {
    let constraint =
        UserConstraint::try_new(ConstraintId::new("c1").unwrap(), "keep walls thick").unwrap();
    let step = PlannedStep::try_new(
        PlanStepId::new("s1").unwrap(),
        OperationName::new("scene.describe").unwrap(),
        None,
        serde_json::json!({}),
        Vec::new(),
        Some(revision_id("rev-000001")),
    )
    .unwrap();
    let context = ContextRecord {
        budget: ContextBudget::try_new(4096, 2, 4).unwrap(),
        estimated_tokens: 10,
        constraints_supplied: vec![ConstraintId::new("c1").unwrap()],
        assumptions_supplied: Vec::new(),
        capabilities_included: vec![OperationName::new("scene.describe").unwrap()],
        capabilities_omitted: 0,
        evidence_included: Vec::new(),
        evidence_omitted: Vec::new(),
        images_supplied: Vec::new(),
        images_omitted: Vec::new(),
    };
    let provider = PlanProviderInfo {
        provider_id: "test-provider".to_owned(),
        display_name: "Test Provider".to_owned(),
        protocol: "test".to_owned(),
        model_echo: None,
        image_input: "configured".to_owned(),
        structured_output_requested: false,
    };
    Plan::new(
        plan_id(id),
        project_id(),
        run_id("run-1"),
        "Describe the scene",
        revision_id("rev-000001"),
        vec![constraint],
        Vec::new(),
        vec![step],
        context,
        provider,
    )
}

#[test]
fn plan_and_summary_round_trip() {
    let tmp = TempDir::new("plan-roundtrip");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Plan test").unwrap();

    let plan = test_plan("plan-1");
    assert!(plan.validate().is_ok());
    store.save_plan(&plan).unwrap();
    let summary = PlanSummary::from_plan(&plan);
    assert!(summary.validate().is_ok());
    store.save_plan_summary(&summary).unwrap();

    // The documents live under plans/<plan_id>/.
    assert!(
        root.join("plans")
            .join("plan-1")
            .join("plan.json")
            .is_file()
    );
    assert!(
        root.join("plans")
            .join("plan-1")
            .join("summary.json")
            .is_file()
    );

    // Round-trip through a reopen.
    let reopened = ProjectStore::open(&root).unwrap();
    assert_eq!(reopened.load_plan(&plan_id("plan-1")).unwrap(), plan);
    assert_eq!(
        reopened.load_plan_summary(&plan_id("plan-1")).unwrap(),
        summary
    );

    // Plans are additive: the store layout stays valid without a plans/
    // entry in LAYOUT_DIRS (a fresh project has no plans directory).
    reopened.validate().unwrap();
}

#[test]
fn foreign_plans_are_refused() {
    let tmp = TempDir::new("plan-foreign");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Foreign plan test").unwrap();

    let mut plan = test_plan("plan-foreign");
    plan.project_id = ProjectId::new("other-project").unwrap();
    let err = store.save_plan(&plan).unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InvalidInput);
    assert!(matches!(err, StorageError::InvalidContract { .. }));

    let mut summary = PlanSummary::from_plan(&test_plan("plan-foreign"));
    summary.project_id = ProjectId::new("other-project").unwrap();
    let err = store.save_plan_summary(&summary).unwrap_err();
    assert!(matches!(err, StorageError::InvalidContract { .. }));
}

#[test]
fn plan_file_name_must_match_plan_id() {
    let tmp = TempDir::new("plan-mismatch");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Mismatch plan test").unwrap();

    let plan = test_plan("plan-mismatch");
    store.save_plan(&plan).unwrap();
    store
        .save_plan_summary(&PlanSummary::from_plan(&plan))
        .unwrap();

    // Rename the plan file so its stem no longer matches the plan id.
    let dir = root.join("plans").join("plan-mismatch");
    fs::rename(dir.join("plan.json"), dir.join("renamed.json")).unwrap();
    let err = store.load_plan(&plan_id("plan-mismatch")).unwrap_err();
    assert!(matches!(err, StorageError::NotFound { .. }));

    // And a document whose content names a different plan is refused.
    let other = test_plan("plan-other");
    store.save_plan(&other).unwrap();
    fs::copy(
        root.join("plans").join("plan-other").join("plan.json"),
        dir.join("plan.json"),
    )
    .unwrap();
    let err = store.load_plan(&plan_id("plan-mismatch")).unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InvalidInput);
    assert!(matches!(err, StorageError::CorruptManifest { .. }));
}

#[test]
fn unsafe_plan_ids_are_rejected_by_storage() {
    let tmp = TempDir::new("plan-unsafe-id");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Unsafe plan id test").unwrap();

    // Token rules allow '/' and '..', so storage applies stem checks.
    let evil = plan_id("plan/../evil");
    let mut plan = test_plan("plan-x");
    plan.plan_id = evil.clone();
    let err = store.save_plan(&plan).unwrap_err();
    assert!(matches!(err, StorageError::PathEscape { .. }));
    assert_eq!(err.category(), ErrorCategory::InvalidInput);

    assert!(matches!(
        store.load_plan(&evil),
        Err(StorageError::PathEscape { .. })
    ));
}

// ---------------------------------------------------------------------------
// LM-019 — material revisions (DESIGN.md 9.1: independently traceable)
// ---------------------------------------------------------------------------

fn material_intent() -> MaterialIntent {
    MaterialIntent::try_new([0.8, 0.2, 0.1, 1.0], 0.4, 0.0).unwrap()
}

fn material_revision(
    material: &str,
    revision: &str,
    parent: Option<&str>,
    geometry: Option<&str>,
) -> MaterialRevisionRecord {
    MaterialRevisionRecord::try_new(
        project_id(),
        MaterialId::new(material).unwrap(),
        MaterialRevisionId::new(revision).unwrap(),
        parent.map(|value| MaterialRevisionId::new(value).unwrap()),
        geometry.map(|value| RevisionId::new(value).unwrap()),
        material_intent(),
    )
    .unwrap()
}

#[test]
fn material_revision_round_trip_across_reopen() {
    let tmp = TempDir::new("material-roundtrip");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Material test").unwrap();

    let first = material_revision("paint", "rev-1", None, None);
    let second = material_revision("paint", "rev-2", Some("rev-1"), Some("rev-000001"));
    store.save_material_revision(&first).unwrap();
    store.save_material_revision(&second).unwrap();

    // The documents live under materials/<material_id>/revisions/.
    assert!(
        root.join("materials")
            .join("paint")
            .join("revisions")
            .join("rev-1.json")
            .is_file()
    );
    assert!(
        root.join("materials")
            .join("paint")
            .join("revisions")
            .join("rev-2.json")
            .is_file()
    );

    // Round-trip through a reopen: lineage survives, and the geometry
    // link is optional metadata (the root revision has none).
    let reopened = ProjectStore::open(&root).unwrap();
    assert_eq!(
        reopened
            .load_material_revision(
                &MaterialId::new("paint").unwrap(),
                &MaterialRevisionId::new("rev-1").unwrap()
            )
            .unwrap(),
        first
    );
    let loaded = reopened
        .load_material_revision(
            &MaterialId::new("paint").unwrap(),
            &MaterialRevisionId::new("rev-2").unwrap(),
        )
        .unwrap();
    assert_eq!(loaded, second);
    assert_eq!(
        loaded.parent_revision.as_ref().map(|id| id.as_str()),
        Some("rev-1")
    );
    assert_eq!(
        loaded.geometry_revision.as_ref().map(RevisionId::as_str),
        Some("rev-000001")
    );

    // Listing returns every revision sorted by file name.
    let all = reopened
        .material_revisions(&MaterialId::new("paint").unwrap())
        .unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].revision_id.as_str(), "rev-1");
    assert_eq!(all[1].revision_id.as_str(), "rev-2");

    // Material revisions are additive: the store layout stays valid
    // without a materials/ entry in LAYOUT_DIRS.
    reopened.validate().unwrap();
}

#[test]
fn material_revisions_of_unknown_material_are_empty() {
    let tmp = TempDir::new("material-empty");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Empty material test").unwrap();
    let all = store
        .material_revisions(&MaterialId::new("never-saved").unwrap())
        .unwrap();
    assert!(all.is_empty());
}

#[test]
fn foreign_material_revisions_are_refused() {
    let tmp = TempDir::new("material-foreign");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Foreign material test").unwrap();

    let mut record = material_revision("paint", "rev-1", None, None);
    record.project_id = ProjectId::new("other-project").unwrap();
    let err = store.save_material_revision(&record).unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InvalidInput);
    assert!(matches!(err, StorageError::InvalidContract { .. }));
}

#[test]
fn invalid_material_revisions_are_refused() {
    let tmp = TempDir::new("material-invalid");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Invalid material test").unwrap();

    // Self-parenting fails record validation (same rule as geometry
    // revisions). try_new rejects it, so craft the bypassing document
    // directly (storage re-validates every saved record).
    let record = MaterialRevisionRecord {
        contract_version: CONTRACT_VERSION,
        project_id: project_id(),
        material_id: MaterialId::new("paint").unwrap(),
        revision_id: MaterialRevisionId::new("rev-1").unwrap(),
        parent_revision: Some(MaterialRevisionId::new("rev-1").unwrap()),
        geometry_revision: None,
        intent: material_intent(),
    };
    let err = store.save_material_revision(&record).unwrap_err();
    assert!(matches!(err, StorageError::InvalidContract { .. }));

    // Out-of-range intent components fail record validation too.
    let mut bad_intent = material_intent();
    bad_intent.roughness = 1.5;
    let record = MaterialRevisionRecord {
        contract_version: CONTRACT_VERSION,
        project_id: project_id(),
        material_id: MaterialId::new("paint").unwrap(),
        revision_id: MaterialRevisionId::new("rev-2").unwrap(),
        parent_revision: None,
        geometry_revision: None,
        intent: bad_intent,
    };
    let err = store.save_material_revision(&record).unwrap_err();
    assert!(matches!(err, StorageError::InvalidContract { .. }));
}

#[test]
fn material_revision_file_name_must_match_revision_id() {
    let tmp = TempDir::new("material-mismatch");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Mismatch material test").unwrap();

    store
        .save_material_revision(&material_revision("paint", "rev-1", None, None))
        .unwrap();

    // A document whose content names a different revision is refused.
    store
        .save_material_revision(&material_revision("paint", "rev-2", None, None))
        .unwrap();
    fs::copy(
        root.join("materials")
            .join("paint")
            .join("revisions")
            .join("rev-2.json"),
        root.join("materials")
            .join("paint")
            .join("revisions")
            .join("rev-1.json"),
    )
    .unwrap();
    let err = store
        .load_material_revision(
            &MaterialId::new("paint").unwrap(),
            &MaterialRevisionId::new("rev-1").unwrap(),
        )
        .unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InvalidInput);
    assert!(matches!(err, StorageError::CorruptManifest { .. }));

    // The listing fails closed on the same mismatch.
    let err = store
        .material_revisions(&MaterialId::new("paint").unwrap())
        .unwrap_err();
    assert!(matches!(err, StorageError::CorruptManifest { .. }));
}

#[test]
fn unsafe_material_ids_are_rejected_by_storage() {
    let tmp = TempDir::new("material-unsafe-id");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Unsafe material id test").unwrap();

    // Token rules allow '/' and '..', so storage applies stem checks.
    let record = MaterialRevisionRecord::try_new(
        project_id(),
        MaterialId::new("paint/../evil").unwrap(),
        MaterialRevisionId::new("rev-1").unwrap(),
        None,
        None,
        material_intent(),
    )
    .unwrap();
    let err = store.save_material_revision(&record).unwrap_err();
    assert!(matches!(err, StorageError::PathEscape { .. }));
    assert_eq!(err.category(), ErrorCategory::InvalidInput);

    assert!(matches!(
        store.material_revisions(&MaterialId::new("paint/../evil").unwrap()),
        Err(StorageError::PathEscape { .. })
    ));
}

#[test]
fn future_version_material_revisions_are_rejected() {
    let tmp = TempDir::new("material-future");
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "Future material test").unwrap();

    store
        .save_material_revision(&material_revision("paint", "rev-1", None, None))
        .unwrap();

    // Tamper the persisted document's contract version.
    let path = root
        .join("materials")
        .join("paint")
        .join("revisions")
        .join("rev-1.json");
    let text = fs::read_to_string(&path).unwrap();
    let tampered = text.replace(
        &format!("\"contract_version\": {CONTRACT_VERSION}"),
        &format!("\"contract_version\": {}", CONTRACT_VERSION + 1),
    );
    assert_ne!(tampered, text, "tampering must change the document");
    fs::write(&path, tampered).unwrap();

    let err = store
        .load_material_revision(
            &MaterialId::new("paint").unwrap(),
            &MaterialRevisionId::new("rev-1").unwrap(),
        )
        .unwrap_err();
    assert!(matches!(err, StorageError::FutureVersion { .. }));
}
