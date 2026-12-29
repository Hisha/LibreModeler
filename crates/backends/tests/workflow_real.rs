//! LM-010 real-Blender workflow acceptance tests (assignment.md acceptance
//! criteria + DESIGN.md M1 exit evidence):
//!
//! - an end-to-end run against the actual Blender runtime **creates, saves,
//!   reopens, measures and renders** a reproducible original fixture;
//! - every reference in the run report **resolves** (native file and the
//!   seven inspection images exist under the project root and their
//!   recorded SHA-256 digests match the files on disk);
//! - the **accepted revision hash** in the report matches the materialized
//!   native file and the persisted revision record;
//! - a **failed check preserves the previous accepted revision**: after an
//!   accepted cube run, a rejected (non-finite) run adds no revision, leaves
//!   the accepted native file byte-identical and finishes the run `failed`
//!   with `current_revision` unchanged;
//! - a **missing Blender** is reported clearly (structured invalid-input
//!   error) and leaves no partial run or revision behind;
//! - the persisted run (record, state, events) is readable through the store
//!   primitives and the whole project validates.
//!
//! Like the LM-006/LM-007/LM-008 real tests, the Blender-dependent tests
//! skip loudly when no Blender executable is available; a skip counts as
//! *not run* for assignment evidence purposes. The missing-Blender test does
//! not need Blender and always runs.

use std::path::{Path, PathBuf};
use std::time::Instant;

use libremodeler_backends::BlenderConfig;
use libremodeler_backends::workflow::{WorkflowConfig, WorkflowFixture, WorkflowOutcomeKind, run};
use libremodeler_core::checks::{CheckKind, CheckResult, CheckStatus};
use libremodeler_core::error::ErrorCategory;
use libremodeler_core::id::{ProjectId, RevisionId, RunId};
use libremodeler_core::run::RunState;
use libremodeler_core::storage::{ProjectStore, hash_file};

/// Small inspection renders keep the real test fast while still exercising
/// the full LM-009 render rig (the LM-009 real tests used these constants).
const WIDTH_PX: u32 = 96;
const HEIGHT_PX: u32 = 72;

/// The seven inspection views the workflow renders for an accepted revision.
const VIEW_TOKENS: [&str; 7] = [
    "front",
    "back",
    "left",
    "right",
    "top",
    "bottom",
    "perspective",
];

/// A uniquely named temporary directory removed on drop.
struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("lm010-workflow-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create test directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Resolves the real Blender executable or skips the test loudly.
fn resolve_or_skip() -> Option<PathBuf> {
    match BlenderConfig::new().resolve_executable() {
        Ok(executable) => Some(executable),
        Err(error) => {
            eprintln!(
                "LM-010 SKIP: no Blender executable available on this machine \
                 ({error}); the real-Blender workflow tests did NOT run."
            );
            None
        }
    }
}

/// Initializes a project under `dir/project` and returns its store.
fn init_project(dir: &TestDir) -> ProjectStore {
    let root = dir.path().join("project");
    ProjectStore::init(
        root,
        ProjectId::new("lm010-workflow").expect("valid id"),
        "LM-010 workflow",
    )
    .expect("project initializes")
}

/// The workflow config for a real-Blender run: explicit executable, small
/// renders, the given fixture.
fn config(store: &ProjectStore, executable: &Path, fixture: WorkflowFixture) -> WorkflowConfig {
    WorkflowConfig::new(store.root())
        .with_blender(executable)
        .with_fixture(fixture)
        .with_render_size(WIDTH_PX, HEIGHT_PX)
}

/// Finds one check result by kind in a report's check list.
fn check(
    report: &libremodeler_backends::workflow::WorkflowReport,
    kind: CheckKind,
) -> &CheckResult {
    report
        .checks
        .iter()
        .find(|result| result.kind == kind)
        .unwrap_or_else(|| panic!("report has no '{}' check", kind.as_str()))
}

/// Asserts every report reference resolves: the file exists under the
/// project root and its on-disk SHA-256 matches the recorded digest.
fn assert_references_resolve(
    store: &ProjectStore,
    report: &libremodeler_backends::workflow::WorkflowReport,
) {
    let revision = report
        .revision
        .as_ref()
        .expect("accepted run has a revision");

    // Native file: exists, and both recorded hashes agree with the disk.
    let native_path = store.root().join(&revision.native_file);
    assert!(
        native_path.is_file(),
        "native file missing: {}",
        native_path.display()
    );
    let native_hash = hash_file(&native_path).expect("native file hashes");
    assert_eq!(
        native_hash, revision.revision_hash,
        "native file hash != revision hash"
    );
    assert_eq!(
        native_hash, revision.native_file_sha256,
        "native file hash != recorded sha256"
    );
    // The store's artifact resolver agrees too (reference resolution).
    assert_eq!(
        store
            .hash_artifact(&revision.native_file)
            .expect("store resolves native"),
        revision.revision_hash
    );

    // Seven inspection images, each resolving to its recorded digest.
    assert_eq!(
        revision.renders.len(),
        VIEW_TOKENS.len(),
        "expected seven renders"
    );
    for (render, token) in revision.renders.iter().zip(VIEW_TOKENS) {
        assert_eq!(render.view, token, "render order/tokens");
        let image_path = store.root().join(&render.path);
        assert!(
            image_path.is_file(),
            "render image missing: {}",
            image_path.display()
        );
        let image_hash = hash_file(&image_path).expect("render hashes");
        assert_eq!(image_hash, render.sha256, "{} render hash mismatch", token);
        assert_eq!(
            store
                .hash_artifact(&render.path)
                .expect("store resolves render"),
            render.sha256,
            "store digest mismatch for {token}"
        );
        assert_eq!(render.width_px, WIDTH_PX);
        assert_eq!(render.height_px, HEIGHT_PX);
    }
}

/// Asserts the persisted run is readable and consistent with the report.
fn assert_run_persisted(store: &ProjectStore, run_id: &str, expected_state: RunState) {
    let run_id = RunId::new(run_id).expect("valid run id");
    let record = store.load_run_record(&run_id).expect("run record loads");
    let state = store.load_run_state(&run_id).expect("run state loads");
    let events = store.run_events(&run_id).expect("run events load");

    assert_eq!(state.state, expected_state, "persisted run state");
    assert_eq!(record.run_id, run_id, "the loaded record is for this run");
    assert!(!events.is_empty(), "run has persisted events");
    // Event sequence is contiguous from 1 and matches the state cache.
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.seq, index as u64 + 1, "event seq must be contiguous");
    }
    assert_eq!(
        state.last_event_seq,
        events.len() as u64,
        "last_event_seq must not outrun the event log"
    );
    // A completed run records the accepted revision (the failed-run case is
    // checked by the caller against the previous accepted revision).
    if expected_state == RunState::Completed {
        assert!(
            state.current_revision.is_some(),
            "completed run records a revision"
        );
    }
}

// ---------------------------------------------------------------------------
// End-to-end: create → save → reopen → measure → render → report
// ---------------------------------------------------------------------------

#[test]
fn real_blender_workflow_end_to_end() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let dir = TestDir::new("end-to-end");
    let store = init_project(&dir);
    let config = config(&store, &executable, WorkflowFixture::Cube);

    let started = Instant::now();
    let report = run(&config).expect("the workflow accepts a unit cube");

    // -- outcome and identifiers --------------------------------------------
    assert_eq!(report.outcome, WorkflowOutcomeKind::Accepted);
    assert_eq!(report.run_id, "run-000001");
    assert_eq!(report.project_id, "lm010-workflow");
    let revision = report
        .revision
        .as_ref()
        .expect("accepted run produces a revision");
    assert_eq!(revision.revision_id, "rev-000001");
    assert_eq!(
        revision.parent_revision, None,
        "the first revision has no parent"
    );
    assert!(report.previous_accepted_revision.is_none());
    assert!(
        report.blocking_reasons.is_empty(),
        "an accepted run has no blocking reasons"
    );

    // -- reopen evidence ------------------------------------------------------
    assert!(
        report.scene_reopened,
        "mesh.inspect must reopen the saved scene from disk"
    );

    // -- measurements (a unit cube: 8/12/6, bounds ±0.5 m, all finite) ------
    let measurements = &report.measurements;
    assert_eq!(
        (
            measurements.vertex_count,
            measurements.edge_count,
            measurements.face_count
        ),
        (8, 12, 6)
    );
    assert_eq!(measurements.nonfinite_coordinate_count, 0);
    assert_eq!(measurements.boundary_edge_count, 0);
    assert_eq!(measurements.nonmanifold_edge_count, 0);
    assert_eq!(measurements.connected_component_count, 1);
    assert!(measurements.is_closed());
    let (min, max) = (
        measurements.bounds_min_m.expect("finite bounds"),
        measurements.bounds_max_m.expect("finite bounds"),
    );
    for (got, want) in min.iter().zip([-0.5, -0.5, -0.5]) {
        assert!(
            (got - want).abs() <= 1e-6,
            "bounds_min_m: expected {want}, got {got}"
        );
    }
    for (got, want) in max.iter().zip([0.5, 0.5, 0.5]) {
        assert!(
            (got - want).abs() <= 1e-6,
            "bounds_max_m: expected {want}, got {got}"
        );
    }
    let extents = measurements.dimensions_m().expect("finite dimensions");
    for (got, want) in extents.iter().zip([1.0, 1.0, 1.0]) {
        assert!(
            (got - want).abs() <= 1e-6,
            "dimensions: expected {want}, got {got}"
        );
    }

    // -- check results -------------------------------------------------------
    for kind in [
        CheckKind::Bounds,
        CheckKind::Dimensions,
        CheckKind::FiniteCoordinates,
        CheckKind::Manifold,
    ] {
        assert_eq!(
            check(&report, kind).status,
            CheckStatus::Pass,
            "{kind:?} must pass"
        );
    }
    let self_intersection = check(&report, CheckKind::SelfIntersection);
    assert_eq!(self_intersection.status, CheckStatus::Skipped);
    assert!(
        self_intersection
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("capability gap")),
        "the skip must name the declared capability gap"
    );
    // The skipped check is recorded as a warning (non-blocking).
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("self_intersection")),
        "warnings must record the skipped check: {:?}",
        report.warnings
    );

    // -- versions -------------------------------------------------------------
    assert_eq!(report.versions.contract, 1);
    assert_eq!(report.versions.bridge_protocol, 1);
    assert!(
        !report.versions.blender.raw.is_empty(),
        "Blender version probed"
    );
    assert_eq!(revision.backend_version, report.versions.blender.raw);
    assert!(!report.versions.app.is_empty());

    // -- references resolve and the accepted revision hash matches -----------
    assert_references_resolve(&store, &report);

    // -- the revision record on disk carries the same artifacts --------------
    let revisions = store.revisions().expect("revisions load");
    assert_eq!(revisions.len(), 1, "exactly one revision was accepted");
    let persisted = &revisions[0];
    assert_eq!(
        persisted.revision_id,
        RevisionId::new("rev-000001").unwrap()
    );
    assert_eq!(persisted.parent_revision, None);
    assert_eq!(
        persisted.artifacts.len(),
        1 + VIEW_TOKENS.len(),
        "native + seven renders"
    );
    let native_artifact = persisted
        .artifacts
        .iter()
        .find(|artifact| artifact.kind == "native")
        .expect("native artifact");
    assert_eq!(
        native_artifact.sha256.as_deref(),
        Some(revision.revision_hash.as_str()),
        "persisted native artifact hash must equal the report's revision hash"
    );

    // -- the run is persisted and readable ------------------------------------
    assert_run_persisted(&store, &report.run_id, RunState::Completed);
    let state = store
        .load_run_state(&RunId::new(&report.run_id).unwrap())
        .unwrap();
    assert_eq!(
        state
            .current_revision
            .as_ref()
            .map(|revision| revision.as_str()),
        Some("rev-000001")
    );
    // Bridge jobs: create + inspect + seven renders.
    assert_eq!(state.actions_executed, 9);

    // -- the report is persisted on disk and parses back ----------------------
    let report_path = store
        .root()
        .join("runs")
        .join(&report.run_id)
        .join("report.json");
    assert!(report_path.is_file(), "report.json was written");
    let bytes = std::fs::read(&report_path).expect("read report");
    // The persisted document must be byte-identical to the serialization of
    // the returned report: the workflow writes `to_vec_pretty(&report)` of
    // the exact object it hands back, and serde_json serialization is
    // deterministic. A parse-and-compare round trip is deliberately *not*
    // used for full equality: serde_json 1.0.x's float parser is not
    // correctly rounded and reads some near-zero inspection-camera
    // coordinates back one ULP off (e.g. 3.3457972765971673e-16 parses to
    // 3.345797276597167e-16), which is a serializer limitation, not a report
    // defect. Byte comparison asserts the real invariant — the report on disk
    // is exactly the returned report — without depending on that.
    let expected = serde_json::to_vec_pretty(&report).expect("report serializes");
    assert_eq!(
        bytes, expected,
        "persisted report.json must be byte-identical to the returned report"
    );
    // The persisted document also parses back as a WorkflowReport (validity).
    let parsed: libremodeler_backends::workflow::WorkflowReport =
        serde_json::from_slice(&bytes).expect("report.json parses as a workflow report");
    assert_eq!(parsed.outcome, report.outcome);
    assert_eq!(parsed.run_id, report.run_id);

    // -- the whole project validates ------------------------------------------
    store
        .validate()
        .expect("the project validates after an accepted run");

    eprintln!(
        "LM-010 real-Blender end-to-end workflow finished in {:.1}s",
        started.elapsed().as_secs_f64()
    );
}

// ---------------------------------------------------------------------------
// Failed check preserves the previous accepted revision
// ---------------------------------------------------------------------------

#[test]
fn failed_check_preserves_previous_accepted_revision() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let dir = TestDir::new("preserve");
    let store = init_project(&dir);

    // First run: an accepted cube. Record the accepted native hash.
    let accepted =
        run(&config(&store, &executable, WorkflowFixture::Cube)).expect("the cube run accepts");
    assert_eq!(accepted.outcome, WorkflowOutcomeKind::Accepted);
    let accepted_revision = accepted.revision.as_ref().expect("accepted revision");
    assert_eq!(accepted_revision.revision_id, "rev-000001");
    let native_path = store.root().join(&accepted_revision.native_file);
    let hash_before = hash_file(&native_path).expect("accepted native hashes");
    assert_eq!(hash_before, accepted_revision.revision_hash);

    // Second run: a non-finite cube fails the required checks and is rejected.
    let rejected = run(&config(&store, &executable, WorkflowFixture::NonfiniteCube))
        .expect("a rejected run still returns a report");
    assert_eq!(rejected.outcome, WorkflowOutcomeKind::Rejected);
    assert_eq!(rejected.run_id, "run-000002");
    assert_eq!(
        rejected.previous_accepted_revision.as_deref(),
        Some("rev-000001")
    );
    assert!(
        rejected.revision.is_none(),
        "a rejected run produces no revision"
    );
    assert!(
        !rejected.blocking_reasons.is_empty(),
        "rejection records blocking reasons"
    );

    // The accepted revision is preserved: still exactly one revision, and the
    // native file is byte-identical.
    let revisions = store.revisions().expect("revisions load");
    assert_eq!(revisions.len(), 1, "a rejected run must not add a revision");
    assert_eq!(revisions[0].revision_id.as_str(), "rev-000001");
    let hash_after = hash_file(&native_path).expect("accepted native still hashes");
    assert_eq!(
        hash_before, hash_after,
        "the accepted native file must be unchanged"
    );

    // The failed run is persisted `failed` with current_revision unchanged.
    assert_run_persisted(&store, &rejected.run_id, RunState::Failed);
    let state = store
        .load_run_state(&RunId::new(&rejected.run_id).unwrap())
        .unwrap();
    assert_eq!(
        state
            .current_revision
            .as_ref()
            .map(|revision| revision.as_str()),
        Some("rev-000001"),
        "a rejected run leaves current_revision at the previous accepted revision"
    );
    // Bridge jobs on the rejected path: create + inspect (no renders).
    assert_eq!(state.actions_executed, 2);

    // The rejected run's report is persisted with the rejected outcome.
    let report_path = store
        .root()
        .join("runs")
        .join(&rejected.run_id)
        .join("report.json");
    let bytes = std::fs::read(&report_path).expect("read rejected report");
    let parsed: libremodeler_backends::workflow::WorkflowReport =
        serde_json::from_slice(&bytes).expect("rejected report parses");
    assert_eq!(parsed.outcome, WorkflowOutcomeKind::Rejected);

    // The project still validates.
    store
        .validate()
        .expect("the project validates after a rejected run");
}

// ---------------------------------------------------------------------------
// Missing Blender: clear report, no partial state (no Blender needed)
// ---------------------------------------------------------------------------

#[test]
fn missing_blender_is_reported_without_partial_state() {
    let dir = TestDir::new("missing-blender");
    let store = init_project(&dir);
    let config = WorkflowConfig::new(store.root())
        .with_blender("/nonexistent/lm010-blender-executable")
        .with_render_size(WIDTH_PX, HEIGHT_PX);

    let error = run(&config).expect_err("a missing Blender executable must fail the run");
    assert_eq!(
        error.category(),
        ErrorCategory::InvalidInput,
        "a missing Blender is a clear invalid-input error"
    );
    let detail = error.to_string();
    assert!(
        detail.contains("executable"),
        "the error must name the executable field: {detail}"
    );
    assert!(
        detail.contains("does not exist"),
        "the error must say the path does not exist: {detail}"
    );

    // No partial run or revision is left behind.
    let revisions = store.revisions().expect("revisions load");
    assert!(
        revisions.is_empty(),
        "no revision may be created without Blender"
    );
    let runs = store.runs().expect("runs load");
    assert!(runs.is_empty(), "no run may be created without Blender");
    // The project still validates (nothing half-written).
    store
        .validate()
        .expect("the project validates after the failed resolution");
}
