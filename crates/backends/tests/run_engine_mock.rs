//! LM-005 integration test: the run engine driven through the mock
//! adapter (`libremodeler-backends`).
//!
//! The core stub-adapter coverage lives in `crates/core/tests/run.rs`;
//! this file exercises the same engine against the LM-004 mock's own
//! controls (deterministic revision chaining, `fail_next_operation`,
//! `without_operation`) so the engine is proven against a second,
//! independent adapter. All mock output stays synthetic (LM-004 scope
//! boundary, DESIGN.md 8.3).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use libremodeler_backends::MockAdapter;
use libremodeler_core::backend::BackendAdapter;
use libremodeler_core::error::ErrorCategory;
use libremodeler_core::id::{ActionId, ProjectId, RevisionId, RunId};
use libremodeler_core::operations::{OperationName, OperationStatus};
use libremodeler_core::run::{PlannedAction, RunBudget, RunEngine, RunEventKind, RunState};
use libremodeler_core::storage::ProjectStore;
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
            "libremodeler-lm005-mock-{tag}-{}-{nanos}-{n}",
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

fn test_project(tag: &str) -> (TempDir, ProjectStore) {
    let tmp = TempDir::new(tag);
    let root = tmp.path().join("project");
    let store = ProjectStore::init(
        &root,
        ProjectId::new("lm005-mock-project").unwrap(),
        "LM-005 mock run test",
    )
    .unwrap();
    (tmp, store)
}

fn cylinder(action: &str, expected: Option<&str>) -> PlannedAction {
    PlannedAction::try_new(
        ActionId::new(action).unwrap(),
        OperationName::new("mesh.create_cylinder").unwrap(),
        None,
        json!({
            "radius_m": 0.03,
            "height_m": 0.01,
            "segments": 8,
            "object_id": format!("hub-{action}"),
        }),
        expected.map(|value| RevisionId::new(value).unwrap()),
    )
    .unwrap()
}

/// A mock adapter in the Ready lifecycle state.
fn ready_mock() -> MockAdapter {
    let mut adapter = MockAdapter::new();
    adapter.initialize().expect("mock initializes");
    adapter
}

#[test]
fn mock_backed_run_completes_with_chained_revisions() {
    let (_tmp, store) = test_project("complete");
    let run = RunId::new("run-mock-complete").unwrap();
    let mut adapter = ready_mock();

    // The run starts on the mock's initial scene revision.
    let base = adapter.revision_id();
    assert_eq!(base.as_str(), "rev-000000");
    let mut engine = RunEngine::create(&store, run.clone(), base, RunBudget::new()).unwrap();
    engine
        .schedule(cylinder("act-1", Some("rev-000000")))
        .unwrap();
    // The second action chains onto the revision the first produced.
    engine
        .schedule(cylinder("act-2", Some("rev-000001")))
        .unwrap();

    let registry = adapter.registry().clone();
    let outcome = engine.run_pending(&registry, &mut adapter).unwrap();

    assert_eq!(outcome.state, RunState::Completed);
    assert_eq!(outcome.actions_executed, 2);
    // The engine tracked the mock's scene revision through both actions.
    assert_eq!(
        engine.state().current_revision.as_ref(),
        Some(&adapter.revision_id())
    );
    assert_eq!(
        engine.state().current_revision.as_ref().map(|r| r.as_str()),
        Some("rev-000002")
    );

    // Events persisted and the project validates.
    let events = store.run_events(&run).unwrap();
    assert_eq!(events.len() as u64, outcome.last_event_seq);
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        RunEventKind::ActionFinished {
            status: OperationStatus::Succeeded,
            ..
        }
    )));
    store.validate().unwrap();
}

#[test]
fn mock_scheduled_failure_fails_run_with_backend_error() {
    let (_tmp, store) = test_project("fail");
    let run = RunId::new("run-mock-fail").unwrap();
    let mut adapter = ready_mock();
    adapter.fail_next_operation("mesh boolean produced an empty result");

    let base = adapter.revision_id();
    let mut engine = RunEngine::create(&store, run.clone(), base, RunBudget::new()).unwrap();
    engine.schedule(cylinder("act-1", None)).unwrap();

    let registry = adapter.registry().clone();
    let err = engine.run_pending(&registry, &mut adapter).unwrap_err();
    assert_eq!(err.category(), ErrorCategory::BackendFailure);
    assert_eq!(engine.current_state(), RunState::Failed);

    // The failure is recorded with the mock's structured error.
    let events = store.run_events(&run).unwrap();
    let finished = events.iter().find_map(|event| match &event.kind {
        RunEventKind::ActionFinished { status, error, .. } => Some((*status, error.clone())),
        _ => None,
    });
    let (status, error) = finished.expect("action_finished recorded");
    assert_eq!(status, OperationStatus::Failed);
    assert!(matches!(error, Some(e) if e.category() == ErrorCategory::BackendFailure));
    store.validate().unwrap();
}

#[test]
fn mock_missing_capability_fails_run_before_execution() {
    let (_tmp, store) = test_project("capability");
    let run = RunId::new("run-mock-capability").unwrap();
    // The mock's own control surface: drop one advertised capability.
    let mut adapter = MockAdapter::new().without_operation("mesh.create_cylinder");
    adapter.initialize().expect("mock initializes");

    let base = adapter.revision_id();
    let mut engine = RunEngine::create(&store, run.clone(), base, RunBudget::new()).unwrap();
    engine.schedule(cylinder("act-1", None)).unwrap();

    let registry = adapter.registry().clone();
    let err = engine.run_pending(&registry, &mut adapter).unwrap_err();
    assert_eq!(err.category(), ErrorCategory::MissingCapability);
    assert_eq!(engine.current_state(), RunState::Failed);
}
