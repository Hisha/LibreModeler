//! LM-015 integration tests: crash recovery and revision reconciliation
//! (DESIGN.md 7.3, 11, 13; assignment LM-015).
//!
//! Covers the acceptance criteria:
//! - (A) interruption injected before backend execution (engine dropped
//!   after the journaled intent, dispatch never reached), after backend
//!   execution (a crash inside the adapter unwinds through `run_pending`,
//!   leaving the journal at `running`) and during manifest writes (failed
//!   atomic writes leave the previous records intact);
//! - (B) restart does not duplicate operations (queued entries execute
//!   exactly once; a `running` entry confirmed by the durable event log is
//!   never repeated) and never overwrites external edits (hash detection +
//!   explicit import preserves the edited file);
//! - (C) corrupt or ambiguous state yields a recoverable diagnostic with
//!   preserved evidence (tolerant per-document audit; stale locks and
//!   orphaned temp files are reported and removed only explicitly).
//!
//! All tests run in unique temporary directories and clean up after
//! themselves. Crash injection uses the same techniques as the LM-005 run
//! tests: engine drop between lifecycle points, a panicking stub adapter
//! unwinding through the engine, and hand-crafted journal states for the
//! atomic-write crash windows. No process is killed.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use libremodeler_core::ContractError;
use libremodeler_core::backend::{
    BackendAdapter, ExecutionContext, ExportRequest, ExportResult, HealthStatus, InspectionReport,
    LifecycleState, RenderArtifact, RenderRequest,
};
use libremodeler_core::capability::{BackendDescriptor, OperationCapability};
use libremodeler_core::id::{ActionId, ArtifactId, ProjectId, RevisionId, RunId};
use libremodeler_core::operations::{OperationName, OperationRequest, OperationResult};
use libremodeler_core::records::Revision;
use libremodeler_core::recovery::{
    FindingKind, audit, cleanup_stale_temp_files, import_artifact, process_alive,
    recover_stale_lock,
};
use libremodeler_core::registry::OperationRegistry;
use libremodeler_core::run::{
    InterruptedResolution, PlannedAction, RunBudget, RunEngine, RunEventKind, RunState,
};
use libremodeler_core::storage::{LOCK_FILE, ProjectStore, REVISIONS_DIR, RUNS_DIR, StorageError};
use serde_json::json;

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
            "libremodeler-lm015-{tag}-{}-{nanos}-{n}",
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
    ProjectId::new("lm015-project").unwrap()
}

fn run_id(value: &str) -> RunId {
    RunId::new(value).unwrap()
}

fn revision_id(value: &str) -> RevisionId {
    RevisionId::new(value).unwrap()
}

fn action_id(value: &str) -> ActionId {
    ActionId::new(value).unwrap()
}

fn artifact_id(value: &str) -> ArtifactId {
    ArtifactId::new(value).unwrap()
}

fn cylinder(action: &str) -> PlannedAction {
    PlannedAction::try_new(
        action_id(action),
        OperationName::new("mesh.create_cylinder").unwrap(),
        None,
        json!({
            "radius_m": 0.03,
            "height_m": 0.01,
            "segments": 8,
            "object_id": format!("hub-{action}"),
        }),
        None,
    )
    .unwrap()
}

/// A project initialized in a fresh temporary directory.
fn test_project(tag: &str) -> (TempDir, ProjectStore) {
    let tmp = TempDir::new(tag);
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "LM-015 recovery test").unwrap();
    (tmp, store)
}

const ALL_STANDARD_OPERATIONS: [&str; 4] = [
    "scene.describe",
    "mesh.create_cylinder",
    "view.render",
    "project.export",
];

fn descriptor_for() -> BackendDescriptor {
    let capabilities = ALL_STANDARD_OPERATIONS
        .iter()
        .map(|name| {
            OperationCapability::try_new(
                OperationName::new(*name).unwrap(),
                format!("stub capability for {name}"),
                true,
            )
            .unwrap()
        })
        .collect();
    BackendDescriptor::try_new("stub", "Stub backend", "0.1.0", capabilities).unwrap()
}

/// Minimal deterministic adapter for recovery tests.
struct StubAdapter {
    descriptor: BackendDescriptor,
    next_revision: Option<RevisionId>,
    /// When true, `execute` panics: an injected crash between the durable
    /// dispatch checkpoint and the completion record.
    panic_on_execute: bool,
    /// Number of `execute` calls observed.
    executed: usize,
}

impl StubAdapter {
    fn new() -> Self {
        Self {
            descriptor: descriptor_for(),
            next_revision: Some(revision_id("rev-000002")),
            panic_on_execute: false,
            executed: 0,
        }
    }
}

impl BackendAdapter for StubAdapter {
    fn descriptor(&self) -> &BackendDescriptor {
        &self.descriptor
    }

    fn state(&self) -> LifecycleState {
        LifecycleState::Ready
    }

    fn initialize(&mut self) -> Result<(), ContractError> {
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), ContractError> {
        Ok(())
    }

    fn health(&self) -> HealthStatus {
        HealthStatus::healthy()
    }

    fn execute(
        &mut self,
        request: &OperationRequest,
        _context: &ExecutionContext,
    ) -> Result<OperationResult, ContractError> {
        self.executed += 1;
        if self.panic_on_execute {
            // Injected crash: the journal is already `running` and the
            // `action_started` event is durable, but no completion event
            // and no terminal journal write will happen.
            panic!("LM-015 test: injected crash inside backend execution");
        }
        Ok(OperationResult {
            operation: request.operation.clone(),
            status: libremodeler_core::operations::OperationStatus::Succeeded,
            output: Some(json!({"created": true})),
            revision: self.next_revision.clone(),
            error: None,
            evidence: Vec::new(),
            measurements: Vec::new(),
        })
    }

    fn inspect(&mut self, _context: &ExecutionContext) -> Result<InspectionReport, ContractError> {
        InspectionReport::try_new(revision_id("rev-000000"), Vec::new(), Vec::new(), false)
    }

    fn render(
        &mut self,
        request: &RenderRequest,
        _context: &ExecutionContext,
    ) -> Result<RenderArtifact, ContractError> {
        RenderArtifact::try_new(
            "evidence/stub.png",
            request.view,
            request.width_px,
            request.height_px,
            revision_id("rev-000000"),
            "stub 0.1.0",
            false,
        )
    }

    fn export(
        &mut self,
        request: &ExportRequest,
        _context: &ExecutionContext,
    ) -> Result<ExportResult, ContractError> {
        ExportResult::try_new(
            "exports/stub.stl",
            request.format.clone(),
            Vec::new(),
            false,
        )
    }
}

fn standard_registry() -> OperationRegistry {
    OperationRegistry::standard()
}

// ---------------------------------------------------------------------------
// Helpers: journal inspection and crash-window crafting
// ---------------------------------------------------------------------------

fn journal_file(root: &Path, run: &str) -> PathBuf {
    root.join(RUNS_DIR).join(run).join("actions.json")
}

/// Rewrites the on-disk journal entry status, simulating a crash that lost
/// the journal write (the previous durable state plus the crafted status).
fn craft_journal_status(root: &Path, run: &str, index: usize, status: &str) {
    let path = journal_file(root, run);
    let content = fs::read_to_string(&path).expect("journal exists");
    let mut value: serde_json::Value =
        serde_json::from_str(&content).expect("journal is valid JSON");
    value["entries"][index]["status"] = json!(status);
    fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
}

fn journal_status_on_disk(root: &Path, run: &str, index: usize) -> String {
    let content = fs::read_to_string(journal_file(root, run)).expect("journal exists");
    let value: serde_json::Value = serde_json::from_str(&content).expect("journal is valid JSON");
    value["entries"][index]["status"]
        .as_str()
        .expect("status is a string")
        .to_owned()
}

fn count_events(store: &ProjectStore, run: &RunId, kind: impl Fn(&RunEventKind) -> bool) -> usize {
    store
        .run_events(run)
        .expect("event log readable")
        .iter()
        .filter(|event| kind(&event.kind))
        .count()
}

/// A revision record with one artifact whose file exists with known content.
///
/// Returns the artifact file path, its current content hash and the record.
fn recorded_artifact_revision(
    store: &ProjectStore,
    revision: &str,
    artifact: &str,
    content: &str,
) -> (String, String, Revision) {
    let rev = revision_id(revision);
    let relative = format!("{REVISIONS_DIR}/{revision}/native.blend");
    let file = store.root().join(&relative);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, content).unwrap();
    let sha256 = store.hash_artifact(&relative).unwrap();
    let record = libremodeler_core::records::ArtifactRecord::try_new_with_hash(
        artifact_id(artifact),
        rev.clone(),
        "native",
        relative.clone(),
        Some(sha256.clone()),
    )
    .unwrap();
    let revision = Revision::try_new_with_artifacts(
        rev,
        project_id(),
        None,
        Some("stub 0.1.0".to_owned()),
        vec![record],
    )
    .unwrap();
    store.save_revision(&revision).unwrap();
    (relative, sha256, revision)
}

// ---------------------------------------------------------------------------
// (A)/(B) Interruption before backend execution: the intent survived
// ---------------------------------------------------------------------------

#[test]
fn crash_before_dispatch_resumes_without_repeating() {
    let (tmp, store) = test_project("crash-before");
    let root = tmp.path().join("project");
    let run = run_id("run-before");
    {
        // The engine persists the intent journal on schedule, then "crashes"
        // (drop) before run_pending dispatches anything.
        let mut engine = RunEngine::create(
            &store,
            run.clone(),
            revision_id("rev-000001"),
            RunBudget::new(),
        )
        .unwrap();
        engine.schedule(cylinder("act-1")).unwrap();
        engine.schedule(cylinder("act-2")).unwrap();
        let journal = store.load_action_journal(&run).unwrap();
        assert_eq!(journal.entries.len(), 2);
        assert!(journal
            .entries
            .iter()
            .all(|entry| entry.status == libremodeler_core::operations::OperationStatus::Queued));
    }

    // Restart: the queued entries rebuild the pending queue; nothing ran.
    let store = ProjectStore::open(&root).unwrap();
    let mut engine = RunEngine::load(&store, &run).unwrap();
    assert_eq!(engine.pending_count(), 2);
    assert!(engine.interrupted_actions().is_empty());
    assert_eq!(
        count_events(&store, &run, |kind| matches!(
            kind,
            RunEventKind::ActionStarted { .. }
        )),
        0,
        "no dispatch happened before the crash"
    );

    let mut adapter = StubAdapter::new();
    let outcome = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap();
    assert_eq!(outcome.state, RunState::Completed);
    assert_eq!(adapter.executed, 2, "each intent executes exactly once");

    // Both entries are terminal in the journal: a later resume never repeats.
    let journal = store.load_action_journal(&run).unwrap();
    assert!(
        journal
            .entries
            .iter()
            .all(|entry| entry.status == libremodeler_core::operations::OperationStatus::Succeeded)
    );
    let mut reloaded = RunEngine::load(&store, &run).unwrap();
    assert_eq!(reloaded.pending_count(), 0);
    assert!(reloaded.interrupted_actions().is_empty());
    assert_eq!(reloaded.current_state(), RunState::Completed);
    // No further execution is possible or performed.
    let mut adapter = StubAdapter::new();
    assert!(
        reloaded
            .run_pending(&standard_registry(), &mut adapter)
            .is_err()
    );
    assert_eq!(adapter.executed, 0);
}

// ---------------------------------------------------------------------------
// (A)/(B) Interruption after backend execution: uncertain outcome
// ---------------------------------------------------------------------------

#[test]
fn crash_inside_adapter_requires_user_decision_and_retry_runs_once() {
    let (tmp, store) = test_project("crash-inside");
    let root = tmp.path().join("project");
    let run = run_id("run-inside");
    {
        let mut engine = RunEngine::create(
            &store,
            run.clone(),
            revision_id("rev-000001"),
            RunBudget::new(),
        )
        .unwrap();
        engine.schedule(cylinder("act-1")).unwrap();
        let mut adapter = StubAdapter::new();
        adapter.panic_on_execute = true;
        // The crash unwinds through run_pending: the journal `running`
        // marker and the `action_started` event are already durable, the
        // completion record never is.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            engine.run_pending(&standard_registry(), &mut adapter)
        }));
        assert!(result.is_err(), "the injected crash must unwind");
        assert_eq!(adapter.executed, 1);
    }

    // Restart: the `running` entry without a completion event is interrupted.
    let store = ProjectStore::open(&root).unwrap();
    let mut engine = RunEngine::load(&store, &run).unwrap();
    let interrupted = engine.interrupted_actions();
    assert_eq!(interrupted.len(), 1);
    assert_eq!(interrupted[0], action_id("act-1"));
    assert_eq!(
        engine.pending_count(),
        0,
        "uncertain actions are not auto-queued"
    );
    assert_eq!(engine.current_state(), RunState::Executing);

    // Resume is refused until the user decides; the request is durable.
    let mut adapter = StubAdapter::new();
    let err = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap_err();
    assert!(
        matches!(&err, ContractError::InvalidField { field, .. } if field == "state"),
        "unexpected error: {err:?}"
    );
    assert_eq!(adapter.executed, 0, "nothing executes before the decision");
    assert_eq!(
        engine.current_state(),
        RunState::Executing,
        "the run stays where it was"
    );
    assert_eq!(
        count_events(&store, &run, |kind| matches!(
            kind,
            RunEventKind::UserDecisionRequested { .. }
        )),
        1,
        "the decision request is recorded durably"
    );
    // The audit reports the uncertain action as recoverable evidence.
    let report = audit(&store).unwrap();
    let interrupted_findings = report.findings_of(FindingKind::InterruptedAction);
    assert_eq!(interrupted_findings.len(), 1);
    assert!(interrupted_findings[0].path.ends_with("actions.json"));
    assert!(interrupted_findings[0].detail.contains("act-1"));

    // Resolving an action that is not interrupted is rejected.
    assert!(
        engine
            .resolve_interrupted(&action_id("act-9"), InterruptedResolution::Retry)
            .is_err()
    );

    // The user authorized a retry: the action re-enters the queue at the
    // front and executes exactly once more.
    engine
        .resolve_interrupted(&action_id("act-1"), InterruptedResolution::Retry)
        .unwrap();
    assert!(engine.interrupted_actions().is_empty());
    assert_eq!(engine.pending_count(), 1);
    let journal = engine.journal();
    let entry = journal.entry(&action_id("act-1")).unwrap();
    assert_eq!(
        entry.status,
        libremodeler_core::operations::OperationStatus::Queued
    );
    assert!(entry.note.is_some(), "the decision note is kept");

    let outcome = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap();
    assert_eq!(outcome.state, RunState::Completed);
    assert_eq!(adapter.executed, 1, "the retry executes exactly once");
    assert_eq!(
        count_events(&store, &run, |kind| matches!(
            kind,
            RunEventKind::ActionStarted { .. }
        )),
        2,
        "one dispatch before the crash, one after the decision"
    );
    let journal = store.load_action_journal(&run).unwrap();
    let entry = journal.entry(&action_id("act-1")).unwrap();
    assert_eq!(
        entry.status,
        libremodeler_core::operations::OperationStatus::Succeeded
    );
    assert!(entry.note.is_some(), "the decision note survives the run");
}

#[test]
fn crash_after_running_marker_before_dispatch_is_interrupted_too() {
    // The crash window between the journal `running` marker and the actual
    // dispatch leaves no `action_started` event either; the outcome is still
    // uncertain and the user must decide (it is never silently repeated).
    let (tmp, store) = test_project("crash-marker");
    let root = tmp.path().join("project");
    let run = run_id("run-marker");
    {
        let mut engine = RunEngine::create(
            &store,
            run.clone(),
            revision_id("rev-000001"),
            RunBudget::new(),
        )
        .unwrap();
        engine.schedule(cylinder("act-1")).unwrap();
    }
    // Craft the window: the intent entry stuck at `running`, no events yet.
    craft_journal_status(&root, "run-marker", 0, "running");

    let store = ProjectStore::open(&root).unwrap();
    let mut engine = RunEngine::load(&store, &run).unwrap();
    assert_eq!(
        engine.interrupted_actions(),
        [action_id("act-1")].as_slice()
    );

    // Skip: the user accepts the uncertainty; the action is never repeated.
    engine
        .resolve_interrupted(&action_id("act-1"), InterruptedResolution::Skip)
        .unwrap();
    let mut adapter = StubAdapter::new();
    let outcome = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap();
    assert_eq!(outcome.state, RunState::Completed);
    assert_eq!(adapter.executed, 0, "a skipped action is never executed");

    let journal = store.load_action_journal(&run).unwrap();
    let entry = journal.entry(&action_id("act-1")).unwrap();
    assert_eq!(
        entry.status,
        libremodeler_core::operations::OperationStatus::Cancelled
    );
    assert!(entry.note.is_some(), "the skip decision is recorded");
}

#[test]
fn running_entry_confirmed_by_event_log_is_never_repeated() {
    // Crash window: the durable `action_finished` event survived but the
    // journal terminal write was lost. Resume must trust the event log and
    // never repeat the operation.
    let (tmp, store) = test_project("crash-confirm");
    let root = tmp.path().join("project");
    let run = run_id("run-confirm");
    {
        let mut engine = RunEngine::create(
            &store,
            run.clone(),
            revision_id("rev-000001"),
            RunBudget::new(),
        )
        .unwrap();
        engine.schedule(cylinder("act-1")).unwrap();
        engine
            .run_pending(&standard_registry(), &mut StubAdapter::new())
            .unwrap();
    }
    // Lose the journal terminal write: the entry looks `running` again.
    craft_journal_status(&root, "run-confirm", 0, "running");

    let store = ProjectStore::open(&root).unwrap();
    let mut engine = RunEngine::load(&store, &run).unwrap();
    assert!(
        engine.interrupted_actions().is_empty(),
        "the durable completion event confirms the operation"
    );
    assert_eq!(engine.pending_count(), 0);
    let entry = engine.journal().entry(&action_id("act-1")).unwrap();
    assert_eq!(
        entry.status,
        libremodeler_core::operations::OperationStatus::Succeeded,
        "the in-memory journal is synced from the event log"
    );
    // The on-disk journal is untouched until the next journal write: the
    // reconciliation never rewrites user data behind its back.
    assert_eq!(journal_status_on_disk(&root, "run-confirm", 0), "running");
    // The run is terminal; a resume attempt is refused and executes nothing.
    let mut adapter = StubAdapter::new();
    assert!(
        engine
            .run_pending(&standard_registry(), &mut adapter)
            .is_err()
    );
    assert_eq!(adapter.executed, 0);
}

// ---------------------------------------------------------------------------
// (A) Atomic writes: a failed write changes nothing
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn failed_journal_write_changes_nothing_in_memory_or_on_disk() {
    use std::os::unix::fs::PermissionsExt;

    let (tmp, store) = test_project("journal-readonly");
    let root = tmp.path().join("project");
    let run = run_id("run-readonly");
    let mut engine = RunEngine::create(
        &store,
        run.clone(),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    engine.schedule(cylinder("act-1")).unwrap();
    let on_disk = fs::read(journal_file(&root, "run-readonly")).unwrap();

    // Make the run directory read-only so the next journal write fails.
    let run_dir = root.join(RUNS_DIR).join("run-readonly");
    fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::File::create(run_dir.join(".probe")).is_ok() {
        fs::remove_file(run_dir.join(".probe")).ok();
        fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipping: permission bits are not enforced for this user");
        return;
    }

    let err = engine.schedule(cylinder("act-2")).unwrap_err();
    assert!(
        matches!(err, ContractError::InternalFault { .. }),
        "{err:?}"
    );
    // Clone-commit: the in-memory journal is unchanged ...
    assert_eq!(engine.journal().entries.len(), 1);
    assert_eq!(engine.pending_count(), 1);
    // ... and so is the on-disk journal (the atomic write left no trace).
    assert_eq!(
        fs::read(journal_file(&root, "run-readonly")).unwrap(),
        on_disk
    );

    fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn failed_import_leaves_the_revision_record_intact() {
    use std::os::unix::fs::PermissionsExt;

    let (_tmp, store) = test_project("import-readonly");
    let (relative, _, _) = recorded_artifact_revision(&store, "rev-1", "art-1", "v1");
    let record_path = store.root().join(REVISIONS_DIR).join("rev-1.json");
    let before = fs::read(&record_path).unwrap();
    let file_path = store.root().join(&relative);
    fs::write(&file_path, "v2-external").unwrap();

    // Make the revisions directory read-only: the atomic import write fails.
    let revisions_dir = store.root().join(REVISIONS_DIR);
    fs::set_permissions(&revisions_dir, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::File::create(revisions_dir.join(".probe")).is_ok() {
        fs::remove_file(revisions_dir.join(".probe")).ok();
        fs::set_permissions(&revisions_dir, fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipping: permission bits are not enforced for this user");
        return;
    }

    let err = import_artifact(&store, &revision_id("rev-1"), &artifact_id("art-1")).unwrap_err();
    assert!(matches!(err, StorageError::Io { .. }), "{err:?}");
    // The previous record is intact and the externally edited file is kept.
    assert_eq!(fs::read(&record_path).unwrap(), before);
    assert_eq!(fs::read_to_string(&file_path).unwrap(), "v2-external");

    fs::set_permissions(&revisions_dir, fs::Permissions::from_mode(0o755)).unwrap();
}

// ---------------------------------------------------------------------------
// (B) External edits: hash detection, explicit import, never overwritten
// ---------------------------------------------------------------------------

#[test]
fn external_edit_is_detected_and_explicitly_imported() {
    let (_tmp, store) = test_project("external-edit");
    let (relative, sha_v1, revision) = recorded_artifact_revision(&store, "rev-1", "art-1", "v1");
    store.validate().unwrap();
    assert!(audit(&store).unwrap().is_clean());

    // An external edit changes the content behind the recorded hash.
    let file_path = store.root().join(&relative);
    fs::write(&file_path, "v2-external").unwrap();
    let sha_v2 = store.hash_artifact(&relative).unwrap();
    assert_ne!(sha_v1, sha_v2);

    // The strict integrity check fails closed ...
    let err = store.validate().unwrap_err();
    assert!(matches!(err, StorageError::HashMismatch { .. }), "{err:?}");
    // ... and the tolerant audit reports it as an external edit.
    let report = audit(&store).unwrap();
    let edits = report.findings_of(FindingKind::ExternallyEdited);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].path, relative);
    assert!(edits[0].detail.contains("art-1"));

    // The explicit import updates only the record's hash.
    let updated = import_artifact(&store, &revision_id("rev-1"), &artifact_id("art-1")).unwrap();
    assert_eq!(
        updated.artifacts[0].sha256.as_deref(),
        Some(sha_v2.as_str())
    );
    // The externally edited file is preserved: importing never writes it.
    assert_eq!(fs::read_to_string(&file_path).unwrap(), "v2-external");
    store.validate().unwrap();
    assert!(audit(&store).unwrap().is_clean());
    // The revision record on disk carries the new hash.
    let on_disk: Revision = store
        .revisions()
        .unwrap()
        .into_iter()
        .find(|revision| revision.revision_id == revision_id("rev-1"))
        .expect("revision present");
    assert_eq!(
        on_disk.artifacts[0].sha256.as_deref(),
        Some(sha_v2.as_str())
    );
    assert_eq!(on_disk.parent_revision, revision.parent_revision);

    // Importing an unrecorded artifact is refused.
    assert!(matches!(
        import_artifact(&store, &revision_id("rev-1"), &artifact_id("art-9")),
        Err(StorageError::InvalidContract { .. })
    ));
}

#[test]
fn missing_artifact_is_reported_and_never_recreated() {
    let (_tmp, store) = test_project("missing-artifact");
    let (relative, _, _) = recorded_artifact_revision(&store, "rev-1", "art-1", "v1");
    let file_path = store.root().join(&relative);
    fs::remove_file(&file_path).unwrap();

    let report = audit(&store).unwrap();
    let missing = report.findings_of(FindingKind::MissingArtifact);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].path, relative);
    // The audit is read-only: the missing file stays missing.
    assert!(!file_path.exists());
    // Importing a missing artifact is refused (no hash to import).
    assert!(matches!(
        import_artifact(&store, &revision_id("rev-1"), &artifact_id("art-1")),
        Err(StorageError::NotFound { .. })
    ));
}

#[test]
fn unrecorded_revision_files_are_preserved_for_inspection() {
    let (_tmp, store) = test_project("unrecorded");
    let (_relative, _, _) = recorded_artifact_revision(&store, "rev-1", "art-1", "v1");
    // Staged output under the revision directory that no record references.
    let staged = store
        .root()
        .join(REVISIONS_DIR)
        .join("rev-1")
        .join("views")
        .join("extra.png");
    fs::create_dir_all(staged.parent().unwrap()).unwrap();
    fs::write(&staged, "staged bytes").unwrap();

    let report = audit(&store).unwrap();
    let unrecorded = report.findings_of(FindingKind::UnrecordedRevisionFile);
    assert_eq!(unrecorded.len(), 1);
    assert!(unrecorded[0].path.ends_with("rev-1/views/extra.png"));
    // Evidence is preserved, never deleted by the audit.
    assert_eq!(fs::read_to_string(&staged).unwrap(), "staged bytes");
}

// ---------------------------------------------------------------------------
// (C) Corrupt or ambiguous state: recoverable diagnostics, evidence kept
// ---------------------------------------------------------------------------

#[test]
fn corrupt_document_is_tolerated_per_document() {
    let (tmp, store) = test_project("corrupt");
    let root = tmp.path().join("project");
    // One valid revision with an externally edited artifact ...
    let (relative, _, _) = recorded_artifact_revision(&store, "rev-1", "art-1", "v1");
    fs::write(store.root().join(&relative), "v2-external").unwrap();
    // ... and one corrupt revision record.
    let corrupt_path = root.join(REVISIONS_DIR).join("rev-2.json");
    let corrupt_bytes = b"this is not a revision document {{{".to_vec();
    fs::write(&corrupt_path, &corrupt_bytes).unwrap();

    // The strict check fails closed on the whole project ...
    assert!(store.validate().is_err());
    // ... but the tolerant audit reports every condition independently.
    let report = audit(&store).unwrap();
    let corrupt = report.findings_of(FindingKind::CorruptDocument);
    assert_eq!(corrupt.len(), 1);
    assert!(corrupt[0].path.ends_with("rev-2.json"));
    assert_eq!(report.findings_of(FindingKind::ExternallyEdited).len(), 1);
    // The corrupt evidence is preserved byte-for-byte.
    assert_eq!(fs::read(&corrupt_path).unwrap(), corrupt_bytes);
}

#[test]
fn corrupt_journal_is_reported_and_run_loading_still_fails_closed() {
    let (tmp, store) = test_project("corrupt-journal");
    let root = tmp.path().join("project");
    let run = run_id("run-corrupt");
    {
        let mut engine = RunEngine::create(
            &store,
            run.clone(),
            revision_id("rev-000001"),
            RunBudget::new(),
        )
        .unwrap();
        engine.schedule(cylinder("act-1")).unwrap();
    }
    fs::write(journal_file(&root, "run-corrupt"), b"garbage{{{").unwrap();

    // The audit reports the corrupt journal without touching it ...
    let report = audit(&store).unwrap();
    let corrupt = report.findings_of(FindingKind::CorruptDocument);
    assert_eq!(corrupt.len(), 1);
    assert!(corrupt[0].path.ends_with("actions.json"));
    assert_eq!(
        fs::read(journal_file(&root, "run-corrupt")).unwrap(),
        b"garbage{{{"
    );
    // ... while loading the run fails closed: ambiguous state is never guessed.
    assert!(RunEngine::load(&store, &run).is_err());
}

// ---------------------------------------------------------------------------
// Stale locks: never automatic, explicit and guarded
// ---------------------------------------------------------------------------

/// A pid that cannot exist on Linux (larger than any kernel pid), used as a
/// deterministically dead writer.
#[cfg(target_os = "linux")]
const DEAD_PID: u32 = u32::MAX;

#[cfg(target_os = "linux")]
#[test]
fn stale_lock_is_detected_and_recovered_explicitly() {
    let (_tmp, store) = test_project("stale-lock");
    let lock_path = store.root().join(LOCK_FILE);
    fs::write(&lock_path, format!("pid={DEAD_PID} started=1s")).unwrap();

    // The audit flags the lock as stale with the holder evidence.
    let report = audit(&store).unwrap();
    let stale = report.findings_of(FindingKind::StaleLock);
    assert_eq!(stale.len(), 1);
    assert!(stale[0].detail.contains(&DEAD_PID.to_string()));
    assert!(lock_path.exists(), "the audit never removes the lock");

    // Recovery with a pid other than the observed one is refused: the lock
    // must still name what the caller inspected.
    let err = recover_stale_lock(&store, DEAD_PID - 1).unwrap_err();
    assert!(matches!(err, StorageError::LockHeld { .. }), "{err:?}");
    assert!(lock_path.exists());

    // The confirmed recovery removes it; the audit is then clean.
    recover_stale_lock(&store, DEAD_PID).unwrap();
    assert!(!lock_path.exists());
    assert!(
        audit(&store)
            .unwrap()
            .findings_of(FindingKind::StaleLock)
            .is_empty()
    );
    // Recovery is idempotent when no lock exists.
    recover_stale_lock(&store, DEAD_PID).unwrap();
}

#[test]
fn live_locks_are_never_recovered() {
    let (_tmp, store) = test_project("live-lock");
    let lock_path = store.root().join(LOCK_FILE);
    let own_pid = std::process::id();
    fs::write(&lock_path, format!("pid={own_pid} started=1s")).unwrap();

    // A live (or unverifiable) holder produces no stale finding.
    assert!(
        audit(&store)
            .unwrap()
            .findings_of(FindingKind::StaleLock)
            .is_empty()
    );
    // A changed holder is refused: the lock must still name what the
    // caller observed.
    let err = recover_stale_lock(&store, own_pid + 1).unwrap_err();
    assert!(matches!(err, StorageError::LockHeld { .. }), "{err:?}");
    assert!(lock_path.exists());
    // Unparseable holder information is never attributed.
    fs::write(&lock_path, "unknown holder").unwrap();
    let err = recover_stale_lock(&store, own_pid).unwrap_err();
    assert!(matches!(err, StorageError::LockHeld { .. }), "{err:?}");
    assert!(lock_path.exists());

    // Where liveness is verifiable (Linux), a lock naming a live holder is
    // refused. Where it is not (Windows), the caller's explicit confirmation
    // of the observed pid is the gate by design (see [`process_alive`]).
    if process_alive(own_pid) == Some(true) {
        fs::write(&lock_path, format!("pid={own_pid} started=1s")).unwrap();
        let err = recover_stale_lock(&store, own_pid).unwrap_err();
        assert!(matches!(err, StorageError::LockHeld { .. }), "{err:?}");
        assert!(lock_path.exists());
    }
}

// ---------------------------------------------------------------------------
// Safe cleanup: only verifiably orphaned atomic-write residue is removed
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[test]
fn stale_temp_files_are_reported_and_cleaned_safely() {
    let (_tmp, store) = test_project("temp-cleanup");
    let root = store.root();
    // Orphaned residue of interrupted atomic writes (dead writer pid).
    let orphan_root = root.join(format!(".project.json.{DEAD_PID}.tmp"));
    let orphan_run_name = format!(".run_state.json.{DEAD_PID}.tmp");
    let orphan_run = root.join(RUNS_DIR).join("run-x").join(&orphan_run_name);
    fs::create_dir_all(orphan_run.parent().unwrap()).unwrap();
    fs::write(&orphan_root, b"partial").unwrap();
    fs::write(&orphan_run, b"partial").unwrap();
    // Live-writer residue and non-pattern files: preserved.
    let live = root.join(format!(".project.json.{}.tmp", std::process::id()));
    fs::write(&live, b"live").unwrap();
    let hidden = root.join(".hidden.tmp");
    fs::write(&hidden, b"not ours").unwrap();
    let unpatterned = root.join(format!("notes.{DEAD_PID}.tmp"));
    fs::write(&unpatterned, b"no leading dot").unwrap();

    // The audit flags exactly the two orphaned pattern files.
    let report = audit(&store).unwrap();
    let stale = report.findings_of(FindingKind::StaleTempFile);
    assert_eq!(stale.len(), 2, "findings: {:?}", report.findings);
    assert!(hidden.exists() && unpatterned.exists());

    // The explicit cleanup removes only those, returning their paths.
    let removed = cleanup_stale_temp_files(&store).unwrap();
    assert_eq!(removed.len(), 2);
    let orphan_name = format!(".project.json.{DEAD_PID}.tmp");
    assert!(removed.iter().any(|path| path == &orphan_name));
    assert!(removed.iter().any(|path| path.ends_with(&orphan_run_name)));
    assert!(!orphan_root.exists());
    assert!(!orphan_run.exists());
    // Everything else is preserved as evidence.
    assert!(live.exists());
    assert!(hidden.exists());
    assert!(unpatterned.exists());
    // A second sweep finds nothing.
    assert!(cleanup_stale_temp_files(&store).unwrap().is_empty());
    assert!(
        audit(&store)
            .unwrap()
            .findings_of(FindingKind::StaleTempFile)
            .is_empty()
    );
}

#[test]
fn live_and_foreign_files_survive_cleanup_on_every_platform() {
    let (_tmp, store) = test_project("temp-preserve");
    let root = store.root();
    // Live-writer residue and non-pattern files are never touched, even
    // where liveness cannot be verified (Windows path: no file is
    // verifiably orphaned, so cleanup removes nothing).
    let live = root.join(format!(".project.json.{}.tmp", std::process::id()));
    fs::write(&live, b"live").unwrap();
    let hidden = root.join(".hidden.tmp");
    fs::write(&hidden, b"not ours").unwrap();
    assert!(cleanup_stale_temp_files(&store).unwrap().is_empty());
    assert!(live.exists());
    assert!(hidden.exists());
}

// ---------------------------------------------------------------------------
// Layout boundaries: workflow staging is not audit noise
// ---------------------------------------------------------------------------

#[test]
fn workflow_work_directory_is_not_flagged() {
    let (tmp, store) = test_project("work-dir");
    let root = tmp.path().join("project");
    let run = run_id("run-work");
    {
        let mut engine = RunEngine::create(
            &store,
            run.clone(),
            revision_id("rev-000001"),
            RunBudget::new(),
        )
        .unwrap();
        engine.schedule(cylinder("act-1")).unwrap();
        // The LM-010 workflow keeps `runs/<run_id>/work/` as deliberate
        // working state; the audit must not flag it.
        let work = root.join(RUNS_DIR).join("run-work").join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("staged.blend"), b"working scene").unwrap();
    }

    let report = audit(&ProjectStore::open(&root).unwrap()).unwrap();
    assert!(
        report.is_clean(),
        "unexpected findings: {:?}",
        report.findings
    );
}

#[test]
fn fresh_project_audits_clean() {
    let (_tmp, store) = test_project("fresh");
    let report = audit(&store).unwrap();
    assert!(report.is_clean());
    assert!(report.findings_of(FindingKind::CorruptDocument).is_empty());
}
