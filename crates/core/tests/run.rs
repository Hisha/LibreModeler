//! LM-005 integration tests: run state machine, run engine and run
//! persistence (DESIGN.md 3.5, 11.3; assignment LM-005).
//!
//! Covers the acceptance criteria:
//! - R002: the ten-state transition table is enforced by the engine
//!   (illegal transitions rejected, terminal states stick).
//! - R003: events and action ids persist to `runs/<run_id>/events.jsonl`;
//!   stale expected revisions are rejected before execution.
//! - R004: configurable budgets end runs as `incomplete`; cancellation
//!   hooks (token, durable marker) end runs as `cancelled`.
//! - A001: project creation/inspection and rejection paths.
//!
//! All tests run in unique temporary directories and clean up after
//! themselves. Execution goes through a stub adapter defined here; the
//! mock-adapter coverage lives in `crates/backends/tests/run_engine_mock.rs`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use libremodeler_core::ContractError;
use libremodeler_core::backend::{
    BackendAdapter, CancellationToken, ExecutionContext, ExportRequest, ExportResult, HealthStatus,
    InspectionReport, LifecycleState, RenderArtifact, RenderRequest,
};
use libremodeler_core::capability::{BackendDescriptor, OperationCapability};
use libremodeler_core::error::ErrorCategory;
use libremodeler_core::id::{ActionId, ProjectId, RevisionId, RunId};
use libremodeler_core::operations::{
    OperationName, OperationRequest, OperationResult, OperationStatus,
};
use libremodeler_core::records::RunRecord;
use libremodeler_core::registry::OperationRegistry;
use libremodeler_core::run::{
    PlannedAction, RunBudget, RunEngine, RunEvent, RunEventKind, RunState, RunStateRecord,
};
use libremodeler_core::storage::{ProjectStore, StorageError};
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
            "libremodeler-lm005-{tag}-{}-{nanos}-{n}",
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
    ProjectId::new("lm005-project").unwrap()
}

fn run_id(value: &str) -> RunId {
    RunId::new(value).unwrap()
}

fn action_id(value: &str) -> ActionId {
    ActionId::new(value).unwrap()
}

fn revision_id(value: &str) -> RevisionId {
    RevisionId::new(value).unwrap()
}

fn cylinder(action: &str, expected: Option<&str>) -> PlannedAction {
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
        expected.map(revision_id),
    )
    .unwrap()
}

/// A project initialized in a fresh temporary directory.
fn test_project(tag: &str) -> (TempDir, ProjectStore) {
    let tmp = TempDir::new(tag);
    let root = tmp.path().join("project");
    let store = ProjectStore::init(&root, project_id(), "LM-005 run test").unwrap();
    (tmp, store)
}

// ---------------------------------------------------------------------------
// Stub adapter
// ---------------------------------------------------------------------------

const ALL_STANDARD_OPERATIONS: [&str; 4] = [
    "scene.describe",
    "mesh.create_cylinder",
    "view.render",
    "project.export",
];

/// Minimal deterministic adapter for engine tests.
struct StubAdapter {
    descriptor: BackendDescriptor,
    /// Revision reported by successful executions.
    next_revision: Option<RevisionId>,
    /// Rejection returned from `execute` before any work (Err path).
    reject_with: Option<ContractError>,
    /// Failure reported as a `Failed` result (Ok-with-error path).
    fail_with: Option<ContractError>,
    /// When true, `execute` reports a `Cancelled` status result.
    cancel_result: bool,
    /// Token clone cancelled while executing (mid-run cancellation hook).
    cancel_during_execute: Option<CancellationToken>,
    /// When true, `inspect` fails with a backend failure.
    inspect_fails: bool,
    /// Number of `execute` calls observed.
    executed: usize,
}

impl StubAdapter {
    fn new() -> Self {
        Self {
            descriptor: descriptor_for(&ALL_STANDARD_OPERATIONS),
            next_revision: None,
            reject_with: None,
            fail_with: None,
            cancel_result: false,
            cancel_during_execute: None,
            inspect_fails: false,
            executed: 0,
        }
    }

    /// An adapter advertising only `mesh.create_cylinder`.
    fn limited() -> Self {
        let mut adapter = Self::new();
        adapter.descriptor = descriptor_for(&["mesh.create_cylinder"]);
        adapter
    }
}

fn descriptor_for(names: &[&str]) -> BackendDescriptor {
    let capabilities = names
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
        context: &ExecutionContext,
    ) -> Result<OperationResult, ContractError> {
        self.executed += 1;
        // Adapters observe cancellation before doing work.
        context.check()?;
        if let Some(token) = &self.cancel_during_execute {
            token.cancel();
        }
        if let Some(err) = &self.reject_with {
            return Err(err.clone());
        }
        if self.cancel_result {
            return Ok(OperationResult {
                operation: request.operation.clone(),
                status: OperationStatus::Cancelled,
                output: None,
                revision: None,
                error: None,
                evidence: Vec::new(),
                measurements: Vec::new(),
            });
        }
        if let Some(err) = &self.fail_with {
            return Ok(OperationResult {
                operation: request.operation.clone(),
                status: OperationStatus::Failed,
                output: None,
                revision: None,
                error: Some(err.clone()),
                evidence: Vec::new(),
                measurements: Vec::new(),
            });
        }
        Ok(OperationResult {
            operation: request.operation.clone(),
            status: OperationStatus::Succeeded,
            output: Some(json!({"created": true})),
            revision: self.next_revision.clone(),
            error: None,
            evidence: Vec::new(),
            measurements: Vec::new(),
        })
    }

    fn inspect(&mut self, _context: &ExecutionContext) -> Result<InspectionReport, ContractError> {
        if self.inspect_fails {
            return Err(ContractError::backend_failure("stub", "inspection failed"));
        }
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
// R002 — transition table enforcement in the engine
// ---------------------------------------------------------------------------

#[test]
fn illegal_transitions_are_rejected_and_state_preserved() {
    let (_tmp, store) = test_project("illegal-transition");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-illegal"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    assert_eq!(engine.current_state(), RunState::Prepared);

    // prepared -> completed is not an edge.
    let err = engine.transition(RunState::Completed).unwrap_err();
    assert!(
        matches!(err, ContractError::InvalidField { ref field, .. } if field == "state"),
        "unexpected error: {err:?}"
    );
    assert_eq!(engine.current_state(), RunState::Prepared);

    // A legal edge still works afterwards.
    engine.transition(RunState::Planning).unwrap();
    assert_eq!(engine.current_state(), RunState::Planning);
}

#[test]
fn terminal_runs_reject_further_transitions_and_execution() {
    let (_tmp, store) = test_project("terminal");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-terminal"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    engine.transition(RunState::Planning).unwrap();
    engine.transition(RunState::Executing).unwrap();
    engine.transition(RunState::Inspecting).unwrap();
    engine.transition(RunState::Evaluating).unwrap();
    engine.transition(RunState::Completed).unwrap();

    // Terminal state sticks: no outgoing transitions, no execution.
    let err = engine.transition(RunState::Planning).unwrap_err();
    assert!(matches!(err, ContractError::InvalidField { .. }));
    let err = engine
        .run_pending(&standard_registry(), &mut StubAdapter::new())
        .unwrap_err();
    assert!(matches!(err, ContractError::InvalidField { .. }));
}

// ---------------------------------------------------------------------------
// R003 — happy path, persistence, stale revisions
// ---------------------------------------------------------------------------

#[test]
fn happy_path_completes_run_and_persists_events() {
    let (tmp, store) = test_project("happy");
    let root = tmp.path().join("project");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-happy"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();

    // The run starts on its base revision (DESIGN.md 11.3).
    assert_eq!(
        engine.state().current_revision.as_ref(),
        Some(&revision_id("rev-000001"))
    );

    engine
        .schedule(cylinder("act-1", Some("rev-000001")))
        .unwrap();

    let mut adapter = StubAdapter::new();
    adapter.next_revision = Some(revision_id("rev-000002"));
    let outcome = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap();

    assert_eq!(outcome.state, RunState::Completed);
    assert_eq!(outcome.actions_executed, 1);
    assert_eq!(adapter.executed, 1);

    // Event log: one JSON object per line, contiguous seqs, action ids present.
    let events = store.run_events(&run_id("run-happy")).unwrap();
    assert_eq!(events.len() as u64, outcome.last_event_seq);
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.seq, index as u64 + 1, "events must be contiguous");
        assert_eq!(event.run_id, run_id("run-happy"));
    }
    let kinds: Vec<&str> = events
        .iter()
        .map(|event| match &event.kind {
            RunEventKind::StateChanged { .. } => "state_changed",
            RunEventKind::ActionStarted { .. } => "action_started",
            RunEventKind::ActionFinished { .. } => "action_finished",
            RunEventKind::Finding { .. } => "finding",
            RunEventKind::BudgetUsed { .. } => "budget_used",
            RunEventKind::UserDecisionRequested { .. } => "user_decision_requested",
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "state_changed", // prepared -> planning
            "state_changed", // planning -> executing
            "action_started",
            "action_finished",
            "state_changed", // executing -> inspecting
            "finding",
            "state_changed", // inspecting -> evaluating
            "state_changed", // evaluating -> completed
        ]
    );

    // The raw file is JSONL: one parseable event per line.
    let text =
        fs::read_to_string(root.join("runs").join("run-happy").join("events.jsonl")).unwrap();
    let lines: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(lines.len(), events.len());
    for (index, line) in lines.iter().enumerate() {
        let event: RunEvent = serde_json::from_str(line).unwrap();
        assert_eq!(event.seq, index as u64 + 1);
    }

    // State cache chains the revision and matches the engine.
    let state = store.load_run_state(&run_id("run-happy")).unwrap();
    assert_eq!(state.state, RunState::Completed);
    assert_eq!(state.actions_executed, 1);
    assert_eq!(
        state.current_revision.as_ref(),
        Some(&revision_id("rev-000002"))
    );
    assert_eq!(state.last_event_seq, events.len() as u64);

    // The whole project stays valid.
    store.validate().unwrap();
}

#[test]
fn run_reopens_after_engine_drop() {
    let (tmp, store) = test_project("reopen");
    let root = tmp.path().join("project");
    {
        let mut engine = RunEngine::create(
            &store,
            run_id("run-reopen"),
            revision_id("rev-000001"),
            RunBudget::new().with_max_actions(4),
        )
        .unwrap();
        engine
            .schedule(cylinder("act-1", Some("rev-000001")))
            .unwrap();
        let mut adapter = StubAdapter::new();
        adapter.next_revision = Some(revision_id("rev-000002"));
        engine
            .run_pending(&standard_registry(), &mut adapter)
            .unwrap();
    }

    // Reopen the project and load the run: persisted state is authoritative.
    let store = ProjectStore::open(&root).unwrap();
    let engine = RunEngine::load(&store, &run_id("run-reopen")).unwrap();
    assert_eq!(engine.current_state(), RunState::Completed);
    assert_eq!(engine.state().budget.max_actions, Some(4));
    assert_eq!(engine.pending_count(), 0);
    assert_eq!(
        engine.state().current_revision.as_ref(),
        Some(&revision_id("rev-000002"))
    );

    // Loading an unknown run is a structured error (mapped storage NotFound).
    match RunEngine::load(&store, &run_id("run-missing")) {
        Err(err) => assert_eq!(err.category(), ErrorCategory::InternalFault),
        Ok(_) => panic!("loading an unknown run must fail"),
    }
}

#[test]
fn stale_revision_is_rejected_before_execution() {
    let (_tmp, store) = test_project("stale");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-stale"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    // The action expects a revision the run never accepted.
    engine
        .schedule(cylinder("act-1", Some("rev-999999")))
        .unwrap();

    let mut adapter = StubAdapter::new();
    let err = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap_err();
    assert!(
        matches!(err, ContractError::InvalidField { ref field, .. } if field == "expected_revision"),
        "unexpected error: {err:?}"
    );
    // The action was never executed and the run failed.
    assert_eq!(adapter.executed, 0);
    assert_eq!(engine.current_state(), RunState::Failed);

    // The rejection is recorded in the event stream.
    let events = store.run_events(&run_id("run-stale")).unwrap();
    let finished = events.iter().find_map(|event| match &event.kind {
        RunEventKind::ActionFinished {
            action_id,
            status,
            error,
        } => Some((action_id.clone(), *status, error.clone())),
        _ => None,
    });
    let (id, status, error) = finished.expect("action_finished event recorded");
    assert_eq!(id, action_id("act-1"));
    assert_eq!(status, OperationStatus::Failed);
    assert!(matches!(error, Some(e) if e.category() == ErrorCategory::InvalidInput));
}

#[test]
fn duplicate_action_ids_are_rejected() {
    let (_tmp, store) = test_project("dup-action");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-dup"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    engine.schedule(cylinder("act-1", None)).unwrap();
    let err = engine.schedule(cylinder("act-1", None)).unwrap_err();
    assert!(
        matches!(err, ContractError::InvalidField { ref field, .. } if field == "action_id"),
        "unexpected error: {err:?}"
    );
    assert_eq!(engine.pending_count(), 1);
}

// ---------------------------------------------------------------------------
// R004 — budgets and cancellation hooks
// ---------------------------------------------------------------------------

#[test]
fn action_budget_exhaustion_ends_run_incomplete() {
    let (_tmp, store) = test_project("action-budget");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-budget"),
        revision_id("rev-000001"),
        RunBudget::new().with_max_actions(1),
    )
    .unwrap();
    engine.schedule(cylinder("act-1", None)).unwrap();
    engine.schedule(cylinder("act-2", None)).unwrap();

    let mut adapter = StubAdapter::new();
    adapter.next_revision = Some(revision_id("rev-000002"));
    let outcome = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap();

    assert_eq!(outcome.state, RunState::Incomplete);
    assert_eq!(outcome.actions_executed, 1);
    assert_eq!(adapter.executed, 1);

    // The stop is explained by a budget_used event immediately before the
    // terminal state change.
    let events = store.run_events(&run_id("run-budget")).unwrap();
    match &events[events.len() - 2].kind {
        RunEventKind::BudgetUsed { resource, used } => {
            assert_eq!(resource, "actions");
            assert_eq!(*used, 1);
        }
        other => panic!("expected a budget_used event, got {other:?}"),
    }
    assert!(matches!(
        &events[events.len() - 1].kind,
        RunEventKind::StateChanged { .. }
    ));
    store.validate().unwrap();
}

#[test]
fn runtime_budget_exhaustion_ends_run_incomplete() {
    let (_tmp, store) = test_project("runtime-budget");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-time"),
        revision_id("rev-000001"),
        // A zero-second runtime budget is exhausted immediately.
        RunBudget::new().with_max_runtime_secs(0),
    )
    .unwrap();
    engine.schedule(cylinder("act-1", None)).unwrap();

    let mut adapter = StubAdapter::new();
    let outcome = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap();

    assert_eq!(outcome.state, RunState::Incomplete);
    assert_eq!(outcome.actions_executed, 0);
    assert_eq!(adapter.executed, 0);

    let events = store.run_events(&run_id("run-time")).unwrap();
    match &events[events.len() - 2].kind {
        RunEventKind::BudgetUsed { resource, .. } => assert_eq!(resource, "runtime"),
        other => panic!("expected a budget_used event, got {other:?}"),
    }
}

#[test]
fn cancel_before_start_transitions_to_cancelled() {
    let (_tmp, store) = test_project("cancel-early");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-cancel-early"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    // The cancellation hook is a &self method usable before execution.
    engine.cancel();
    let outcome = engine
        .run_pending(&standard_registry(), &mut StubAdapter::new())
        .unwrap();
    assert_eq!(outcome.state, RunState::Cancelled);

    // Entering cancelled writes the durable marker.
    assert!(
        store
            .run_cancellation_requested(&run_id("run-cancel-early"))
            .unwrap()
    );
}

#[test]
fn cancel_mid_run_via_token_hook() {
    let (_tmp, store) = test_project("cancel-mid");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-cancel-mid"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    engine.schedule(cylinder("act-1", None)).unwrap();
    engine.schedule(cylinder("act-2", None)).unwrap();

    let mut adapter = StubAdapter::new();
    // The adapter cancels the engine's token while executing the first action.
    adapter.cancel_during_execute = Some(engine.cancellation_token());
    adapter.next_revision = Some(revision_id("rev-000002"));
    let outcome = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap();

    assert_eq!(outcome.state, RunState::Cancelled);
    // The first action completed; the second was never started.
    assert_eq!(outcome.actions_executed, 1);
    assert_eq!(adapter.executed, 1);
}

#[test]
fn cancelled_operation_result_stops_run() {
    let (_tmp, store) = test_project("cancel-result");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-cancel-result"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    engine.schedule(cylinder("act-1", None)).unwrap();

    let mut adapter = StubAdapter::new();
    adapter.cancel_result = true;
    let outcome = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap();
    assert_eq!(outcome.state, RunState::Cancelled);
}

#[test]
fn cancellation_error_rejection_stops_run() {
    let (_tmp, store) = test_project("cancel-err");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-cancel-err"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    engine.schedule(cylinder("act-1", None)).unwrap();

    let mut adapter = StubAdapter::new();
    adapter.reject_with = Some(ContractError::cancelled("cancelled before execution"));
    let outcome = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap();
    assert_eq!(outcome.state, RunState::Cancelled);

    // The action_finished event records cancellation without an error.
    let events = store.run_events(&run_id("run-cancel-err")).unwrap();
    let finished = events.iter().find_map(|event| match &event.kind {
        RunEventKind::ActionFinished { status, error, .. } => Some((*status, error.clone())),
        _ => None,
    });
    assert_eq!(finished, Some((OperationStatus::Cancelled, None)));
}

#[test]
fn durable_cancellation_marker_observed_on_load() {
    let (_tmp, store) = test_project("cancel-marker");
    let engine = RunEngine::create(
        &store,
        run_id("run-marker"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    drop(engine);

    // An external process requests cancellation (idempotent).
    store
        .request_run_cancellation(&run_id("run-marker"))
        .unwrap();
    store
        .request_run_cancellation(&run_id("run-marker"))
        .unwrap();
    assert!(
        store
            .run_cancellation_requested(&run_id("run-marker"))
            .unwrap()
    );

    // A newly loaded engine honors the durable marker at its first check.
    let mut engine = RunEngine::load(&store, &run_id("run-marker")).unwrap();
    let outcome = engine
        .run_pending(&standard_registry(), &mut StubAdapter::new())
        .unwrap();
    assert_eq!(outcome.state, RunState::Cancelled);
}

// ---------------------------------------------------------------------------
// Failure paths
// ---------------------------------------------------------------------------

#[test]
fn failed_operation_fails_run_with_persisted_error() {
    let (_tmp, store) = test_project("op-fail");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-opfail"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    engine.schedule(cylinder("act-1", None)).unwrap();

    let mut adapter = StubAdapter::new();
    adapter.fail_with = Some(ContractError::backend_failure(
        "stub",
        "mesh boolean produced an empty result",
    ));
    let err = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap_err();
    assert_eq!(err.category(), ErrorCategory::BackendFailure);
    assert_eq!(engine.current_state(), RunState::Failed);

    let events = store.run_events(&run_id("run-opfail")).unwrap();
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
fn unsupported_operation_fails_before_execution() {
    let (_tmp, store) = test_project("unsupported");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-unsupported"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    // The stub only supports mesh.create_cylinder.
    engine
        .schedule(
            PlannedAction::try_new(
                action_id("act-1"),
                OperationName::new("view.render").unwrap(),
                None,
                json!({"view": "front", "width_px": 64, "height_px": 64}),
                None,
            )
            .unwrap(),
        )
        .unwrap();

    let mut adapter = StubAdapter::limited();
    let err = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap_err();
    assert_eq!(err.category(), ErrorCategory::MissingCapability);
    assert_eq!(adapter.executed, 0);
    assert_eq!(engine.current_state(), RunState::Failed);
}

#[test]
fn inspection_failure_fails_run() {
    let (_tmp, store) = test_project("inspect-fail");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-inspect"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    engine.schedule(cylinder("act-1", None)).unwrap();

    let mut adapter = StubAdapter::new();
    adapter.inspect_fails = true;
    let err = engine
        .run_pending(&standard_registry(), &mut adapter)
        .unwrap_err();
    assert_eq!(err.category(), ErrorCategory::BackendFailure);
    assert_eq!(engine.current_state(), RunState::Failed);
}

// ---------------------------------------------------------------------------
// Storage-level run persistence invariants
// ---------------------------------------------------------------------------

#[test]
fn validate_catches_state_ahead_of_event_log() {
    let (_tmp, store) = test_project("validate-runs");
    let record = RunRecord::try_new(
        run_id("run-corrupt"),
        project_id(),
        revision_id("rev-000001"),
    )
    .unwrap();
    store.save_run(&record).unwrap();

    // A state cache claiming more events than the log holds is invalid.
    let mut state = RunStateRecord::try_new(run_id("run-corrupt"), RunBudget::new()).unwrap();
    state.last_event_seq = 5;
    store.save_run_state(&record, &state).unwrap();
    let err = store.validate().unwrap_err();
    assert!(
        matches!(err, StorageError::InvalidContract { .. }),
        "unexpected error: {err:?}"
    );
    assert_eq!(err.category(), ErrorCategory::InvalidInput);

    // One event behind stays valid (crash window between append and state
    // write; LM-005 documents this without crash recovery).
    let event = RunEvent::try_new(
        run_id("run-corrupt"),
        1,
        RunEventKind::Finding {
            action_id: None,
            message: "manual finding".to_owned(),
        },
    )
    .unwrap();
    store
        .append_run_events(&run_id("run-corrupt"), &[event])
        .unwrap();
    state.last_event_seq = 0;
    store.save_run_state(&record, &state).unwrap();
    store.validate().unwrap();
}

#[test]
fn append_run_events_enforces_sequence_and_ownership() {
    let (_tmp, store) = test_project("append-integrity");
    let record = RunRecord::try_new(
        run_id("run-append"),
        project_id(),
        revision_id("rev-000001"),
    )
    .unwrap();
    store.save_run(&record).unwrap();

    let finding = |run: RunId, seq: u64| {
        RunEvent::try_new(
            run,
            seq,
            RunEventKind::Finding {
                action_id: None,
                message: format!("finding {seq}"),
            },
        )
        .unwrap()
    };

    // A gap at the start is rejected.
    let err = store
        .append_run_events(&run_id("run-append"), &[finding(run_id("run-append"), 2)])
        .unwrap_err();
    assert!(matches!(err, StorageError::InvalidContract { .. }));

    // A foreign run's event is rejected.
    let err = store
        .append_run_events(&run_id("run-append"), &[finding(run_id("run-other"), 1)])
        .unwrap_err();
    assert!(matches!(err, StorageError::InvalidContract { .. }));

    // The contiguous event is accepted.
    store
        .append_run_events(&run_id("run-append"), &[finding(run_id("run-append"), 1)])
        .unwrap();
    // Re-appending the same sequence number is rejected.
    let err = store
        .append_run_events(&run_id("run-append"), &[finding(run_id("run-append"), 1)])
        .unwrap_err();
    assert!(matches!(err, StorageError::InvalidContract { .. }));
    assert_eq!(store.run_events(&run_id("run-append")).unwrap().len(), 1);
}

#[test]
fn unsafe_run_ids_are_rejected_by_storage() {
    let (_tmp, store) = test_project("unsafe-run-id");
    // Token rules allow '/' and '..', so storage applies stem checks.
    let evil = run_id("run/../evil");
    let record = RunRecord::try_new(evil.clone(), project_id(), revision_id("rev-000001")).unwrap();
    let err = store.save_run(&record).unwrap_err();
    assert!(matches!(err, StorageError::PathEscape { .. }));
    assert_eq!(err.category(), ErrorCategory::InvalidInput);

    assert!(matches!(
        store.load_run_record(&evil),
        Err(StorageError::PathEscape { .. })
    ));
    let event = RunEvent::try_new(
        evil.clone(),
        1,
        RunEventKind::Finding {
            action_id: None,
            message: "should never persist".to_owned(),
        },
    )
    .unwrap();
    assert!(matches!(
        store.append_run_events(&evil, &[event]),
        Err(StorageError::PathEscape { .. })
    ));
    assert!(matches!(
        store.request_run_cancellation(&evil),
        Err(StorageError::PathEscape { .. })
    ));
}

#[test]
fn foreign_run_records_are_rejected() {
    let (_tmp, store) = test_project("foreign-run");
    let other = ProjectId::new("other-project").unwrap();
    let record =
        RunRecord::try_new(run_id("run-foreign"), other, revision_id("rev-000001")).unwrap();
    let err = store.save_run(&record).unwrap_err();
    assert!(matches!(err, StorageError::InvalidContract { .. }));
}

#[test]
fn runs_listing_is_sorted_and_skips_foreign_entries() {
    let (_tmp, store) = test_project("runs-list");
    for id in ["run-b", "run-a"] {
        let record =
            RunRecord::try_new(run_id(id), project_id(), revision_id("rev-000001")).unwrap();
        store.save_run(&record).unwrap();
    }
    // A directory without a run record is not a run.
    fs::create_dir_all(store.root().join("runs").join("run-loose")).unwrap();

    let runs = store.runs().unwrap();
    assert_eq!(runs, vec![run_id("run-a"), run_id("run-b")]);
}

#[test]
fn record_event_persists_without_changing_state() {
    let (_tmp, store) = test_project("record-event");
    let mut engine = RunEngine::create(
        &store,
        run_id("run-event"),
        revision_id("rev-000001"),
        RunBudget::new(),
    )
    .unwrap();
    let before = engine.current_state();
    let event = engine
        .record_event(RunEventKind::UserDecisionRequested {
            prompt: "Proceed with the correction cycle?".to_owned(),
        })
        .unwrap();
    assert_eq!(event.seq, 1);
    assert_eq!(engine.current_state(), before);

    let persisted = store.run_events(&run_id("run-event")).unwrap();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].kind, event.kind);
}
