//! The plan → execute → inspect → correct feedback loop (LM-014;
//! DESIGN.md 3.5, 6.4, 10.3).
//!
//! DESIGN.md 3.5: "Evaluation can lead to another correction cycle,
//! completion, a request for user input, or an incomplete result."
//! DESIGN.md 6.4: findings from checks and image inspection feed the next
//! cycle; DESIGN.md 10.3: corrections are proposals the core validates —
//! the model cannot override required checks, and advanced autonomous
//! recovery follows in LM-015.
//!
//! This module provides:
//!
//! - [`FeedbackConfig`]: the iteration, runtime and inference budgets the
//!   loop enforces.
//! - [`LoopClock`]: a monotonic-time seam so runtime budgets are
//!   deterministic under test ([`SystemClock`] for production).
//! - The stage seams: [`StagedExecutor`] (executes a [`PlannedAction`] and
//!   reports the resulting revision, measurements and inspection images),
//!   [`ImageInspector`] (visual observation returning findings or an
//!   explicit inconclusive verdict), and [`CorrectionPolicy`] (derives a
//!   [`CorrectionProposal`] from a failing [`CheckReport`] or declines).
//! - [`DimensionPolicy`]: the default deterministic policy — a failed
//!   required `Dimensions` check is corrected by rescaling the named
//!   numeric action argument toward the expected extents.
//! - [`VisualInspector`]: an [`ImageInspector`] over the LM-012
//!   [`VisualObservationService`]; observed findings are recorded, an
//!   inconclusive observation is never a pass.
//! - [`FeedbackLoop`]: the bounded loop driver. Per cycle it checks
//!   cancellation and the runtime budget, rejects repeated action
//!   fingerprints, executes the action, evaluates the numerical check plan,
//!   optionally inspects the produced images, and applies the promotion
//!   gate ([`decide_promotion`]). Promotion is numerical-only: inspection
//!   findings are advisory and can never promote or block a revision.
//! - [`FeedbackOutcome`]: `Completed`, `Waiting` (a user decision is
//!   required), `Incomplete` (budget exhausted, repeated action, regressing
//!   change or execution failure) and `Cancelled`, each with a reason.
//! - [`FeedbackRecord`]: the audit document — config, outcome, every cycle
//!   (action, fingerprint, check report, inspection, proposal), cumulative
//!   findings, the best accepted revision, the intervention count and the
//!   inference usage. Persisted through `ProjectStore`
//!   (`feedback/<run_id>/record.json`).
//!
//! # Scope (LM-014)
//!
//! The loop connects staged execution, numerical checks, image inspection
//! and correction proposals behind the seams above. Composing a specific
//! backend (e.g. the LM-010 Blender workflow) behind [`StagedExecutor`] and
//! user-facing exposure are later integration steps; autonomous recovery
//! beyond stop-and-record is LM-015.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::backend::CancellationToken;
use crate::checks::{
    CheckKind, CheckPlan, CheckReport, CheckStatus, CheckValue, GeometryMeasurements,
    MeasurementOutcome, PromotionDecision, decide_promotion, evaluate_plan,
};
use crate::contracts::{CONTRACT_VERSION, check_contract_version};
use crate::error::{ContractError, ErrorCategory};
use crate::id::{ActionId, ObjectId, RevisionId, RunId};
use crate::provider::ProviderAdapter;
use crate::run::PlannedAction;
use crate::vision::{
    ObservationImage, ObservationOutcome, ObservationRequest, VisualObservation,
    VisualObservationService,
};

// ---------------------------------------------------------------------------
// Budgets
// ---------------------------------------------------------------------------

/// The budgets a [`FeedbackLoop`] run enforces (LM-014: "Enforce iteration,
/// time and inference budgets").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedbackConfig {
    /// Maximum number of executed cycles (iterations); at least 1.
    pub max_iterations: u32,
    /// Wall-runtime budget from loop start; `None` is unbounded. Checked at
    /// cycle boundaries through the [`LoopClock`] seam.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runtime: Option<Duration>,
    /// Maximum number of image-inspection exchanges; `None` is unbounded.
    /// Each [`ImageInspector::inspect`] call counts as one inference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_inferences: Option<u32>,
}

impl FeedbackConfig {
    /// Creates a config with only the iteration budget; runtime and
    /// inference budgets are unbounded.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `max_iterations` is 0.
    pub fn try_new(max_iterations: u32) -> Result<Self, ContractError> {
        let config = Self {
            max_iterations,
            max_runtime: None,
            max_inferences: None,
        };
        config.validate()?;
        Ok(config)
    }

    /// Sets the wall-runtime budget.
    #[must_use]
    pub fn with_max_runtime(mut self, max_runtime: Duration) -> Self {
        self.max_runtime = Some(max_runtime);
        self
    }

    /// Sets the inference (image-inspection) budget.
    #[must_use]
    pub fn with_max_inferences(mut self, max_inferences: u32) -> Self {
        self.max_inferences = Some(max_inferences);
        self
    }

    /// Re-validates the budgets.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `max_iterations` is 0
    /// or a declared inference budget is 0 (use no inspector to skip
    /// inspection instead).
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.max_iterations == 0 {
            return Err(ContractError::invalid_field(
                "max_iterations",
                "must be at least 1",
            ));
        }
        if self.max_inferences == Some(0) {
            return Err(ContractError::invalid_field(
                "max_inferences",
                "must be at least 1 when declared; omit the inspector to skip inspection",
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Clock seam
// ---------------------------------------------------------------------------

/// A monotonic time source for the runtime budget (LM-014 D6). Tests supply
/// a fake clock; production uses [`SystemClock`].
pub trait LoopClock {
    /// Milliseconds elapsed from an arbitrary fixed point. Must be
    /// monotonic within one process.
    fn monotonic_millis(&self) -> u128;
}

/// The production [`LoopClock`]: milliseconds since the clock was created.
#[derive(Debug, Clone)]
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    /// Starts a clock at the current instant.
    #[must_use]
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl LoopClock for SystemClock {
    fn monotonic_millis(&self) -> u128 {
        self.start.elapsed().as_millis()
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A fatal error of the feedback loop itself, or a failure reported by a
/// stage seam. Stage failures are usually converted into
/// [`IncompleteReason::ExecutionFailed`] outcomes rather than aborting the
/// record; contract errors are programming-level faults.
#[derive(Debug, Clone, PartialEq)]
pub enum FeedbackError {
    /// A contract violation detected by the loop (invalid config or action
    /// reconstruction).
    Contract(ContractError),
    /// A stage seam (executor or inspector) failed; `stage` names it and
    /// `detail` is the implementation-provided reason.
    StageFailure {
        /// The failing stage (e.g. `"execution"`, `"inspection"`).
        stage: String,
        /// Human-readable detail (no credentials).
        detail: String,
    },
}

impl FeedbackError {
    /// The error category of the underlying cause.
    #[must_use]
    pub fn category(&self) -> ErrorCategory {
        match self {
            Self::Contract(error) => error.category(),
            Self::StageFailure { .. } => ErrorCategory::BackendFailure,
        }
    }
}

impl fmt::Display for FeedbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Contract(error) => write!(f, "contract error: {error}"),
            Self::StageFailure { stage, detail } => {
                write!(f, "{stage} stage failed: {detail}")
            }
        }
    }
}

impl std::error::Error for FeedbackError {}

impl From<ContractError> for FeedbackError {
    fn from(error: ContractError) -> Self {
        Self::Contract(error)
    }
}

// ---------------------------------------------------------------------------
// Stage seam: staged execution
// ---------------------------------------------------------------------------

/// The result of one staged execution: the revision the action produced,
/// the measurements of the resulting object and the inspection images it
/// rendered (LM-014: the loop connects *staged execution* to checks and
/// inspection).
#[derive(Debug, Clone)]
pub struct StagedExecution {
    /// The object the measurements describe.
    pub object_id: ObjectId,
    /// The staged revision produced by the action.
    pub revision: RevisionId,
    /// Geometry measurements of the resulting object.
    pub measurements: GeometryMeasurements,
    /// Inspection images produced for this execution (may be empty; the
    /// vision service verifies files and checksums at observation time).
    pub images: Vec<ObservationImage>,
}

/// Executes one planned action against staged state (the seam that connects
/// the loop to a concrete backend; LM-014 D1).
pub trait StagedExecutor {
    /// Executes `action` and reports the resulting revision, measurements
    /// and images.
    ///
    /// # Errors
    ///
    /// Returns [`FeedbackError::StageFailure`] when the action cannot be
    /// executed; the loop records this as an incomplete outcome.
    fn execute(
        &mut self,
        action: &PlannedAction,
        cancellation: &CancellationToken,
    ) -> Result<StagedExecution, FeedbackError>;
}

// ---------------------------------------------------------------------------
// Stage seam: image inspection
// ---------------------------------------------------------------------------

/// The result of one image inspection: advisory findings and — instead of
/// findings — an explicit inconclusive verdict (LM-014 A1: an inconclusive
/// outcome is a first-class result, never a pass).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageInspection {
    /// Advisory findings; recorded, never promoted or used to block.
    #[serde(default)]
    pub findings: Vec<String>,
    /// Why the observation could not be established, when it could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inconclusive: Option<String>,
}

/// Observes execution images and reports findings (LM-014: image
/// inspection inside the loop).
pub trait ImageInspector {
    /// Observes `images` for the loop's current task.
    ///
    /// # Errors
    ///
    /// Returns [`FeedbackError::StageFailure`] when the inspection exchange
    /// fails; the loop records a finding and continues on the numerical
    /// checks (inspection is advisory — DESIGN.md 6.3).
    fn inspect(
        &mut self,
        images: &[ObservationImage],
        cancellation: &CancellationToken,
    ) -> Result<ImageInspection, FeedbackError>;
}

// ---------------------------------------------------------------------------
// Stage seam: correction proposals
// ---------------------------------------------------------------------------

/// A correction proposal derived from failing checks (DESIGN.md 10.3: the
/// model cannot override required checks — corrections are validated
/// proposals, and the loop re-executes them under the same budget and
/// promotion rules).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorrectionProposal {
    /// The corrected action. Its `action_id` is a template; the loop
    /// assigns the per-cycle identifier when it schedules the action.
    pub action: PlannedAction,
    /// Why this correction is proposed (must be non-empty).
    pub rationale: String,
    /// References to the findings the proposal is based on.
    #[serde(default)]
    pub basis: Vec<String>,
}

impl CorrectionProposal {
    /// Creates and validates a proposal.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `rationale` is empty.
    pub fn try_new(
        action: PlannedAction,
        rationale: impl Into<String>,
        basis: Vec<String>,
    ) -> Result<Self, ContractError> {
        let rationale = rationale.into();
        if rationale.trim().is_empty() {
            return Err(ContractError::invalid_field(
                "rationale",
                "must not be empty",
            ));
        }
        Ok(Self {
            action,
            rationale,
            basis,
        })
    }

    /// Re-validates the proposal.
    ///
    /// # Errors
    ///
    /// As [`Self::try_new`].
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.rationale.trim().is_empty() {
            return Err(ContractError::invalid_field(
                "rationale",
                "must not be empty",
            ));
        }
        Ok(())
    }
}

/// Derives correction proposals from a failing check report (DESIGN.md
/// 10.3). A policy that cannot derive a correction returns `None`; the loop
/// then exposes a [`FeedbackOutcome::Waiting`] outcome instead of guessing.
pub trait CorrectionPolicy {
    /// Proposes a correction for the failing `report`, given the action
    /// that produced it.
    fn propose(&self, report: &CheckReport, action: &PlannedAction) -> Option<CorrectionProposal>;
}

/// The default deterministic policy: a failed required `Dimensions` check
/// is corrected by rescaling the named numeric action argument (meters) by
/// the expected/measured extents ratio (LM-014 D2: derived from the
/// numerical evidence, never from model findings).
pub struct DimensionPolicy {
    size_argument: String,
}

impl DimensionPolicy {
    /// Creates a policy that patches the named numeric argument (e.g.
    /// `"size_m"`) of the corrected action.
    #[must_use]
    pub fn new(size_argument: impl Into<String>) -> Self {
        Self {
            size_argument: size_argument.into(),
        }
    }

    /// The argument name this policy patches.
    #[must_use]
    pub fn size_argument(&self) -> &str {
        &self.size_argument
    }
}

impl CorrectionPolicy for DimensionPolicy {
    fn propose(&self, report: &CheckReport, action: &PlannedAction) -> Option<CorrectionProposal> {
        // Only a failed *required* dimensions check with usable measured
        // and expected extents yields a derivation; anything else is
        // declined (the loop then waits for a user decision).
        let result = report.results.iter().find(|result| {
            result.kind == CheckKind::Dimensions
                && result.required
                && result.status == CheckStatus::Fail
        })?;
        let (measured, expected) = match (&result.measured, &result.expected) {
            (
                Some(CheckValue::ExtentsMeters {
                    extents_m: measured,
                }),
                Some(CheckValue::ExtentsMeters {
                    extents_m: expected,
                }),
            ) => (measured, expected),
            _ => return None,
        };

        // Mean per-axis correction factor over the usable axes.
        let mut ratios = Vec::with_capacity(3);
        for axis in 0..3 {
            if measured[axis].is_finite() && measured[axis] > 0.0 && expected[axis].is_finite() {
                ratios.push(expected[axis] / measured[axis]);
            }
        }
        if ratios.is_empty() {
            return None;
        }
        let factor = ratios.iter().sum::<f64>() / ratios.len() as f64;
        if !factor.is_finite() || factor <= 0.0 {
            return None;
        }

        let current = action
            .arguments
            .get(self.size_argument.as_str())?
            .as_f64()?;
        if !current.is_finite() || current <= 0.0 {
            return None;
        }
        let corrected = current * factor;
        if !corrected.is_finite() || corrected <= 0.0 {
            return None;
        }

        let mut arguments = action.arguments.clone();
        arguments[&self.size_argument] = serde_json::json!(corrected);
        // The action id is a template: the loop assigns the per-cycle id.
        let proposed = PlannedAction {
            action_id: action.action_id.clone(),
            operation: action.operation.clone(),
            version: action.version,
            arguments,
            expected_revision: action.expected_revision.clone(),
        };
        let rationale = format!(
            "resized '{}' from {current} to {corrected} (factor {factor:.6}) \
             to meet the expected extents {expected:?} (measured {measured:?})",
            self.size_argument
        );
        let basis = report.blocking_reasons();
        CorrectionProposal::try_new(proposed, rationale, basis).ok()
    }
}

// ---------------------------------------------------------------------------
// Visual inspector (LM-012 service behind the loop seam)
// ---------------------------------------------------------------------------

/// An [`ImageInspector`] over the LM-012 [`VisualObservationService`]:
/// observed findings are recorded as advisory findings; an inconclusive
/// observation is recorded as an explicit inconclusive verdict and is never
/// a pass (DESIGN.md 10.2; LM-014 D2: the model cannot influence the
/// numerical promotion gate).
pub struct VisualInspector {
    service: VisualObservationService,
    base_dir: PathBuf,
    task: String,
    max_output_tokens: u32,
}

impl VisualInspector {
    /// Creates an inspector observing `base_dir` images through `adapter`.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty `task` or a
    /// `max_output_tokens` below 1.
    pub fn new(
        adapter: Arc<dyn ProviderAdapter>,
        base_dir: impl Into<PathBuf>,
        task: impl Into<String>,
        max_output_tokens: u32,
    ) -> Result<Self, ContractError> {
        let task = task.into();
        if task.trim().is_empty() {
            return Err(ContractError::invalid_field("task", "must not be empty"));
        }
        if max_output_tokens < 1 {
            return Err(ContractError::invalid_field(
                "max_output_tokens",
                "must be at least 1",
            ));
        }
        Ok(Self {
            service: VisualObservationService::new(adapter),
            base_dir: base_dir.into(),
            task,
            max_output_tokens,
        })
    }

    /// Creates an inspector around an existing service.
    #[must_use]
    pub fn with_service(
        service: VisualObservationService,
        base_dir: impl Into<PathBuf>,
        task: impl Into<String>,
        max_output_tokens: u32,
    ) -> Self {
        Self {
            service,
            base_dir: base_dir.into(),
            task: task.into(),
            max_output_tokens,
        }
    }
}

impl ImageInspector for VisualInspector {
    fn inspect(
        &mut self,
        images: &[ObservationImage],
        cancellation: &CancellationToken,
    ) -> Result<ImageInspection, FeedbackError> {
        let request = ObservationRequest::try_new(
            images.to_vec(),
            Vec::new(),
            self.task.clone(),
            self.max_output_tokens,
        )
        .map_err(FeedbackError::Contract)?;
        match self.service.observe(&request, &self.base_dir, cancellation) {
            Ok(ObservationOutcome::Observed(report)) => Ok(ImageInspection {
                findings: report.observations.iter().map(format_observation).collect(),
                inconclusive: None,
            }),
            Ok(ObservationOutcome::Inconclusive(inconclusive)) => Ok(ImageInspection {
                findings: Vec::new(),
                inconclusive: Some(format!(
                    "{}: {}",
                    inconclusive_reason_label(inconclusive.reason),
                    inconclusive.detail
                )),
            }),
            Err(error) => Err(FeedbackError::StageFailure {
                stage: "inspection".to_owned(),
                detail: error.to_string(),
            }),
        }
    }
}

/// Formats one observation as an advisory finding (no credentials; the
/// suggested action is advisory only — the promotion gate is numerical).
fn format_observation(observation: &VisualObservation) -> String {
    let mut line = format!(
        "[{}] {} — discrepancy: {}; uncertainty: {}; confidence: {}",
        observation.image_id.as_str(),
        observation.region,
        observation.discrepancy,
        observation.uncertainty,
        observation.confidence.as_str(),
    );
    if let Some(action) = &observation.suggested_action {
        line.push_str(&format!("; suggested action: {action}"));
    }
    line
}

/// The stable snake_case label of an inconclusive observation reason.
fn inconclusive_reason_label(reason: crate::vision::InconclusiveReason) -> &'static str {
    use crate::vision::InconclusiveReason as Reason;
    match reason {
        Reason::MissingImages => "missing_images",
        Reason::IncompatibleImages => "incompatible_images",
        Reason::InsufficientImages => "insufficient_images",
        Reason::ProviderWithoutImageInput => "provider_without_image_input",
        Reason::UnreliableResponse => "unreliable_response",
    }
}

// ---------------------------------------------------------------------------
// Loop records
// ---------------------------------------------------------------------------

/// What the loop decided for one executed cycle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CycleOutcome {
    /// The revision passed the promotion gate and was accepted.
    Promoted,
    /// A correction was derived and scheduled for the next cycle.
    CorrectionProposed,
    /// No correction was derivable; a user decision is required (the loop
    /// ends with [`FeedbackOutcome::Waiting`]).
    AwaitingUser {
        /// Why no correction could be derived.
        reason: String,
    },
    /// The loop stopped at this cycle (iteration budget or a regressing
    /// change); the detail names the stop reason.
    Stopped {
        /// Why the loop stopped at this cycle.
        reason: String,
    },
}

/// One executed cycle of the loop (DESIGN.md 3.5: record the result and
/// resulting revision before scheduling dependent actions).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CycleRecord {
    /// 1-based cycle number.
    pub iteration: u32,
    /// The action that was executed.
    pub action: PlannedAction,
    /// Canonical fingerprint of the action (operation + version + sorted
    /// arguments); repeated fingerprints stop the loop.
    pub fingerprint: String,
    /// The numerical check report for this cycle.
    pub report: CheckReport,
    /// The image inspection result, when inspection ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspection: Option<ImageInspection>,
    /// The correction proposal derived from this cycle, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<CorrectionProposal>,
    /// What the loop decided for this cycle.
    pub outcome: CycleOutcome,
}

/// Why a loop ended incomplete (LM-014 A2: budget exhaustion, repeated
/// actions and failed required checks are all testable outcomes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IncompleteReason {
    /// The iteration budget was used without a promotion.
    IterationsExhausted {
        /// Cycles executed.
        used: u32,
    },
    /// The wall-runtime budget was reached at a cycle boundary.
    RuntimeExhausted {
        /// Milliseconds elapsed at the stop point.
        elapsed_millis: u128,
    },
    /// A proposed action repeats an already-executed fingerprint (DESIGN.md
    /// 3.5: stop on repeated changes).
    RepeatedAction {
        /// The repeated fingerprint.
        fingerprint: String,
        /// The 1-based cycle at which the repetition was detected (before
        /// execution, so at most `max_iterations + 1`).
        iteration: u32,
    },
    /// The candidate scored below the best seen (DESIGN.md 3.5: stop on
    /// regressing changes); the best is kept.
    RegressingChange {
        /// Best required-pass count seen so far.
        best_required_passes: u32,
        /// Required-pass count of the rejected candidate.
        current_required_passes: u32,
    },
    /// The executor failed; the detail is the stage-provided reason.
    ExecutionFailed {
        /// Why execution failed.
        detail: String,
    },
}

/// How a [`FeedbackLoop`] run ended (DESIGN.md 3.5: "completion, a request
/// for user input, or an incomplete result"; cancellation preserves the
/// record).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FeedbackOutcome {
    /// A revision met every required check and was accepted.
    Completed {
        /// The accepted revision.
        accepted_revision: RevisionId,
        /// Cycles executed.
        iterations: u32,
    },
    /// A required check failed and no correction was derivable; a user
    /// decision is required (an intervention is recorded).
    Waiting {
        /// Why the loop waits (the blocking reasons).
        reason: String,
    },
    /// The loop stopped without a promotion (budget, repetition, regression
    /// or execution failure).
    Incomplete {
        /// Why the loop is incomplete.
        reason: IncompleteReason,
    },
    /// Cancellation was requested; the record is preserved.
    Cancelled {
        /// The cancellation detail.
        detail: String,
    },
}

/// The audit document of one feedback-loop run (LM-014: "preserve the best
/// accepted revision and all findings"). Persisted at
/// `feedback/<run_id>/record.json` through [`ProjectStore`]
/// (`crate::storage`), with the contract version the storage migration
/// dispatch expects (LM-003 pattern).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedbackRecord {
    /// Contract version of the persisted document (storage migration
    /// dispatch; LM-003 pattern).
    pub contract_version: u32,
    /// The run this loop executed for.
    pub run_id: RunId,
    /// The budgets the loop enforced.
    pub config: FeedbackConfig,
    /// How the run ended.
    pub outcome: FeedbackOutcome,
    /// Every executed cycle, in order.
    pub cycles: Vec<CycleRecord>,
    /// All findings collected (check failures/skips, inspection findings,
    /// stage failures), in collection order.
    pub findings: Vec<String>,
    /// User decisions requested (Waiting outcomes).
    pub interventions: u32,
    /// Image-inspection exchanges performed.
    pub inferences_used: u32,
    /// The best (and only, since promotion ends the loop) accepted
    /// revision, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_revision: Option<RevisionId>,
    /// The highest required-pass count seen across cycles.
    pub best_required_passes: u32,
}

impl FeedbackRecord {
    /// Re-validates the record (contract version and cycle numbering).
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for a future or
    /// unknown contract version, and [`ContractError::InvalidField`] when
    /// cycle numbers are not the contiguous 1-based sequence.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("feedback record", self.contract_version)?;
        for (index, cycle) in self.cycles.iter().enumerate() {
            if cycle.iteration != index as u32 + 1 {
                return Err(ContractError::invalid_field(
                    "cycles",
                    format!(
                        "cycle numbers must be contiguous and 1-based; found {} at position {index}",
                        cycle.iteration
                    ),
                ));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The loop
// ---------------------------------------------------------------------------

/// The bounded feedback-loop driver (LM-014; DESIGN.md 3.5, 6.4, 10.3).
pub struct FeedbackLoop;

impl FeedbackLoop {
    /// Runs the loop: execute → numerical checks → image inspection →
    /// evaluate → correct, under the configured budgets, until promotion,
    /// a waiting outcome, a stop or cancellation.
    ///
    /// The promotion gate is [`decide_promotion`] (numerical only); the
    /// inspector's findings are advisory and never decide promotion
    /// (DESIGN.md 6.3/10.2; scope boundary: "The model cannot override
    /// required checks").
    ///
    /// # Errors
    ///
    /// Returns [`FeedbackError::Contract`] for an invalid config or an
    /// action-id reconstruction fault. Executor and inspector failures are
    /// recorded as outcomes/findings, not fatal errors.
    #[allow(clippy::too_many_arguments)]
    pub fn run<E, I, P>(
        run_id: RunId,
        config: &FeedbackConfig,
        check_plan: &CheckPlan,
        initial_action: &PlannedAction,
        executor: &mut E,
        mut inspector: Option<&mut I>,
        policy: &P,
        cancellation: &CancellationToken,
        clock: &dyn LoopClock,
    ) -> Result<FeedbackRecord, FeedbackError>
    where
        E: StagedExecutor,
        I: ImageInspector,
        P: CorrectionPolicy,
    {
        config.validate()?;
        initial_action.validate()?;

        let mut record = FeedbackRecord {
            contract_version: CONTRACT_VERSION,
            run_id,
            config: config.clone(),
            outcome: FeedbackOutcome::Cancelled {
                detail: "loop did not produce an outcome".to_owned(),
            },
            cycles: Vec::new(),
            findings: Vec::new(),
            interventions: 0,
            inferences_used: 0,
            accepted_revision: None,
            best_required_passes: 0,
        };

        let start = clock.monotonic_millis();
        let mut seen_fingerprints: Vec<String> = Vec::new();
        let mut current = initial_action.clone();
        let mut best_passes: Option<u32> = None;
        let mut outcome: Option<FeedbackOutcome> = None;

        for iteration in 1..=config.max_iterations {
            // -- cancellation (DESIGN.md 3.5: cancellation preserves the record)
            if cancellation.is_cancelled() {
                outcome = Some(FeedbackOutcome::Cancelled {
                    detail: "cancellation requested before the cycle".to_owned(),
                });
                break;
            }

            // -- runtime budget
            if let Some(max_runtime) = config.max_runtime {
                let elapsed = clock.monotonic_millis().saturating_sub(start);
                if elapsed >= max_runtime.as_millis() {
                    outcome = Some(FeedbackOutcome::Incomplete {
                        reason: IncompleteReason::RuntimeExhausted {
                            elapsed_millis: elapsed,
                        },
                    });
                    break;
                }
            }

            // -- repeated action (DESIGN.md 3.5: stop on repeated changes)
            let fingerprint = action_fingerprint(&current);
            if seen_fingerprints.contains(&fingerprint) {
                outcome = Some(FeedbackOutcome::Incomplete {
                    reason: IncompleteReason::RepeatedAction {
                        fingerprint,
                        iteration,
                    },
                });
                break;
            }
            seen_fingerprints.push(fingerprint.clone());

            // -- staged execution
            let execution = match executor.execute(&current, cancellation) {
                Ok(execution) => execution,
                Err(error) => {
                    let detail = error.to_string();
                    record
                        .findings
                        .push(format!("iteration {iteration}: execution failed: {detail}"));
                    outcome = Some(FeedbackOutcome::Incomplete {
                        reason: IncompleteReason::ExecutionFailed { detail },
                    });
                    break;
                }
            };

            // -- numerical checks (the promotion evidence)
            let report = evaluate_plan(
                check_plan,
                &execution.object_id,
                &MeasurementOutcome::Measured(execution.measurements.clone()),
            );
            for result in &report.results {
                if let Some(finding) = check_finding(iteration, result) {
                    record.findings.push(finding);
                }
            }
            let passes = required_pass_count(&report);
            record.best_required_passes = record.best_required_passes.max(passes);

            // -- image inspection (advisory; budget-aware)
            let mut inspection: Option<ImageInspection> = None;
            match inspector.as_mut() {
                Some(inspector) => {
                    let budget_left = config
                        .max_inferences
                        .is_none_or(|max| record.inferences_used < max);
                    if budget_left {
                        match inspector.inspect(&execution.images, cancellation) {
                            Ok(result) => {
                                record.inferences_used += 1;
                                for finding in &result.findings {
                                    record
                                        .findings
                                        .push(format!("iteration {iteration}: {finding}"));
                                }
                                if let Some(reason) = &result.inconclusive {
                                    record.findings.push(format!(
                                        "iteration {iteration}: image inspection inconclusive: \
                                         {reason}"
                                    ));
                                }
                                inspection = Some(result);
                            }
                            Err(error) => {
                                record.findings.push(format!(
                                    "iteration {iteration}: image inspection failed: {error} \
                                     (continuing on numerical checks)"
                                ));
                            }
                        }
                    } else {
                        record.findings.push(format!(
                            "iteration {iteration}: image inspection skipped: inference budget \
                             exhausted ({} used)",
                            record.inferences_used
                        ));
                    }
                }
                None => {
                    if iteration == 1 && !execution.images.is_empty() {
                        record.findings.push(
                            "image inspection not configured; numerical checks only".to_owned(),
                        );
                    }
                }
            }

            // -- evaluation: the promotion gate is numerical-only
            match decide_promotion(&report) {
                PromotionDecision::Promote => {
                    record.cycles.push(CycleRecord {
                        iteration,
                        action: current.clone(),
                        fingerprint,
                        report,
                        inspection,
                        proposal: None,
                        outcome: CycleOutcome::Promoted,
                    });
                    record.accepted_revision = Some(execution.revision.clone());
                    outcome = Some(FeedbackOutcome::Completed {
                        accepted_revision: execution.revision,
                        iterations: iteration,
                    });
                    break;
                }
                PromotionDecision::Reject { reasons } => {
                    // -- regressing change (DESIGN.md 3.5: stop on regressing changes)
                    if let Some(best) = best_passes
                        && passes < best
                    {
                        let reason = format!(
                            "regressing change: {passes} of {best} required checks passed \
                                 (best kept)"
                        );
                        record.cycles.push(CycleRecord {
                            iteration,
                            action: current.clone(),
                            fingerprint,
                            report,
                            inspection,
                            proposal: None,
                            outcome: CycleOutcome::Stopped {
                                reason: reason.clone(),
                            },
                        });
                        record
                            .findings
                            .push(format!("iteration {iteration}: {reason}"));
                        outcome = Some(FeedbackOutcome::Incomplete {
                            reason: IncompleteReason::RegressingChange {
                                best_required_passes: best,
                                current_required_passes: passes,
                            },
                        });
                        break;
                    }
                    best_passes = Some(best_passes.map_or(passes, |best| best.max(passes)));

                    // -- correction proposal or wait for a user decision
                    let proposal = policy.propose(&report, &current);
                    let is_last_iteration = iteration == config.max_iterations;
                    match proposal {
                        Some(proposal) if !is_last_iteration => {
                            record.cycles.push(CycleRecord {
                                iteration,
                                action: current.clone(),
                                fingerprint,
                                report,
                                inspection,
                                proposal: Some(proposal.clone()),
                                outcome: CycleOutcome::CorrectionProposed,
                            });
                            record.findings.push(format!(
                                "iteration {iteration}: correction proposed: {}",
                                proposal.rationale
                            ));
                            current = schedule(&proposal, iteration)?;
                        }
                        Some(proposal) => {
                            // A correction exists but the iteration budget
                            // is used up: record it, then stop incomplete.
                            record.cycles.push(CycleRecord {
                                iteration,
                                action: current.clone(),
                                fingerprint,
                                report,
                                inspection,
                                proposal: Some(proposal),
                                outcome: CycleOutcome::Stopped {
                                    reason: "iteration budget exhausted; correction not \
                                             scheduled"
                                        .to_owned(),
                                },
                            });
                            outcome = Some(FeedbackOutcome::Incomplete {
                                reason: IncompleteReason::IterationsExhausted { used: iteration },
                            });
                            break;
                        }
                        None => {
                            let reason =
                                format!("no correction derivable for: {}", reasons.join("; "));
                            record.cycles.push(CycleRecord {
                                iteration,
                                action: current.clone(),
                                fingerprint,
                                report,
                                inspection,
                                proposal: None,
                                outcome: CycleOutcome::AwaitingUser {
                                    reason: reason.clone(),
                                },
                            });
                            record.interventions += 1;
                            record.findings.push(format!(
                                "iteration {iteration}: user decision required: {reason}"
                            ));
                            outcome = Some(FeedbackOutcome::Waiting { reason });
                            break;
                        }
                    }
                }
            }
        }

        // Safety net: the loop always sets an outcome on every path above;
        // this keeps the record total.
        if outcome.is_none() {
            outcome = Some(FeedbackOutcome::Incomplete {
                reason: IncompleteReason::IterationsExhausted {
                    used: config.max_iterations,
                },
            });
        }
        record.outcome = outcome.expect("outcome set above");
        Ok(record)
    }
}

/// Assigns the per-cycle action id to a proposed action template
/// (`<template>-i<next iteration>`) and validates it.
fn schedule(proposal: &CorrectionProposal, iteration: u32) -> Result<PlannedAction, FeedbackError> {
    let action_id = ActionId::new(format!(
        "{}-i{}",
        proposal.action.action_id.as_str(),
        iteration + 1
    ))
    .map_err(FeedbackError::Contract)?;
    let mut action = proposal.action.clone();
    action.action_id = action_id;
    action.validate()?;
    Ok(action)
}

/// The canonical fingerprint of an action: operation, version and sorted
/// (canonical) arguments. Used for repeated-action detection.
fn action_fingerprint(action: &PlannedAction) -> String {
    let version = action.version.map_or(0, |version| version);
    let arguments = serde_json::to_string(&action.arguments).unwrap_or_else(|_| "{}".to_owned());
    format!("{}@v{version}:{arguments}", action.operation.as_str())
}

/// The number of *required* checks that passed (the regression score).
fn required_pass_count(report: &CheckReport) -> u32 {
    report
        .results
        .iter()
        .filter(|result| result.required && result.status == CheckStatus::Pass)
        .count() as u32
}

/// One finding line for a non-pass check result, or `None` for a pass.
fn check_finding(iteration: u32, result: &crate::checks::CheckResult) -> Option<String> {
    let reason = result
        .reason
        .as_deref()
        .unwrap_or("no reason recorded")
        .to_owned();
    let label = match result.status {
        CheckStatus::Fail => "failed",
        CheckStatus::Inconclusive => "inconclusive",
        CheckStatus::Skipped => "skipped",
        CheckStatus::Pass => return None,
    };
    Some(format!(
        "iteration {iteration}: check {} {label}: {reason}",
        result.kind.as_str()
    ))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::CheckSpec;
    use crate::id::ProjectId;
    use crate::operations::OperationName;
    use crate::storage::ProjectStore;
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // -- fixtures -----------------------------------------------------------

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let count = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "lm014-feedback-{count}-{tag}-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("temp dir must be created");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    use std::path::Path;

    fn run_id() -> RunId {
        RunId::new("run-001").expect("valid run id")
    }

    /// A closed cube of the given extents (all axes equal), fully finite
    /// and manifold.
    fn cube_measurements(extents: [f64; 3]) -> GeometryMeasurements {
        GeometryMeasurements {
            bounds_min_m: Some([0.0, 0.0, 0.0]),
            bounds_max_m: Some(extents),
            vertex_count: 8,
            edge_count: 12,
            face_count: 6,
            nonfinite_coordinate_count: 0,
            boundary_edge_count: 0,
            nonmanifold_edge_count: 0,
            loose_edge_count: 0,
            loose_vertex_count: 0,
            connected_component_count: 1,
        }
    }

    /// Measurements with non-finite coordinates: bounds unavailable, the
    /// finite-coordinates check fails.
    fn nonfinite_measurements() -> GeometryMeasurements {
        GeometryMeasurements {
            bounds_min_m: None,
            bounds_max_m: None,
            vertex_count: 8,
            edge_count: 12,
            face_count: 6,
            nonfinite_coordinate_count: 2,
            boundary_edge_count: 0,
            nonmanifold_edge_count: 0,
            loose_edge_count: 0,
            loose_vertex_count: 0,
            connected_component_count: 1,
        }
    }

    fn execution(revision: &str, measurements: GeometryMeasurements) -> StagedExecution {
        StagedExecution {
            object_id: ObjectId::new("fixture").expect("valid object id"),
            revision: RevisionId::new(revision).expect("valid revision id"),
            measurements,
            images: Vec::new(),
        }
    }

    /// Bounds + dimensions (expected 1 m cube, 1e-6 tolerance) + finite
    /// coordinates, all required — the LM-010 workflow plan shape.
    fn cube_plan() -> CheckPlan {
        CheckPlan::try_new(vec![
            CheckSpec::simple(CheckKind::Bounds, true),
            CheckSpec::try_new(CheckKind::Dimensions, true, Some([1.0; 3]), Some(1e-6))
                .expect("valid dimensions spec"),
            CheckSpec::simple(CheckKind::FiniteCoordinates, true),
        ])
        .expect("valid check plan")
    }

    fn action(size_m: f64) -> PlannedAction {
        PlannedAction::try_new(
            ActionId::new("act-1").expect("valid action id"),
            OperationName::new("mesh.create_cube").expect("valid operation name"),
            None,
            serde_json::json!({ "size_m": size_m }),
            None,
        )
        .expect("valid action")
    }

    /// A scripted executor: each `execute` pops the next scripted result
    /// (optionally running a hook first) and records the action.
    type ExecuteHook = Box<dyn FnMut(&PlannedAction)>;

    struct ScriptedExecutor {
        responses: VecDeque<Result<StagedExecution, FeedbackError>>,
        executed: Vec<PlannedAction>,
        on_execute: Option<ExecuteHook>,
    }

    impl ScriptedExecutor {
        fn new(responses: Vec<Result<StagedExecution, FeedbackError>>) -> Self {
            Self {
                responses: VecDeque::from(responses),
                executed: Vec::new(),
                on_execute: None,
            }
        }

        fn with_hook(mut self, hook: impl FnMut(&PlannedAction) + 'static) -> Self {
            self.on_execute = Some(Box::new(hook));
            self
        }
    }

    impl StagedExecutor for ScriptedExecutor {
        fn execute(
            &mut self,
            action: &PlannedAction,
            _cancellation: &CancellationToken,
        ) -> Result<StagedExecution, FeedbackError> {
            self.executed.push(action.clone());
            if let Some(hook) = &mut self.on_execute {
                hook(action);
            }
            match self.responses.pop_front() {
                Some(result) => result,
                None => Err(FeedbackError::StageFailure {
                    stage: "execution".to_owned(),
                    detail: "script exhausted".to_owned(),
                }),
            }
        }
    }

    /// A deterministic clock the test advances through an executor hook.
    #[derive(Clone, Default)]
    struct FakeClock(Arc<Cell<u128>>);

    impl FakeClock {
        fn advance(&self, millis: u128) {
            self.0.set(self.0.get() + millis);
        }
    }

    impl LoopClock for FakeClock {
        fn monotonic_millis(&self) -> u128 {
            self.0.get()
        }
    }

    /// An inspector that counts calls and can report an inconclusive
    /// verdict.
    struct CountingInspector {
        calls: usize,
        inconclusive: bool,
    }

    impl CountingInspector {
        fn new(inconclusive: bool) -> Self {
            Self {
                calls: 0,
                inconclusive,
            }
        }
    }

    impl ImageInspector for CountingInspector {
        fn inspect(
            &mut self,
            _images: &[ObservationImage],
            _cancellation: &CancellationToken,
        ) -> Result<ImageInspection, FeedbackError> {
            self.calls += 1;
            Ok(ImageInspection {
                findings: vec!["no visual discrepancy".to_owned()],
                inconclusive: self
                    .inconclusive
                    .then(|| "unreliable_response: mock".to_owned()),
            })
        }
    }

    /// A policy that always proposes the same (fixed) action.
    struct FixedPolicy {
        action: PlannedAction,
    }

    impl CorrectionPolicy for FixedPolicy {
        fn propose(
            &self,
            _report: &CheckReport,
            _action: &PlannedAction,
        ) -> Option<CorrectionProposal> {
            CorrectionProposal::try_new(self.action.clone(), "fixed correction", Vec::new()).ok()
        }
    }

    /// A policy that never derives a correction.
    struct NeverPolicy;

    impl CorrectionPolicy for NeverPolicy {
        fn propose(
            &self,
            _report: &CheckReport,
            _action: &PlannedAction,
        ) -> Option<CorrectionProposal> {
            None
        }
    }

    fn cancel_token() -> CancellationToken {
        CancellationToken::new()
    }

    // -- A1: known discrepancy → correction proposal → completion ----------

    #[test]
    fn a1_known_discrepancy_yields_correction_and_completion() {
        // Cycle 1 builds a 1.2 m cube against a 1.0 m expectation; the
        // DimensionPolicy derives the corrected size and cycle 2 passes.
        let mut executor = ScriptedExecutor::new(vec![
            Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
            Ok(execution("rev-2", cube_measurements([1.0, 1.0, 1.0]))),
        ]);
        let policy = DimensionPolicy::new("size_m");
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(3).expect("valid config"),
            &cube_plan(),
            &action(1.2),
            &mut executor,
            None::<&mut CountingInspector>,
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        assert_eq!(
            record.outcome,
            FeedbackOutcome::Completed {
                accepted_revision: RevisionId::new("rev-2").expect("valid revision id"),
                iterations: 2,
            }
        );
        assert_eq!(
            record.accepted_revision.as_ref().map(RevisionId::as_str),
            Some("rev-2")
        );

        // The correction reached the executor: the second action carries
        // the corrected size (the loop really connected proposal → stage).
        assert_eq!(executor.executed.len(), 2);
        let corrected = executor.executed[1]
            .arguments
            .get("size_m")
            .and_then(serde_json::Value::as_f64)
            .expect("corrected size argument");
        assert!((corrected - 1.0).abs() < 1e-9, "corrected size {corrected}");

        // Cycle records: the first proposed, the second promoted.
        assert_eq!(record.cycles.len(), 2);
        assert_eq!(record.cycles[0].outcome, CycleOutcome::CorrectionProposed);
        let proposal = record.cycles[0]
            .proposal
            .as_ref()
            .expect("cycle 1 must carry a proposal");
        assert!(proposal.rationale.contains("size_m"));
        assert!(!proposal.basis.is_empty());
        assert_eq!(record.cycles[1].outcome, CycleOutcome::Promoted);

        // All findings preserved; no interventions; no inferences used.
        assert!(
            record
                .findings
                .iter()
                .any(|finding| finding.contains("dimensions failed"))
        );
        assert_eq!(record.interventions, 0);
        assert_eq!(record.inferences_used, 0);
        assert_eq!(record.best_required_passes, 3);
    }

    #[test]
    fn a1_undirected_discrepancy_waits_for_user_with_reason() {
        // A non-finite mesh fails the required finite-coordinates check;
        // the DimensionPolicy declines (no dimensions evidence) → the loop
        // waits for a user decision instead of guessing.
        let mut executor =
            ScriptedExecutor::new(vec![Ok(execution("rev-1", nonfinite_measurements()))]);
        let policy = DimensionPolicy::new("size_m");
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(3).expect("valid config"),
            &cube_plan(),
            &action(1.0),
            &mut executor,
            None::<&mut CountingInspector>,
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        match &record.outcome {
            FeedbackOutcome::Waiting { reason } => {
                assert!(
                    reason.contains("finite_coordinates"),
                    "waiting reason must name the blocking check: {reason}"
                );
            }
            other => panic!("expected Waiting, got {other:?}"),
        }
        assert_eq!(record.interventions, 1);
        assert_eq!(record.accepted_revision, None);
        assert_eq!(record.cycles.len(), 1);
        assert!(matches!(
            record.cycles[0].outcome,
            CycleOutcome::AwaitingUser { .. }
        ));
    }

    #[test]
    fn a1_inconclusive_inspection_is_recorded_and_never_a_pass() {
        // The inspector reports an inconclusive verdict every cycle; the
        // numerical gate alone decides (here: cycle 2 passes).
        let mut executor = ScriptedExecutor::new(vec![
            Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
            Ok(execution("rev-2", cube_measurements([1.0, 1.0, 1.0]))),
        ]);
        let mut inspector = CountingInspector::new(true);
        let policy = DimensionPolicy::new("size_m");
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(3)
                .expect("valid config")
                .with_max_inferences(2),
            &cube_plan(),
            &action(1.2),
            &mut executor,
            Some(&mut inspector),
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        assert!(matches!(record.outcome, FeedbackOutcome::Completed { .. }));
        assert_eq!(record.inferences_used, 2);
        for cycle in &record.cycles {
            let inspection = cycle.inspection.as_ref().expect("inspection ran");
            assert!(inspection.inconclusive.is_some());
        }
        assert!(
            record
                .findings
                .iter()
                .any(|finding| finding.contains("inconclusive"))
        );
    }

    // -- A2: budgets, repetition, regression, failed checks -----------------

    #[test]
    fn a2_iteration_budget_exhaustion_stops_incomplete() {
        // Both cycles fail (1.2 m then 1.1 m against 1.0 m); the second
        // correction cannot be scheduled → IterationsExhausted.
        let mut executor = ScriptedExecutor::new(vec![
            Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
            Ok(execution("rev-2", cube_measurements([1.1, 1.1, 1.1]))),
        ]);
        let policy = DimensionPolicy::new("size_m");
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(2).expect("valid config"),
            &cube_plan(),
            &action(1.2),
            &mut executor,
            None::<&mut CountingInspector>,
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        assert_eq!(
            record.outcome,
            FeedbackOutcome::Incomplete {
                reason: IncompleteReason::IterationsExhausted { used: 2 },
            }
        );
        assert_eq!(executor.executed.len(), 2);
        // The last cycle recorded its (unscheduled) proposal as a stop.
        assert!(matches!(
            record.cycles[1].outcome,
            CycleOutcome::Stopped { .. }
        ));
        assert!(record.cycles[1].proposal.is_some());
    }

    #[test]
    fn a2_runtime_budget_exhaustion_stops_incomplete() {
        let clock = FakeClock::default();
        let mut executor = ScriptedExecutor::new(vec![
            Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
            Ok(execution("rev-2", cube_measurements([1.0, 1.0, 1.0]))),
        ])
        .with_hook({
            let clock = clock.clone();
            move |_action| clock.advance(150)
        });
        let policy = DimensionPolicy::new("size_m");
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(3)
                .expect("valid config")
                .with_max_runtime(Duration::from_millis(100)),
            &cube_plan(),
            &action(1.2),
            &mut executor,
            None::<&mut CountingInspector>,
            &policy,
            &cancel_token(),
            &clock,
        )
        .expect("loop must run");

        assert_eq!(
            record.outcome,
            FeedbackOutcome::Incomplete {
                reason: IncompleteReason::RuntimeExhausted {
                    elapsed_millis: 150
                },
            }
        );
        // Only the first cycle ran; the second was stopped at the boundary.
        assert_eq!(executor.executed.len(), 1);
    }

    #[test]
    fn a2_repeated_action_stops_incomplete() {
        // A policy that always proposes the same action: cycle 2 executes
        // it, cycle 3 would repeat the fingerprint → stop before execution.
        let fixed = action(0.8);
        let mut executor = ScriptedExecutor::new(vec![
            Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
            Ok(execution("rev-2", cube_measurements([0.8, 0.8, 0.8]))),
        ]);
        let policy = FixedPolicy { action: fixed };
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(5).expect("valid config"),
            &cube_plan(),
            &action(1.2),
            &mut executor,
            None::<&mut CountingInspector>,
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        assert!(matches!(
            record.outcome,
            FeedbackOutcome::Incomplete {
                reason: IncompleteReason::RepeatedAction { .. }
            }
        ));
        // The repeated action was never executed a second time.
        assert_eq!(executor.executed.len(), 2);
    }

    #[test]
    fn a2_regressing_change_stops_and_keeps_the_best() {
        // Cycle 1 passes 2 of 3 required checks; the "correction" makes it
        // worse (non-finite mesh) → stop, best kept, nothing promoted.
        let mut executor = ScriptedExecutor::new(vec![
            Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
            Ok(execution("rev-2", nonfinite_measurements())),
        ]);
        let policy = DimensionPolicy::new("size_m");
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(3).expect("valid config"),
            &cube_plan(),
            &action(1.2),
            &mut executor,
            None::<&mut CountingInspector>,
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        assert_eq!(
            record.outcome,
            FeedbackOutcome::Incomplete {
                reason: IncompleteReason::RegressingChange {
                    best_required_passes: 2,
                    current_required_passes: 0,
                },
            }
        );
        assert_eq!(record.best_required_passes, 2);
        assert_eq!(record.accepted_revision, None);
        assert!(matches!(
            record.cycles[1].outcome,
            CycleOutcome::Stopped { .. }
        ));
    }

    #[test]
    fn a2_execution_failure_is_incomplete_with_reason() {
        let mut executor = ScriptedExecutor::new(vec![Err(FeedbackError::StageFailure {
            stage: "execution".to_owned(),
            detail: "blender crashed".to_owned(),
        })]);
        let policy = DimensionPolicy::new("size_m");
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(3).expect("valid config"),
            &cube_plan(),
            &action(1.0),
            &mut executor,
            None::<&mut CountingInspector>,
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        assert_eq!(
            record.outcome,
            FeedbackOutcome::Incomplete {
                reason: IncompleteReason::ExecutionFailed {
                    detail: "execution stage failed: blender crashed".to_owned(),
                },
            }
        );
        assert!(
            record
                .findings
                .iter()
                .any(|finding| finding.contains("blender crashed"))
        );
    }

    #[test]
    fn a2_failed_required_check_without_correction_waits() {
        // The numerical gate rejects and the policy declines → Waiting
        // (the loop never promotes a failing revision and never guesses).
        let mut executor = ScriptedExecutor::new(vec![Ok(execution(
            "rev-1",
            cube_measurements([1.2, 1.2, 1.2]),
        ))]);
        let policy = NeverPolicy;
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(3).expect("valid config"),
            &cube_plan(),
            &action(1.2),
            &mut executor,
            None::<&mut CountingInspector>,
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        assert!(matches!(record.outcome, FeedbackOutcome::Waiting { .. }));
        assert_eq!(record.interventions, 1);
        assert_eq!(record.accepted_revision, None);
    }

    #[test]
    fn a2_inference_budget_caps_inspection_calls() {
        let mut executor = ScriptedExecutor::new(vec![
            Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
            Ok(execution("rev-2", cube_measurements([1.1, 1.1, 1.1]))),
            Ok(execution("rev-3", cube_measurements([1.05, 1.05, 1.05]))),
        ]);
        let mut inspector = CountingInspector::new(false);
        let policy = DimensionPolicy::new("size_m");
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(3)
                .expect("valid config")
                .with_max_inferences(1),
            &cube_plan(),
            &action(1.2),
            &mut executor,
            Some(&mut inspector),
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        assert_eq!(inspector.calls, 1, "inference budget must cap inspections");
        assert_eq!(record.inferences_used, 1);
        assert!(
            record
                .findings
                .iter()
                .any(|finding| finding.contains("inference budget exhausted"))
        );
        assert!(matches!(
            record.outcome,
            FeedbackOutcome::Incomplete {
                reason: IncompleteReason::IterationsExhausted { .. }
            }
        ));
    }

    #[test]
    fn cancellation_before_a_cycle_yields_cancelled() {
        let token = cancel_token();
        let mut executor = ScriptedExecutor::new(vec![
            Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
            Ok(execution("rev-2", cube_measurements([1.0, 1.0, 1.0]))),
        ])
        .with_hook({
            let token = token.clone();
            move |_action| token.cancel()
        });
        let policy = DimensionPolicy::new("size_m");
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(3).expect("valid config"),
            &cube_plan(),
            &action(1.2),
            &mut executor,
            None::<&mut CountingInspector>,
            &policy,
            &token,
            &SystemClock::new(),
        )
        .expect("loop must run");

        assert!(matches!(record.outcome, FeedbackOutcome::Cancelled { .. }));
        assert_eq!(executor.executed.len(), 1);
        assert_eq!(record.cycles.len(), 1);
    }

    #[test]
    fn immediate_pass_completes_in_one_cycle() {
        let mut executor = ScriptedExecutor::new(vec![Ok(execution(
            "rev-1",
            cube_measurements([1.0, 1.0, 1.0]),
        ))]);
        let policy = DimensionPolicy::new("size_m");
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(3).expect("valid config"),
            &cube_plan(),
            &action(1.0),
            &mut executor,
            None::<&mut CountingInspector>,
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        assert_eq!(
            record.outcome,
            FeedbackOutcome::Completed {
                accepted_revision: RevisionId::new("rev-1").expect("valid revision id"),
                iterations: 1,
            }
        );
        assert_eq!(executor.executed.len(), 1);
    }

    #[test]
    fn model_findings_cannot_override_the_promotion_gate() {
        // The inspector says "no visual discrepancy" (a finding), but the
        // required checks fail and no correction is derivable → Waiting,
        // never Completed (DESIGN.md 10.2; scope boundary).
        let mut executor = ScriptedExecutor::new(vec![
            Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
            Ok(execution("rev-2", cube_measurements([1.15, 1.15, 1.15]))),
        ]);
        let mut inspector = CountingInspector::new(false);
        let policy = NeverPolicy;
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(2)
                .expect("valid config")
                .with_max_inferences(2),
            &cube_plan(),
            &action(1.2),
            &mut executor,
            Some(&mut inspector),
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        assert!(matches!(record.outcome, FeedbackOutcome::Waiting { .. }));
        assert_eq!(record.accepted_revision, None);
        assert!(
            record
                .findings
                .iter()
                .any(|finding| finding.contains("no visual discrepancy"))
        );
    }

    #[test]
    fn config_validation_rejects_zero_budgets() {
        assert!(FeedbackConfig::try_new(0).is_err());
        let config = FeedbackConfig::try_new(2).expect("valid");
        assert!(config.with_max_inferences(0).validate().is_err());
    }

    // -- record persistence --------------------------------------------------

    #[test]
    fn record_round_trips_through_the_project_store() {
        let temp = TempDir::new("persist");
        let store = ProjectStore::init(
            temp.path(),
            ProjectId::new("project-001").expect("valid project id"),
            "LM-014 test",
        )
        .expect("store init");

        let mut executor = ScriptedExecutor::new(vec![
            Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
            Ok(execution("rev-2", cube_measurements([1.0, 1.0, 1.0]))),
        ]);
        let policy = DimensionPolicy::new("size_m");
        let record = FeedbackLoop::run(
            run_id(),
            &FeedbackConfig::try_new(3)
                .expect("valid config")
                .with_max_runtime(Duration::from_secs(30)),
            &cube_plan(),
            &action(1.2),
            &mut executor,
            None::<&mut CountingInspector>,
            &policy,
            &cancel_token(),
            &SystemClock::new(),
        )
        .expect("loop must run");

        store
            .save_feedback_record(&record)
            .expect("record must save");
        let loaded = store
            .load_feedback_record(&run_id())
            .expect("record must load");
        assert_eq!(loaded, record);

        // The document lives at feedback/<run_id>/record.json.
        let path = temp
            .path()
            .join("feedback")
            .join("run-001")
            .join("record.json");
        assert!(
            path.exists(),
            "record file must exist at {}",
            path.display()
        );
        let text = fs::read_to_string(&path).expect("record must be readable");
        let value: serde_json::Value = serde_json::from_str(&text).expect("valid JSON");
        assert_eq!(value["run_id"], "run-001");
        assert_eq!(value["outcome"]["kind"], "completed");
        assert_eq!(value["accepted_revision"], "rev-2");
        // Unused optionals stay out of the document.
        assert!(value.get("config").is_some());
        assert_eq!(value["config"]["max_iterations"], 3);

        // Loading an unknown run is a clear NotFound.
        let missing = RunId::new("run-404").expect("valid run id");
        assert!(store.load_feedback_record(&missing).is_err());
    }

    #[test]
    fn unsafe_run_ids_are_rejected_by_storage() {
        // Token-level validation rejects empty ids and whitespace...
        assert!(RunId::new("").is_err());
        assert!(RunId::new("with space").is_err());

        // ...but path separators pass the token rules; the storage layer's
        // stem check is the path-security boundary (LM-003 pattern).
        let temp = TempDir::new("unsafe-id");
        let store = ProjectStore::init(
            temp.path(),
            ProjectId::new("project-001").expect("valid project id"),
            "LM-014 test",
        )
        .expect("store init");
        let record = FeedbackRecord {
            contract_version: CONTRACT_VERSION,
            run_id: RunId::new("../escape").expect("token rules allow separators"),
            config: FeedbackConfig::try_new(1).expect("valid config"),
            outcome: FeedbackOutcome::Cancelled {
                detail: "test".to_owned(),
            },
            cycles: Vec::new(),
            findings: Vec::new(),
            interventions: 0,
            inferences_used: 0,
            accepted_revision: None,
            best_required_passes: 0,
        };
        let error = store
            .save_feedback_record(&record)
            .expect_err("path escape must be rejected");
        assert!(matches!(
            error,
            crate::storage::StorageError::PathEscape { .. }
        ));
    }

    #[test]
    fn fingerprints_differ_on_arguments_and_match_on_identical_actions() {
        let a = action(1.0);
        let b = action(1.0);
        let c = action(2.0);
        assert_eq!(action_fingerprint(&a), action_fingerprint(&b));
        assert_ne!(action_fingerprint(&a), action_fingerprint(&c));
        assert!(action_fingerprint(&a).starts_with("mesh.create_cube@v0:"));
    }

    #[test]
    fn dimension_policy_declines_without_usable_evidence() {
        // No dimensions result at all → decline.
        let report = CheckReport {
            object_id: ObjectId::new("fixture").expect("valid object id"),
            results: Vec::new(),
            topology: None,
        };
        assert!(
            DimensionPolicy::new("size_m")
                .propose(&report, &action(1.0))
                .is_none()
        );
    }
}
