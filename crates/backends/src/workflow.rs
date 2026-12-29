//! LM-010: the deterministic headless modeling workflow (DESIGN.md M1
//! vertical slice: "a repeatable headless model → inspect → save workflow").
//!
//! [`run`] connects the pieces delivered by LM-007…LM-009 into one
//! reproducible sequence for a single project revision:
//!
//! 1. resolve the Blender executable and probe its version (a missing
//!    Blender is reported clearly before any project state is touched —
//!    M1 exit evidence);
//! 2. open the project, take the exclusive project lock and read the
//!    previous accepted revision (the last record in `revisions/` file-name
//!    order);
//! 3. stage a fresh scene under a run-scoped working directory so a failed
//!    run never touches the previously accepted native file;
//! 4. **create + save** the fixture through a mutating staged operation;
//! 5. **measure** it with `mesh.inspect` — the bridge reloads the saved
//!    file from disk, so `scene_loaded` proves the scene was reopened;
//! 6. **evaluate** the check plan (bounds, dimensions with explicit units
//!    and the declared tolerance, finite coordinates, manifold;
//!    self-intersection is the declared capability gap and always skips);
//! 7. **promote** through the LM-008 gate:
//!    - accepted: materialize the native file under `revisions/<id>/`,
//!      render the seven inspection views (LM-009), save the revision
//!      record with artifact hashes, finish the run as `completed`;
//!    - rejected: copy nothing, render nothing, save no revision — the
//!      previous accepted revision is preserved unchanged and the run
//!      finishes as `failed` with the blocking reasons recorded.
//!
//! The run is persisted through the store's public primitives with the same
//! files and event sequencing the [`RunEngine`](libremodeler_core::run::RunEngine)
//! uses, so `run status` and `run cancel` read it unchanged. The engine is
//! deliberately not driven here: its action lifecycle chains
//! `current_revision` from registry-action results, which this staged-ops
//! workflow does not produce, and it offers no way to record the accepted
//! revision after the promotion gate.
//!
//! This is the deterministic baseline: **no AI provider is involved and no
//! autonomous visual acceptance is performed** (assignment scope boundary).
//! Renders are inspection evidence, not acceptance judgments.
//!
//! Progress is logged to stderr (bounded, one line per step); the structured
//! [`WorkflowReport`] is the return value and — for the CLI — the single
//! stdout JSON document (DESIGN.md 12.2).

use std::error::Error as StdError;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use libremodeler_core::backend::RenderView;
use libremodeler_core::checks::{
    CheckKind, CheckPlan, CheckResult, CheckSpec, CheckStatus, GeometryMeasurements,
    MeasurementOutcome, evaluate_plan,
};
use libremodeler_core::contracts::CONTRACT_VERSION;
use libremodeler_core::error::{ContractError, ErrorCategory};
use libremodeler_core::id::{ArtifactId, ObjectId, RevisionId, RunId};
use libremodeler_core::records::{ArtifactRecord, Revision, RunRecord};
use libremodeler_core::run::{RunBudget, RunEvent, RunEventKind, RunState, RunStateRecord};
use libremodeler_core::storage::{ProjectStore, REVISIONS_DIR, RUNS_DIR, StorageError, hash_file};

use crate::blender::{BRIDGE_PROTOCOL_VERSION, BlenderConfig, probe_version};
use crate::blender_ops::{
    FixtureKind, MAX_DIMENSION_PX, PromotionOutcome, RenderDevice, StagedScene,
    create_cube_request, create_fixture_request, create_fixture_result, create_result,
    inspect_request, inspect_result, render_view_token,
};

/// Declared check tolerance in meters — the same contract as the LM-007/
/// LM-008 real tests: Blender geometry is derived from float32 meshes, so
/// world-space bounds and extents are compared within 1e-6 metres.
pub const WORKFLOW_TOLERANCE_M: f64 = 1e-6;

/// Default fixture edge length (cube) / extent (plane) in meters.
pub const DEFAULT_FIXTURE_SIZE_M: f64 = 1.0;

/// Default inspection render width in pixels.
pub const DEFAULT_RENDER_WIDTH_PX: u32 = 256;

/// Default inspection render height in pixels.
pub const DEFAULT_RENDER_HEIGHT_PX: u32 = 192;

/// The object id the workflow builds its fixture under.
const FIXTURE_OBJECT_ID: &str = "fixture";

/// The staged scene file tag (`<work-dir>/scene.blend`).
const STAGED_SCENE_TAG: &str = "scene";

/// The native file name inside a revision directory.
const NATIVE_FILE_NAME: &str = "scene.blend";

/// The run report file name inside a run directory.
const REPORT_FILE_NAME: &str = "report.json";

/// The seven inspection views rendered for every accepted revision
/// (LM-009 established the fixed rig; the order here is the report order).
const INSPECTION_VIEWS: [RenderView; 7] = [
    RenderView::Front,
    RenderView::Back,
    RenderView::Left,
    RenderView::Right,
    RenderView::Top,
    RenderView::Bottom,
    RenderView::Perspective,
];

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// The fixture the workflow builds (DESIGN.md 10.4: reproducible original
/// fixtures, not imported assets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkflowFixture {
    /// A unit cube from the `mesh.create_cube` primitive — the default
    /// deterministic fixture (8 vertices / 12 edges / 6 faces, closed
    /// 2-manifold).
    #[default]
    Cube,
    /// A single open quad (`mesh.create_fixture`): exercises the failed-check
    /// path through the dimensions gate.
    OpenPlane,
    /// A cube with one NaN vertex coordinate: exercises the failed-check
    /// path through the finite-coordinates gate.
    NonfiniteCube,
}

impl WorkflowFixture {
    /// The CLI/report token for this fixture.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cube => "cube",
            Self::OpenPlane => "open_plane",
            Self::NonfiniteCube => "nonfinite_cube",
        }
    }

    /// The bridge fixture kind, or `None` for the cube primitive (which is
    /// a plain `mesh.create_cube` operation, not a `mesh.create_fixture`).
    fn fixture_kind(self) -> Option<FixtureKind> {
        match self {
            Self::Cube => None,
            Self::OpenPlane => Some(FixtureKind::OpenPlane),
            Self::NonfiniteCube => Some(FixtureKind::NonfiniteCube),
        }
    }
}

impl FromStr for WorkflowFixture {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "cube" => Ok(Self::Cube),
            "open_plane" => Ok(Self::OpenPlane),
            "nonfinite_cube" => Ok(Self::NonfiniteCube),
            other => Err(format!(
                "unknown fixture '{other}'; expected one of: cube, open_plane, \
                 nonfinite_cube"
            )),
        }
    }
}

/// Configuration for one [`run`] invocation.
#[derive(Debug, Clone)]
pub struct WorkflowConfig {
    /// Project root; must already be initialized (`project init`).
    pub project_root: PathBuf,
    /// Explicit Blender executable. `None` resolves through
    /// `LIBREMODELOR_BLENDER`, then `PATH` (M0 discovery order).
    pub blender_executable: Option<PathBuf>,
    /// The fixture to build (default: [`WorkflowFixture::Cube`]).
    pub fixture: WorkflowFixture,
    /// Fixture size in meters: the cube edge length, or the plane half-
    /// extent doubled (default: [`DEFAULT_FIXTURE_SIZE_M`]).
    pub size_m: f64,
    /// Inspection render width in pixels (1 … [`MAX_DIMENSION_PX`]).
    pub render_width_px: u32,
    /// Inspection render height in pixels (1 … [`MAX_DIMENSION_PX`]).
    pub render_height_px: u32,
    /// Render device (default: [`RenderDevice::Cpu`]).
    pub render_device: RenderDevice,
}

impl WorkflowConfig {
    /// A configuration for `project_root` with the deterministic defaults
    /// (cube fixture, 1.0 m, 256×192 renders, CPU device).
    #[must_use]
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            blender_executable: None,
            fixture: WorkflowFixture::default(),
            size_m: DEFAULT_FIXTURE_SIZE_M,
            render_width_px: DEFAULT_RENDER_WIDTH_PX,
            render_height_px: DEFAULT_RENDER_HEIGHT_PX,
            render_device: RenderDevice::Cpu,
        }
    }

    /// Sets the explicit Blender executable (consuming builder).
    #[must_use]
    pub fn with_blender(mut self, executable: impl Into<PathBuf>) -> Self {
        self.blender_executable = Some(executable.into());
        self
    }

    /// Sets the fixture (consuming builder).
    #[must_use]
    pub fn with_fixture(mut self, fixture: WorkflowFixture) -> Self {
        self.fixture = fixture;
        self
    }

    /// Sets the fixture size in meters (consuming builder).
    #[must_use]
    pub fn with_size(mut self, size_m: f64) -> Self {
        self.size_m = size_m;
        self
    }

    /// Sets the inspection render size in pixels (consuming builder).
    #[must_use]
    pub fn with_render_size(mut self, width_px: u32, height_px: u32) -> Self {
        self.render_width_px = width_px;
        self.render_height_px = height_px;
        self
    }

    /// Sets the render device (consuming builder).
    #[must_use]
    pub fn with_render_device(mut self, device: RenderDevice) -> Self {
        self.render_device = device;
        self
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// The errors a workflow run can fail with: contract violations (invalid
/// input, backend failures, integrity faults) and project-storage failures.
#[derive(Debug)]
pub enum WorkflowError {
    /// A contract violation, including a missing/unusable Blender
    /// executable and bridge failures.
    Contract(ContractError),
    /// A project-storage failure (missing project, lock held, IO, ...).
    Storage(StorageError),
}

impl WorkflowError {
    /// The structured error category (DESIGN.md 11.4), for CLI envelopes.
    #[must_use]
    pub fn category(&self) -> ErrorCategory {
        match self {
            Self::Contract(error) => error.category(),
            Self::Storage(error) => error.category(),
        }
    }
}

impl fmt::Display for WorkflowError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Contract(error) => write!(formatter, "{error}"),
            Self::Storage(error) => write!(formatter, "{error}"),
        }
    }
}

impl StdError for WorkflowError {}

impl From<ContractError> for WorkflowError {
    fn from(error: ContractError) -> Self {
        Self::Contract(error)
    }
}

impl From<StorageError> for WorkflowError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

fn internal_fault(detail: impl Into<String>) -> WorkflowError {
    WorkflowError::Contract(ContractError::internal_fault(detail))
}

fn io_error(path: impl Into<PathBuf>, error: std::io::Error) -> WorkflowError {
    WorkflowError::Storage(StorageError::Io {
        path: path.into(),
        detail: error.to_string(),
    })
}

// ---------------------------------------------------------------------------
// Report documents
// ---------------------------------------------------------------------------

/// The workflow outcome: `accepted` when the candidate revision passed the
/// promotion gate, `rejected` otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowOutcomeKind {
    /// Every required check passed; the revision is accepted.
    Accepted,
    /// A required check failed or was inconclusive; the candidate was
    /// rejected and the previous accepted revision is unchanged.
    Rejected,
}

/// One inspection render of an accepted revision (LM-009 evidence shape).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderReport {
    /// The view token (`front`, `back`, ...).
    pub view: String,
    /// Project-relative path of the normalized image.
    pub path: String,
    /// SHA-256 of the normalized image (hex).
    pub sha256: String,
    /// Image width in pixels (echoed by the bridge).
    pub width_px: u32,
    /// Image height in pixels (echoed by the bridge).
    pub height_px: u32,
    /// The device actually used (echoed by the bridge).
    pub device: String,
    /// Camera pose of the render.
    pub camera: crate::blender_ops::ViewCameraInfo,
    /// Framing metadata of the render.
    pub framing: crate::blender_ops::ViewFraming,
    /// Render settings actually applied.
    pub settings: crate::blender_ops::ViewRenderSettings,
    /// Lighting rig of the render.
    pub lighting: crate::blender_ops::ViewLighting,
}

/// The accepted revision produced by a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RevisionReport {
    /// The revision id.
    pub revision_id: String,
    /// SHA-256 of the native file — the accepted revision hash.
    pub revision_hash: String,
    /// The parent revision id, when the run was not the first.
    pub parent_revision: Option<String>,
    /// Project-relative path of the native `.blend` file.
    pub native_file: String,
    /// SHA-256 of the materialized native file (re-verified after the copy;
    /// equals [`Self::revision_hash`]).
    pub native_file_sha256: String,
    /// The Blender version (raw) that produced the revision.
    pub backend_version: String,
    /// The seven inspection renders, in [`INSPECTION_VIEWS`] order.
    pub renders: Vec<RenderReport>,
}

/// Version provenance of a run report (assignment: "versions").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionReport {
    /// The application version (`libremodeler_core::describe`).
    pub app: String,
    /// The core contract version.
    pub contract: u32,
    /// The bridge protocol version.
    pub bridge_protocol: u32,
    /// The probed Blender version.
    pub blender: crate::blender::BlenderVersion,
}

/// The fixture description recorded in a report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixtureReport {
    /// The fixture token (`cube`, `open_plane`, `nonfinite_cube`).
    pub kind: String,
    /// The fixture size in meters.
    pub size_m: f64,
    /// The object id the fixture was built under.
    pub object_id: String,
}

/// The run report (assignment LM-010: "native file, measurements, images,
/// versions and warnings"). Written to `runs/<run-id>/report.json` and
/// returned by [`run`]; every path is project-relative so references
/// resolve from the project root.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowReport {
    /// Contract version of this report document.
    pub contract_version: u32,
    /// `accepted` or `rejected`.
    pub outcome: WorkflowOutcomeKind,
    /// The run that produced this report.
    pub run_id: String,
    /// The owning project.
    pub project_id: String,
    /// The fixture that was built.
    pub fixture: FixtureReport,
    /// The previously accepted revision id, when the run had a base.
    pub previous_accepted_revision: Option<String>,
    /// The revision produced by this run; `Some` only when accepted.
    pub revision: Option<RevisionReport>,
    /// Blocking reasons (one per required fail/inconclusive check) when
    /// rejected; empty when accepted.
    pub blocking_reasons: Vec<String>,
    /// Whether the inspect step reopened the saved scene from disk (the
    /// bridge's `scene_loaded`; asserted true by the workflow).
    pub scene_reopened: bool,
    /// The geometry measurements collected by `mesh.inspect`.
    pub measurements: GeometryMeasurements,
    /// The per-check results of the evaluation.
    pub checks: Vec<CheckResult>,
    /// Non-blocking warnings (e.g. skipped checks with recorded reasons).
    pub warnings: Vec<String>,
    /// Version provenance.
    pub versions: VersionReport,
    /// Project-relative staging directory of this run; holds the staged
    /// scene and the per-job bridge diagnostics.
    pub work_dir: String,
    /// Project-relative path of the staged native file — evidence of the
    /// candidate revision; materialized to [`RevisionReport::native_file`]
    /// only when accepted.
    pub staged_scene: String,
}

// ---------------------------------------------------------------------------
// Run journal (manual run persistence)
// ---------------------------------------------------------------------------

/// Persists the run record, state and events incrementally through the
/// store's public primitives, mirroring the [`RunEngine`] conventions (the
/// same files, the same event sequencing) without the engine's
/// registry-action lifecycle, which this staged-ops workflow does not use.
struct RunJournal<'a> {
    store: &'a ProjectStore,
    record: RunRecord,
    state: RunStateRecord,
}

impl RunJournal<'_> {
    /// Applies a validated state transition, appending the `StateChanged`
    /// event and persisting the state (as [`RunEngine::transition`] does).
    fn transition(&mut self, to: RunState) -> Result<(), WorkflowError> {
        if !RunState::can_transition(self.state.state, to) {
            return Err(WorkflowError::Contract(ContractError::invalid_field(
                "state",
                format!(
                    "workflow lifecycle bug: cannot transition from {:?} to {to:?}",
                    self.state.state
                ),
            )));
        }
        let event = self.append_event(RunEventKind::StateChanged {
            from: self.state.state,
            to,
        })?;
        self.state.state = to;
        self.state.last_event_seq = event.seq;
        self.store.save_run_state(&self.record, &self.state)?;
        Ok(())
    }

    /// Records a finding (measurement/check/render summary) without changing
    /// the state (as [`RunEngine::record_event`] does).
    fn finding(&mut self, message: impl Into<String>) -> Result<(), WorkflowError> {
        let event = self.append_event(RunEventKind::Finding {
            action_id: None,
            message: message.into(),
        })?;
        self.state.last_event_seq = event.seq;
        self.store.save_run_state(&self.record, &self.state)?;
        Ok(())
    }

    fn append_event(&mut self, kind: RunEventKind) -> Result<RunEvent, WorkflowError> {
        let seq = self.state.last_event_seq + 1;
        let event = RunEvent::try_new(self.record.run_id.clone(), seq, kind)?;
        self.store
            .append_run_events(&self.record.run_id, std::slice::from_ref(&event))?;
        Ok(event)
    }
}

// ---------------------------------------------------------------------------
// The workflow
// ---------------------------------------------------------------------------

/// Runs the deterministic model → inspect → save workflow for one project
/// revision and returns the run report (also written to
/// `runs/<run-id>/report.json`).
///
/// The candidate revision is promoted only when every required check
/// passes; on rejection the previous accepted revision — record and native
/// file — is left untouched (assignment LM-010 acceptance).
///
/// # Errors
///
/// [`WorkflowError::Contract`] for invalid configuration, a missing or
/// unusable Blender executable, bridge failures and integrity faults (e.g.
/// a materialized file whose hash does not match the promoted revision);
/// [`WorkflowError::Storage`] for a missing/uninitialized project, a held
/// project lock and filesystem failures.
pub fn run(config: &WorkflowConfig) -> Result<WorkflowReport, WorkflowError> {
    validate_config(config)?;

    // The project must exist before anything else; the lock makes the
    // sequential id generation below safe against concurrent writers.
    let root = fs::canonicalize(&config.project_root)
        .map_err(|error| io_error(&config.project_root, error))?;
    let store = ProjectStore::open(&root)?;
    let lock = store.lock()?;

    // Resolve Blender and probe its version before any project state is
    // touched: a missing Blender is reported clearly (M1 exit evidence).
    let mut blender_config = BlenderConfig::new();
    if let Some(executable) = &config.blender_executable {
        blender_config = blender_config.with_executable(executable.clone());
    }
    let executable = blender_config.resolve_executable()?;
    let blender_version = probe_version(&blender_config, &executable)?;
    eprintln!(
        "workflow: resolved Blender {} at {}",
        blender_version.raw,
        executable.display()
    );

    // The previous accepted revision is the last record in file-name order;
    // a rejected run must leave it (and its native file) untouched.
    let previous = store.revisions()?.pop();
    let run_id = next_run_id(&store)?;
    let revision_id = next_revision_id(&store)?;
    eprintln!(
        "workflow: run {} will produce revision {} (base: {})",
        run_id.as_str(),
        revision_id.as_str(),
        previous
            .as_ref()
            .map(|revision| revision.revision_id.as_str())
            .unwrap_or("none")
    );

    // -- run lifecycle (persisted; see RunJournal) -------------------------
    // The run operates on its base revision; the first run has no base, so
    // it operates on the revision it produces (RunRecord: "operates on or
    // produces").
    let base_revision = previous
        .as_ref()
        .map(|revision| revision.revision_id.clone())
        .unwrap_or_else(|| revision_id.clone());
    let record = RunRecord::try_new(run_id.clone(), store.project_id().clone(), base_revision)?;
    store.save_run(&record)?;
    let mut state = RunStateRecord::try_new(run_id.clone(), RunBudget::new())?;
    // The last accepted revision, chained like RunEngine's create: the base
    // during the run, the new revision after acceptance.
    state.current_revision = previous
        .as_ref()
        .map(|revision| revision.revision_id.clone());
    store.save_run_state(&record, &state)?;
    let mut journal = RunJournal {
        store: &store,
        record,
        state,
    };

    journal.transition(RunState::Planning)?;
    let plan = check_plan(config.size_m)?;
    journal.finding(format!(
        "check plan for '{FIXTURE_OBJECT_ID}': bounds, dimensions {} m \
         ±{WORKFLOW_TOLERANCE_M} m, finite_coordinates, manifold, \
         self_intersection (required; declared capability gap)",
        config.size_m
    ))?;
    journal.transition(RunState::Executing)?;

    // -- create + save -------------------------------------------------------
    let staged_root = store
        .root()
        .join(RUNS_DIR)
        .join(run_id.as_str())
        .join("work");
    fs::create_dir_all(&staged_root).map_err(|error| io_error(&staged_root, error))?;
    let mut staged = StagedScene::new(&staged_root, STAGED_SCENE_TAG, blender_config);
    let object_id = ObjectId::new(FIXTURE_OBJECT_ID)?;
    let created_name = create_fixture(&mut staged, config, &object_id)?;
    let staged_hash = staged
        .accepted_revision_hash()?
        .ok_or_else(|| internal_fault("staged scene file missing after create"))?;
    journal.finding(format!(
        "fixture '{}' ({}) created and saved as '{}' (staged revision \
         {staged_hash})",
        config.fixture.as_str(),
        config.size_m,
        created_name
    ))?;
    eprintln!(
        "workflow: run {} created fixture '{}' ({} m), staged at {}",
        run_id.as_str(),
        config.fixture.as_str(),
        config.size_m,
        staged.scene_path().display()
    );

    // -- measure (the inspect job reloads the staged file from disk) --------
    journal.transition(RunState::Inspecting)?;
    let inspected = inspect_fixture(&staged, &object_id)?;
    let measurements = inspected.measurements.clone();
    journal.finding(format!(
        "measured '{FIXTURE_OBJECT_ID}': {} vertices, {} edges, {} faces, {} \
         non-finite coordinate components",
        measurements.vertex_count,
        measurements.edge_count,
        measurements.face_count,
        measurements.nonfinite_coordinate_count
    ))?;

    // -- evaluate + promotion gate -------------------------------------------
    journal.transition(RunState::Evaluating)?;
    let check_report = evaluate_plan(
        &plan,
        &object_id,
        &MeasurementOutcome::Measured(measurements.clone()),
    );
    let mut warnings = Vec::new();
    for result in &check_report.results {
        if result.status == CheckStatus::Skipped {
            let reason = result.reason.as_deref().unwrap_or("no reason recorded");
            warnings.push(format!("check {} skipped: {reason}", result.kind.as_str()));
            journal.finding(format!("check {} skipped: {reason}", result.kind.as_str()))?;
        }
    }

    let outcome = match staged.promote(&check_report)? {
        PromotionOutcome::Promoted { revision_hash } => {
            let revision = materialize_accepted(
                &store,
                &mut staged,
                &mut journal,
                config,
                &revision_id,
                previous.as_ref(),
                &blender_version,
                &revision_hash,
            )?;
            // Bridge jobs executed: create + inspect + one per view.
            journal.state.actions_executed = 2 + u32::try_from(revision.renders.len())
                .map_err(|_| internal_fault("render count exceeds u32"))?;
            journal.state.current_revision = Some(revision_id.clone());
            journal.transition(RunState::Completed)?;
            eprintln!(
                "workflow: run {} accepted revision {} (hash {revision_hash})",
                run_id.as_str(),
                revision_id.as_str()
            );
            Some(revision)
        }
        PromotionOutcome::Rejected { reasons } => {
            // Bridge jobs executed: create + inspect (no renders).
            journal.state.actions_executed = 2;
            journal.transition(RunState::Failed)?;
            eprintln!(
                "workflow: run {} rejected the candidate revision: {}",
                run_id.as_str(),
                reasons.join("; ")
            );
            None
        }
    };

    // Outcome before `outcome` moves into the report (blocking reasons are
    // only recorded for a rejected run).
    let accepted = outcome.is_some();
    let blocking_reasons = if accepted {
        Vec::new()
    } else {
        check_report.blocking_reasons()
    };

    let report = WorkflowReport {
        contract_version: CONTRACT_VERSION,
        outcome: if accepted {
            WorkflowOutcomeKind::Accepted
        } else {
            WorkflowOutcomeKind::Rejected
        },
        run_id: run_id.as_str().to_owned(),
        project_id: store.project_id().as_str().to_owned(),
        fixture: FixtureReport {
            kind: config.fixture.as_str().to_owned(),
            size_m: config.size_m,
            object_id: FIXTURE_OBJECT_ID.to_owned(),
        },
        previous_accepted_revision: previous
            .as_ref()
            .map(|revision| revision.revision_id.as_str().to_owned()),
        revision: outcome,
        blocking_reasons,
        scene_reopened: inspected.scene_loaded,
        measurements,
        checks: check_report.results.clone(),
        warnings,
        versions: VersionReport {
            app: libremodeler_core::describe(),
            contract: CONTRACT_VERSION,
            bridge_protocol: BRIDGE_PROTOCOL_VERSION,
            blender: blender_version.clone(),
        },
        work_dir: project_relative(store.root(), &staged_root)?,
        staged_scene: project_relative(store.root(), staged.scene_path())?,
    };

    let report_path = store
        .root()
        .join(RUNS_DIR)
        .join(run_id.as_str())
        .join(REPORT_FILE_NAME);
    let bytes = serde_json::to_vec_pretty(&report)
        .map_err(|error| internal_fault(format!("cannot serialize report: {error}")))?;
    fs::write(&report_path, bytes).map_err(|error| io_error(&report_path, error))?;
    eprintln!(
        "workflow: run {} report at {}",
        run_id.as_str(),
        report_path.display()
    );
    drop(lock);
    Ok(report)
}

/// Validates the configuration before any side effect (clear early errors;
/// the request builders would catch the same problems later).
fn validate_config(config: &WorkflowConfig) -> Result<(), WorkflowError> {
    if !config.size_m.is_finite() || config.size_m <= 0.0 {
        return Err(WorkflowError::Contract(ContractError::invalid_field(
            "size_m",
            format!(
                "must be a positive finite number of meters, got {}",
                config.size_m
            ),
        )));
    }
    for (name, value) in [
        ("width", config.render_width_px),
        ("height", config.render_height_px),
    ] {
        if value == 0 || value > MAX_DIMENSION_PX {
            return Err(WorkflowError::Contract(ContractError::invalid_field(
                name,
                format!("must be between 1 and {MAX_DIMENSION_PX}, got {value}"),
            )));
        }
    }
    Ok(())
}

/// The deterministic check plan for the fixture (DESIGN.md 10.1/10.2):
/// bounds, dimensions with explicit units and the declared tolerance,
/// finite coordinates and manifold are required; self-intersection is the
/// declared capability gap (always skipped, never blocking).
fn check_plan(size_m: f64) -> Result<CheckPlan, WorkflowError> {
    Ok(CheckPlan::try_new(vec![
        CheckSpec::simple(CheckKind::Bounds, true),
        CheckSpec::try_new(
            CheckKind::Dimensions,
            true,
            Some([size_m; 3]),
            Some(WORKFLOW_TOLERANCE_M),
        )?,
        CheckSpec::simple(CheckKind::FiniteCoordinates, true),
        CheckSpec::simple(CheckKind::Manifold, true),
        CheckSpec::simple(CheckKind::SelfIntersection, true),
    ])?)
}

/// Builds the fixture through a mutating staged operation (which saves the
/// staged `.blend`) and returns the display name Blender assigned.
fn create_fixture(
    staged: &mut StagedScene,
    config: &WorkflowConfig,
    object_id: &ObjectId,
) -> Result<String, WorkflowError> {
    let name = match config.fixture.fixture_kind() {
        None => {
            let request = create_cube_request(staged.scene_path(), config.size_m, object_id)?;
            let response = staged.run(&request)?;
            let created = create_result(&response)?;
            if created.object_id != object_id.as_str() {
                return Err(internal_fault(format!(
                    "create echoed object id '{}' instead of '{object_id}'",
                    created.object_id
                )));
            }
            if !created.saved {
                return Err(internal_fault(
                    "the create operation must save the staged revision",
                ));
            }
            created.name
        }
        Some(kind) => {
            let request =
                create_fixture_request(staged.scene_path(), kind, config.size_m, object_id)?;
            let response = staged.run(&request)?;
            let created = create_fixture_result(&response)?;
            if created.object_id != object_id.as_str() {
                return Err(internal_fault(format!(
                    "create echoed object id '{}' instead of '{object_id}'",
                    created.object_id
                )));
            }
            if !created.saved {
                return Err(internal_fault(
                    "the create operation must save the staged revision",
                ));
            }
            created.name
        }
    };
    Ok(name)
}

/// Measures the staged object with `mesh.inspect`; the bridge reloads the
/// saved scene from disk, so `scene_loaded` proves the reopen, and inspect
/// must remain read-only.
fn inspect_fixture(
    staged: &StagedScene,
    object_id: &ObjectId,
) -> Result<crate::blender_ops::InspectResult, WorkflowError> {
    let request = inspect_request(staged.scene_path(), object_id)?;
    let response = staged.run(&request)?;
    let inspected = inspect_result(&response)?;
    if inspected.object_id != object_id.as_str() {
        return Err(internal_fault(format!(
            "inspect echoed object id '{}' instead of '{object_id}'",
            inspected.object_id
        )));
    }
    if !inspected.scene_loaded {
        return Err(internal_fault(
            "mesh.inspect did not reopen the staged scene from disk",
        ));
    }
    if inspected.saved {
        return Err(internal_fault(
            "mesh.inspect is read-only and must never save",
        ));
    }
    Ok(inspected)
}

/// Materializes an accepted revision: copies the staged native file into
/// `revisions/<id>/`, renders the seven inspection views, verifies every
/// hash against the promoted revision, and saves the revision record.
#[allow(clippy::too_many_arguments)]
fn materialize_accepted(
    store: &ProjectStore,
    staged: &mut StagedScene,
    journal: &mut RunJournal<'_>,
    config: &WorkflowConfig,
    revision_id: &RevisionId,
    previous: Option<&Revision>,
    blender_version: &crate::blender::BlenderVersion,
    revision_hash: &str,
) -> Result<RevisionReport, WorkflowError> {
    let revision_dir = store.root().join(REVISIONS_DIR).join(revision_id.as_str());
    fs::create_dir_all(&revision_dir).map_err(|error| io_error(&revision_dir, error))?;
    let native_path = revision_dir.join(NATIVE_FILE_NAME);
    if native_path.exists() {
        return Err(internal_fault(format!(
            "refusing to overwrite the existing native file '{}'",
            native_path.display()
        )));
    }
    fs::copy(staged.scene_path(), &native_path).map_err(|error| {
        io_error(
            format!(
                "{} -> {}",
                staged.scene_path().display(),
                native_path.display()
            ),
            error,
        )
    })?;
    let native_hash = hash_file(&native_path)?;
    if native_hash != revision_hash {
        return Err(internal_fault(format!(
            "materialized native file hash {native_hash} does not match the \
             promoted revision hash {revision_hash}"
        )));
    }

    // Inspection renders (LM-009): each is verified against the request and
    // the staged scene, and must reflect the accepted revision.
    let views_dir = revision_dir.join("views");
    fs::create_dir_all(&views_dir).map_err(|error| io_error(&views_dir, error))?;
    let mut renders = Vec::with_capacity(INSPECTION_VIEWS.len());
    for view in INSPECTION_VIEWS {
        let output = views_dir.join(format!("{}.png", render_view_token(view)));
        let verified = staged.render_view(
            view,
            &output,
            config.render_width_px,
            config.render_height_px,
            config.render_device,
        )?;
        if verified.revision_sha256 != revision_hash {
            return Err(internal_fault(format!(
                "the '{}' render does not reflect the accepted revision \
                 ({} != {revision_hash})",
                render_view_token(view),
                verified.revision_sha256
            )));
        }
        renders.push(RenderReport {
            view: render_view_token(view).to_owned(),
            path: project_relative(store.root(), &verified.output_path)?,
            sha256: verified.image_sha256.clone(),
            width_px: verified.result.width_px,
            height_px: verified.result.height_px,
            device: verified.result.device.clone(),
            camera: verified.result.camera.clone(),
            framing: verified.result.framing.clone(),
            settings: verified.result.settings.clone(),
            lighting: verified.result.lighting.clone(),
        });
    }
    journal.finding(format!(
        "rendered {} inspection views for revision {}",
        renders.len(),
        revision_id.as_str()
    ))?;

    // The revision record: native file + every render, each with its
    // recorded SHA-256, parented on the previous accepted revision.
    let native_rel = project_relative(store.root(), &native_path)?;
    let mut artifacts = vec![ArtifactRecord::try_new_with_hash(
        ArtifactId::new("native")?,
        revision_id.clone(),
        "native",
        &native_rel,
        Some(revision_hash.to_owned()),
    )?];
    for render in &renders {
        artifacts.push(ArtifactRecord::try_new_with_hash(
            ArtifactId::new(format!("render-{}", render.view))?,
            revision_id.clone(),
            "render",
            &render.path,
            Some(render.sha256.clone()),
        )?);
    }
    let revision = Revision::try_new_with_artifacts(
        revision_id.clone(),
        store.project_id().clone(),
        previous.map(|revision| revision.revision_id.clone()),
        Some(blender_version.raw.clone()),
        artifacts,
    )?;
    store.save_revision(&revision)?;
    Ok(RevisionReport {
        revision_id: revision_id.as_str().to_owned(),
        revision_hash: revision_hash.to_owned(),
        parent_revision: previous.map(|revision| revision.revision_id.as_str().to_owned()),
        native_file: native_rel,
        native_file_sha256: native_hash,
        backend_version: blender_version.raw.clone(),
        renders,
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The next sequential `run-NNNNNN` id after the run ids in the project.
fn next_run_id(store: &ProjectStore) -> Result<RunId, WorkflowError> {
    let existing: Vec<String> = store
        .runs()?
        .iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    Ok(RunId::new(next_sequential_id("run-", &existing))?)
}

/// The next sequential `rev-NNNNNN` id after the revision ids in the
/// project (file-name order; the same scheme the mock adapter uses).
fn next_revision_id(store: &ProjectStore) -> Result<RevisionId, WorkflowError> {
    let existing: Vec<String> = store
        .revisions()?
        .iter()
        .map(|revision| revision.revision_id.as_str().to_owned())
        .collect();
    Ok(RevisionId::new(next_sequential_id("rev-", &existing))?)
}

/// The next zero-padded sequential id for `prefix` after scanning
/// `existing` (ids that do not carry the prefix are ignored).
fn next_sequential_id(prefix: &str, existing: &[String]) -> String {
    let highest = existing
        .iter()
        .filter_map(|value| value.strip_prefix(prefix)?.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    format!("{prefix}{:06}", highest + 1)
}

/// Renders `path` relative to the project root (report references resolve
/// from the project root).
fn project_relative(root: &Path, path: &Path) -> Result<String, WorkflowError> {
    path.strip_prefix(root)
        .map(|relative| relative.to_string_lossy().into_owned())
        .map_err(|_| {
            internal_fault(format!(
                "path '{}' is not within the project root '{}'",
                path.display(),
                root.display()
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_deterministic_baseline() {
        let config = WorkflowConfig::new("/tmp/unused");
        assert_eq!(config.fixture, WorkflowFixture::Cube);
        assert_eq!(config.size_m, DEFAULT_FIXTURE_SIZE_M);
        assert_eq!(config.render_width_px, DEFAULT_RENDER_WIDTH_PX);
        assert_eq!(config.render_height_px, DEFAULT_RENDER_HEIGHT_PX);
        assert_eq!(config.render_device, RenderDevice::Cpu);
        assert_eq!(config.blender_executable, None);
    }

    #[test]
    fn builders_apply_each_option() {
        let config = WorkflowConfig::new("/tmp/unused")
            .with_blender("/usr/local/bin/blender")
            .with_fixture(WorkflowFixture::NonfiniteCube)
            .with_size(2.5)
            .with_render_size(96, 72)
            .with_render_device(RenderDevice::Gpu);
        assert_eq!(
            config.blender_executable,
            Some(PathBuf::from("/usr/local/bin/blender"))
        );
        assert_eq!(config.fixture, WorkflowFixture::NonfiniteCube);
        assert_eq!(config.size_m, 2.5);
        assert_eq!(config.render_width_px, 96);
        assert_eq!(config.render_height_px, 72);
        assert_eq!(config.render_device, RenderDevice::Gpu);
    }

    #[test]
    fn fixture_tokens_round_trip() {
        for fixture in [
            WorkflowFixture::Cube,
            WorkflowFixture::OpenPlane,
            WorkflowFixture::NonfiniteCube,
        ] {
            let parsed: WorkflowFixture = fixture.as_str().parse().expect("token parses");
            assert_eq!(parsed, fixture);
        }
        let error = "torus".parse::<WorkflowFixture>().unwrap_err();
        assert!(error.contains("unknown fixture"), "unexpected: {error}");
    }

    #[test]
    fn check_plan_carries_explicit_units_and_tolerance() {
        let plan = check_plan(1.0).expect("plan is valid");
        assert_eq!(plan.specs().len(), 5);
        let dimensions = plan
            .specs()
            .iter()
            .find(|spec| spec.kind == CheckKind::Dimensions)
            .expect("dimensions spec");
        assert_eq!(dimensions.expected_dimensions_m, Some([1.0, 1.0, 1.0]));
        assert_eq!(dimensions.tolerance_m, Some(WORKFLOW_TOLERANCE_M));
        assert!(dimensions.required);
        // The capability gap stays in the plan (required, but always
        // skipped by the evaluator, and skips never block).
        let self_intersection = plan
            .specs()
            .iter()
            .find(|spec| spec.kind == CheckKind::SelfIntersection)
            .expect("self-intersection spec");
        assert!(self_intersection.required);
    }

    #[test]
    fn invalid_configuration_is_rejected_before_side_effects() {
        let mut config = WorkflowConfig::new("/tmp/unused");
        config.size_m = 0.0;
        let error = validate_config(&config).unwrap_err();
        assert!(error.to_string().contains("size_m"), "unexpected: {error}");

        config = WorkflowConfig::new("/tmp/unused");
        config.render_width_px = 0;
        let error = validate_config(&config).unwrap_err();
        assert!(error.to_string().contains("width"), "unexpected: {error}");

        config = WorkflowConfig::new("/tmp/unused");
        config.render_height_px = MAX_DIMENSION_PX + 1;
        let error = validate_config(&config).unwrap_err();
        assert!(error.to_string().contains("height"), "unexpected: {error}");
    }

    #[test]
    fn sequential_ids_continue_after_existing_ones() {
        let existing: Vec<String> = ["run-000001", "run-000007", "other"]
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        assert_eq!(next_sequential_id("run-", &existing), "run-000008");
        assert_eq!(next_sequential_id("run-", &[]), "run-000001");
        assert_eq!(
            next_sequential_id("rev-", &["rev-000042".to_owned()]),
            "rev-000043"
        );
        // Foreign ids never collide with the scheme.
        assert_eq!(
            next_sequential_id("rev-", &["mine".to_owned()]),
            "rev-000001"
        );
    }

    #[test]
    fn report_round_trips_through_json() {
        let report = WorkflowReport {
            contract_version: CONTRACT_VERSION,
            outcome: WorkflowOutcomeKind::Rejected,
            run_id: "run-000001".to_owned(),
            project_id: "demo".to_owned(),
            fixture: FixtureReport {
                kind: "cube".to_owned(),
                size_m: 1.0,
                object_id: FIXTURE_OBJECT_ID.to_owned(),
            },
            previous_accepted_revision: None,
            revision: None,
            blocking_reasons: vec!["required check dimensions failed: x".to_owned()],
            scene_reopened: true,
            measurements: GeometryMeasurements {
                bounds_min_m: None,
                bounds_max_m: None,
                vertex_count: 8,
                edge_count: 12,
                face_count: 6,
                nonfinite_coordinate_count: 3,
                boundary_edge_count: 0,
                nonmanifold_edge_count: 0,
                loose_edge_count: 0,
                loose_vertex_count: 0,
                connected_component_count: 1,
            },
            checks: Vec::new(),
            warnings: vec!["check self_intersection skipped: capability gap".to_owned()],
            versions: VersionReport {
                app: "LibreModeler 0.1.0".to_owned(),
                contract: CONTRACT_VERSION,
                bridge_protocol: BRIDGE_PROTOCOL_VERSION,
                blender: crate::blender::BlenderVersion {
                    major: 5,
                    minor: 3,
                    patch: 0,
                    raw: "5.3.0".to_owned(),
                },
            },
            work_dir: "runs/run-000001/work".to_owned(),
            staged_scene: "runs/run-000001/work/scene.blend".to_owned(),
        };
        let bytes = serde_json::to_vec(&report).expect("report serializes");
        let decoded: WorkflowReport = serde_json::from_slice(&bytes).expect("report deserializes");
        assert_eq!(decoded, report);
        // The outcome is the documented snake_case token.
        let value = serde_json::to_value(report.outcome).expect("outcome serializes");
        assert_eq!(value, serde_json::json!("rejected"));
    }
}
