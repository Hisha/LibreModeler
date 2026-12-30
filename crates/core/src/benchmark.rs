//! LM-018 benchmark specification, generalization checks and reporting
//! (DESIGN.md 10.4, 14, 15 M3, 16).
//!
//! The module owns the **versioned benchmark specification** for the
//! hard-surface acceptance scenario: a stepped-housing fixture *family*
//! (an original fixture plus held-out variations), each with explicit
//! feature dimensions, view alignment and acceptance thresholds, and an
//! ordered list of **general** operations that compose it. The
//! specification is defined *before* any evaluation runs (DESIGN.md 16), so
//! the trial count, baseline, guided definition, model settings and scoring
//! are versioned data rather than hardcoded decisions.
//!
//! Three properties are central and checked here:
//!
//! - **Generalization (A2)**: [`check_generalization`] proves that every
//!   fixture — original *and* held-out — composes only from the fixed
//!   general operation registry, and that held-out variations introduce no
//!   operation the original does not already use. A held-out variation that
//!   needed a special-purpose operation would fail this check, so the
//!   benchmark cannot silently encode one.
//! - **Acceptance**: [`evaluate_acceptance`] decides a measured geometry
//!   against a fixture's acceptance thresholds (bounds, dimensions, closed
//!   solid, connected components) within the declared tolerance.
//! - **Honest reporting (R3/R4)**: [`TrialRecord`] captures completion,
//!   achieved dimensions, visual findings, corrections, elapsed time and
//!   human interventions per trial; [`BenchmarkReport`] publishes failures
//!   and limitations alongside successful results.
//!
//! Scope boundary (assignment): no claim of universal reconstruction based
//! on a single fixture — the specification carries a fixture *family*, and
//! the deterministic suite here uses *controlled* measurements; real
//! geometry is evidenced by the real-Blender suite and the model-in-the-loop
//! behaviour by the env-gated live evaluation (separate tiers, DESIGN.md
//! 14.1).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::checks::GeometryMeasurements;
use crate::error::ContractError;

/// The schema version this module reads. Bumping it is a contract change
/// (docs/contract-compatibility.md); the bundled fixture spec is v1.
pub const BENCHMARK_SCHEMA_VERSION: u32 = 1;

/// Loads and validates the versioned benchmark specification at `path`.
///
/// # Errors
///
/// Returns [`ContractError`] when the file cannot be read, the JSON is
/// malformed, or the specification fails [`BenchmarkSpec::validate`].
pub fn load_spec(path: &Path) -> Result<BenchmarkSpec, ContractError> {
    let text = fs::read_to_string(path).map_err(|error| {
        ContractError::internal_fault(format!(
            "cannot read benchmark spec {}: {error}",
            path.display()
        ))
    })?;
    let spec: BenchmarkSpec = serde_json::from_str(&text).map_err(|error| {
        ContractError::invalid_field("spec", format!("malformed benchmark spec: {error}"))
    })?;
    spec.validate()?;
    Ok(spec)
}

// ---------------------------------------------------------------------------
// Specification types
// ---------------------------------------------------------------------------

/// The versioned benchmark specification (DESIGN.md 16).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkSpec {
    /// Schema version this document is written against.
    pub schema_version: u32,
    /// Stable benchmark identifier.
    pub spec_id: String,
    /// Human-readable specification version (e.g. `"1.0.0"`).
    pub spec_version: String,
    /// The fixture family label (e.g. `"stepped_housing"`).
    pub fixture_family: String,
    /// Free-text description of the family and its generalization intent.
    pub description: String,
    /// Length unit for every dimension in the document (must be `meters`).
    pub units: String,
    /// Free-text tolerance convention note.
    pub tolerance_convention: String,
    /// The fixed general operation registry every fixture must compose from.
    pub general_operations: Vec<String>,
    /// View alignment and render settings shared by the family.
    pub view_alignment: ViewAlignment,
    /// The pre-defined trial protocol (counts, arms, settings, scoring).
    pub trial_protocol: TrialProtocol,
    /// The fixture family: one original plus one or more held-out variations.
    pub fixtures: Vec<FixtureSpec>,
}

impl BenchmarkSpec {
    /// Validates the whole specification, failing closed on any defect.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] / [`ContractError::NonFiniteNumber`]
    /// describing the first defect found (field paths are relative to the
    /// document root).
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.schema_version != BENCHMARK_SCHEMA_VERSION {
            return Err(ContractError::unsupported_version(
                "benchmark_spec",
                self.schema_version,
                BENCHMARK_SCHEMA_VERSION,
            ));
        }
        if self.spec_id.trim().is_empty() {
            return Err(ContractError::invalid_field("spec_id", "must not be empty"));
        }
        if self.spec_version.trim().is_empty() {
            return Err(ContractError::invalid_field(
                "spec_version",
                "must not be empty",
            ));
        }
        if self.fixture_family.trim().is_empty() {
            return Err(ContractError::invalid_field(
                "fixture_family",
                "must not be empty",
            ));
        }
        if self.units != "meters" {
            return Err(ContractError::invalid_field(
                "units",
                format!("expected 'meters', got '{}'", self.units),
            ));
        }
        if self.general_operations.is_empty() {
            return Err(ContractError::invalid_field(
                "general_operations",
                "must list at least one operation",
            ));
        }
        let registry: BTreeSet<String> = self.general_operations.iter().cloned().collect();
        if registry.len() != self.general_operations.len() {
            return Err(ContractError::invalid_field(
                "general_operations",
                "contains duplicate entries",
            ));
        }
        self.view_alignment.validate()?;
        self.trial_protocol.validate()?;
        if self.fixtures.is_empty() {
            return Err(ContractError::invalid_field(
                "fixtures",
                "must contain at least one fixture",
            ));
        }
        let mut seen_ids: BTreeSet<&str> = BTreeSet::new();
        let mut originals = 0usize;
        for fixture in &self.fixtures {
            if !seen_ids.insert(fixture.id.as_str()) {
                return Err(ContractError::invalid_field(
                    "fixtures",
                    format!("duplicate fixture id '{}'", fixture.id),
                ));
            }
            fixture.validate(&registry)?;
            if fixture.role == FixtureRole::Original {
                originals += 1;
            }
        }
        if originals == 0 {
            return Err(ContractError::invalid_field(
                "fixtures",
                "the family must contain exactly one original fixture as its reference",
            ));
        }
        Ok(())
    }

    /// Returns the fixture with the given id, if present.
    #[must_use]
    pub fn fixture(&self, id: &str) -> Option<&FixtureSpec> {
        self.fixtures.iter().find(|fixture| fixture.id == id)
    }
}

/// View alignment and render settings shared by the fixture family
/// (DESIGN.md 6.3: alignment is a documented precondition).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewAlignment {
    /// The view labels rendered for inspection (e.g. `front`, `top`).
    pub views: Vec<String>,
    /// Free-text projection description.
    pub projection: String,
    /// Free-text frame/coordinate convention.
    pub frame: String,
    /// Render width in pixels.
    pub render_width_px: u32,
    /// Render height in pixels.
    pub render_height_px: u32,
    /// Free-text alignment note.
    pub alignment_note: String,
}

impl ViewAlignment {
    fn validate(&self) -> Result<(), ContractError> {
        if self.views.is_empty() {
            return Err(ContractError::invalid_field(
                "view_alignment.views",
                "must not be empty",
            ));
        }
        if self.render_width_px == 0 || self.render_height_px == 0 {
            return Err(ContractError::invalid_field(
                "view_alignment",
                "render dimensions must be positive",
            ));
        }
        Ok(())
    }
}

/// The pre-defined trial protocol: what is measured, how many trials, which
/// arms and under which model settings, and how results are scored. Defined
/// before any evaluation runs (assignment requirement 2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrialProtocol {
    /// Minimum number of trials per fixture (DESIGN.md 16: "minimum trial
    /// count").
    pub min_trials_per_fixture: u32,
    /// The documented no-provider baseline arm.
    pub baseline: ArmDefinition,
    /// The guided (model-in-the-loop) arm.
    pub guided: ArmDefinition,
    /// How the live model endpoint is configured (environment-sourced).
    pub model_settings: ModelSettings,
    /// The scoring rules.
    pub scoring: Scoring,
}

impl TrialProtocol {
    fn validate(&self) -> Result<(), ContractError> {
        if self.min_trials_per_fixture < 1 {
            return Err(ContractError::invalid_field(
                "trial_protocol.min_trials_per_fixture",
                "must be at least 1",
            ));
        }
        self.baseline.validate("trial_protocol.baseline")?;
        self.guided.validate("trial_protocol.guided")?;
        self.model_settings.validate()?;
        self.scoring.validate()?;
        Ok(())
    }
}

/// One evaluation arm (baseline or guided).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArmDefinition {
    /// Stable arm identifier.
    pub id: String,
    /// Free-text description of what the arm does.
    pub description: String,
    /// Bounded feedback-loop cycles, when the arm runs a feedback loop.
    #[serde(default)]
    pub max_cycles: Option<u32>,
    /// Bounded live inferences, when the arm runs a feedback loop.
    #[serde(default)]
    pub max_inferences: Option<u32>,
}

impl ArmDefinition {
    fn validate(&self, path: &str) -> Result<(), ContractError> {
        if self.id.trim().is_empty() {
            return Err(ContractError::invalid_field(
                format!("{path}.id"),
                "must not be empty",
            ));
        }
        if let (Some(cycles), Some(inferences)) = (self.max_cycles, self.max_inferences)
            && (cycles == 0 || inferences == 0)
        {
            return Err(ContractError::invalid_field(
                format!("{path}.max_cycles/max_inferences"),
                "budgets must be positive when set",
            ));
        }
        Ok(())
    }
}

/// How the live model endpoint is configured. Endpoint configuration is
/// environment-sourced and never committed (assignment evidence rules).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelSettings {
    /// Where the settings come from (must be `environment`).
    pub source: String,
    /// Environment variables that must be set to run the live arm.
    pub required_env: Vec<String>,
    /// Optional environment variables.
    pub optional_env: Vec<String>,
    /// Free-text note.
    pub note: String,
}

impl ModelSettings {
    fn validate(&self) -> Result<(), ContractError> {
        if self.source != "environment" {
            return Err(ContractError::invalid_field(
                "trial_protocol.model_settings.source",
                format!("expected 'environment', got '{}'", self.source),
            ));
        }
        if self.required_env.is_empty() {
            return Err(ContractError::invalid_field(
                "trial_protocol.model_settings.required_env",
                "must name at least one environment variable",
            ));
        }
        Ok(())
    }
}

/// The scoring rules (DESIGN.md 10.4: quality, completion rate, iterations,
/// time and intervention count).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Scoring {
    /// What makes a trial pass.
    pub pass: String,
    /// How the completion rate is defined.
    pub completion_rate: String,
    /// How iterations are counted.
    pub iterations: String,
    /// How interventions are counted.
    pub interventions: String,
    /// What the report publishes.
    pub report: String,
}

impl Scoring {
    fn validate(&self) -> Result<(), ContractError> {
        for (field, value) in [
            ("pass", &self.pass),
            ("completion_rate", &self.completion_rate),
            ("iterations", &self.iterations),
            ("interventions", &self.interventions),
            ("report", &self.report),
        ] {
            if value.trim().is_empty() {
                return Err(ContractError::invalid_field(
                    format!("trial_protocol.scoring.{field}"),
                    "must not be empty",
                ));
            }
        }
        Ok(())
    }
}

/// Whether a fixture is the family reference or a held-out variation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FixtureRole {
    /// The reference fixture the family is defined against.
    Original,
    /// A variation whose dimensions/arrangement were not hardcoded.
    Heldout,
}

/// One fixture in the family: declared dimensions, acceptance thresholds and
/// the ordered general-operation plan that composes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixtureSpec {
    /// Stable fixture identifier (unique within the family).
    pub id: String,
    /// Whether this is the original reference or a held-out variation.
    pub role: FixtureRole,
    /// Free-text description of the variation.
    pub description: String,
    /// Named feature dimensions (meters). Must include
    /// `overall_dimensions_m` as a three-element finite vector.
    pub dimensions: serde_json::Map<String, serde_json::Value>,
    /// The acceptance thresholds the built geometry must meet.
    pub acceptance: AcceptanceThresholds,
    /// The ordered general operations that compose the fixture.
    pub operations: Vec<OperationStep>,
}

impl FixtureSpec {
    fn validate(&self, registry: &BTreeSet<String>) -> Result<(), ContractError> {
        if self.id.trim().is_empty() {
            return Err(ContractError::invalid_field(
                "fixtures.id",
                "must not be empty",
            ));
        }
        if self.dimensions.is_empty() {
            return Err(ContractError::invalid_field(
                format!("fixtures.{}.dimensions", self.id),
                "must declare at least one feature dimension",
            ));
        }
        validate_dimension_map(
            &self.dimensions,
            &format!("fixtures.{}.dimensions", self.id),
        )?;
        self.acceptance
            .validate(&format!("fixtures.{}.acceptance", self.id))?;
        // The declared overall dimensions must agree with the acceptance
        // extents (a single consistent source of truth for the envelope).
        if let Some(overall) = self.dimensions.get("overall_dimensions_m") {
            let overall = require_vector3(overall, "overall_dimensions_m")?;
            let derived = [
                self.acceptance.bounds_max_m[0] - self.acceptance.bounds_min_m[0],
                self.acceptance.bounds_max_m[1] - self.acceptance.bounds_min_m[1],
                self.acceptance.bounds_max_m[2] - self.acceptance.bounds_min_m[2],
            ];
            for axis in 0..3 {
                if (overall[axis] - derived[axis]).abs() > 1e-9 {
                    return Err(ContractError::invalid_field(
                        format!("fixtures.{}.dimensions.overall_dimensions_m", self.id),
                        format!(
                            "declared overall extent {} disagrees with acceptance extents {}",
                            overall[axis], derived[axis]
                        ),
                    ));
                }
            }
        }
        if self.operations.is_empty() {
            return Err(ContractError::invalid_field(
                format!("fixtures.{}.operations", self.id),
                "must list at least one operation",
            ));
        }
        for (index, step) in self.operations.iter().enumerate() {
            step.validate(
                registry,
                &format!("fixtures.{}.operations[{index}]", self.id),
            )?;
        }
        Ok(())
    }
}

/// Acceptance thresholds a built fixture must meet (the pass criteria).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AcceptanceThresholds {
    /// Expected world-space minimum corner (meters).
    pub bounds_min_m: [f64; 3],
    /// Expected world-space maximum corner (meters).
    pub bounds_max_m: [f64; 3],
    /// Expected world-space extents (meters).
    pub dimensions_m: [f64; 3],
    /// Whether the solid must be closed (watertight).
    pub closed_solid: bool,
    /// Expected number of connected components.
    pub expected_connected_components: u32,
    /// Comparison tolerance (meters).
    pub tolerance_m: f64,
}

impl AcceptanceThresholds {
    fn validate(&self, path: &str) -> Result<(), ContractError> {
        for (field, value) in [
            ("bounds_min_m", self.bounds_min_m),
            ("bounds_max_m", self.bounds_max_m),
            ("dimensions_m", self.dimensions_m),
        ] {
            for (axis, component) in value.iter().enumerate() {
                if !component.is_finite() {
                    return Err(ContractError::non_finite(format!("{path}.{field}[{axis}]")));
                }
            }
        }
        for axis in 0..3 {
            if self.bounds_min_m[axis] > self.bounds_max_m[axis] {
                return Err(ContractError::invalid_field(
                    format!("{path}.bounds_min_m[{axis}]"),
                    "bounds_min must be <= bounds_max",
                ));
            }
            let derived = self.bounds_max_m[axis] - self.bounds_min_m[axis];
            if (derived - self.dimensions_m[axis]).abs() > 1e-9 {
                return Err(ContractError::invalid_field(
                    format!("{path}.dimensions_m[{axis}]"),
                    format!(
                        "extent {} disagrees with bounds extent {derived}",
                        self.dimensions_m[axis]
                    ),
                ));
            }
            if self.dimensions_m[axis] <= 0.0 {
                return Err(ContractError::invalid_field(
                    format!("{path}.dimensions_m[{axis}]"),
                    "extents must be positive",
                ));
            }
        }
        if !self.tolerance_m.is_finite() || self.tolerance_m <= 0.0 {
            return Err(ContractError::invalid_field(
                format!("{path}.tolerance_m"),
                "tolerance must be a positive finite number",
            ));
        }
        Ok(())
    }
}

/// One step of a fixture's operation plan. The `op` name must belong to the
/// general registry; `object_id`/`target_id`/`operand_ids` identify the
/// affected objects and `args` carries the operation-specific arguments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationStep {
    /// The general operation name (must be in the registry).
    pub op: String,
    /// The primary object the step acts on (create/transform/array/inspect).
    #[serde(default)]
    pub object_id: Option<String>,
    /// The boolean target object.
    #[serde(default)]
    pub target_id: Option<String>,
    /// The boolean operand objects.
    #[serde(default)]
    pub operand_ids: Vec<String>,
    /// Operation-specific arguments (a JSON object).
    pub args: serde_json::Value,
}

impl OperationStep {
    fn validate(&self, registry: &BTreeSet<String>, path: &str) -> Result<(), ContractError> {
        if !registry.contains(&self.op) {
            return Err(ContractError::invalid_field(
                format!("{path}.op"),
                format!(
                    "'{}' is not a general operation; special-purpose operations are not allowed in a benchmark fixture",
                    self.op
                ),
            ));
        }
        if !self.args.is_object() {
            return Err(ContractError::invalid_field(
                format!("{path}.args"),
                "must be a JSON object",
            ));
        }
        // Every step must name at least one object it acts on.
        if self.object_id.is_none() && self.target_id.is_none() {
            return Err(ContractError::invalid_field(
                path,
                "must name an object_id or target_id",
            ));
        }
        Ok(())
    }
}

/// Validates that every value in a dimensions map is a finite scalar or a
/// finite vector of scalars (catching NaN/inf early). JSON integers and
/// floats are both accepted via [`serde_json::Number::as_f64`].
fn validate_dimension_map(
    dimensions: &serde_json::Map<String, serde_json::Value>,
    path: &str,
) -> Result<(), ContractError> {
    for (key, value) in dimensions {
        match value {
            serde_json::Value::Number(number) => match number.as_f64() {
                Some(component) if component.is_finite() => {}
                _ => return Err(ContractError::non_finite(format!("{path}.{key}"))),
            },
            serde_json::Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    let Some(number) = item.as_f64() else {
                        return Err(ContractError::invalid_field(
                            format!("{path}.{key}[{index}]"),
                            "must be a finite number",
                        ));
                    };
                    if !number.is_finite() {
                        return Err(ContractError::non_finite(format!("{path}.{key}[{index}]")));
                    }
                }
            }
            other => {
                return Err(ContractError::invalid_field(
                    format!("{path}.{key}"),
                    format!("expected a number or number array, got {other}"),
                ));
            }
        }
    }
    Ok(())
}

/// Requires a three-element finite vector value.
fn require_vector3(value: &serde_json::Value, field: &str) -> Result<[f64; 3], ContractError> {
    let Some(items) = value.as_array() else {
        return Err(ContractError::invalid_field(
            field,
            "must be a three-element array",
        ));
    };
    if items.len() != 3 {
        return Err(ContractError::invalid_field(
            field,
            "must have exactly three elements",
        ));
    }
    let mut out = [0.0; 3];
    for (axis, item) in items.iter().enumerate() {
        let Some(number) = item.as_f64() else {
            return Err(ContractError::invalid_field(
                format!("{field}[{axis}]"),
                "must be a finite number",
            ));
        };
        if !number.is_finite() {
            return Err(ContractError::non_finite(format!("{field}[{axis}]")));
        }
        out[axis] = number;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Generalization check (acceptance criterion A2)
// ---------------------------------------------------------------------------

/// The result of the structural generalization check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeneralizationReport {
    /// Whether every operation of every fixture is in the general registry.
    pub all_operations_general: bool,
    /// Operation names used by fixtures but absent from the registry.
    pub unknown_operations: Vec<String>,
    /// Whether any held-out fixture introduces an operation the original
    /// fixtures do not use (a special-purpose operation would show up here).
    pub heldout_introduces_new_operations: bool,
    /// Operation names introduced only by held-out fixtures.
    pub new_heldout_operations: Vec<String>,
    /// The overall verdict: true when no special-purpose operation is needed.
    pub generalization_holds: bool,
}

impl GeneralizationReport {
    /// A one-line human-readable summary.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "generalization_holds={} unknown_operations={} heldout_new_operations={}",
            self.generalization_holds,
            self.unknown_operations.len(),
            self.new_heldout_operations.len()
        )
    }
}

/// Proves structurally that the fixture family generalizes: every fixture
/// (original and held-out) composes only from the general operation registry,
/// and held-out variations introduce no operation the original does not
/// already use (assignment acceptance criterion A2).
#[must_use]
pub fn check_generalization(spec: &BenchmarkSpec) -> GeneralizationReport {
    let registry: BTreeSet<String> = spec.general_operations.iter().cloned().collect();
    let mut unknown_operations: BTreeSet<String> = BTreeSet::new();
    let mut original_ops: BTreeSet<String> = BTreeSet::new();
    let mut heldout_ops: BTreeSet<String> = BTreeSet::new();

    for fixture in &spec.fixtures {
        for step in &fixture.operations {
            if !registry.contains(&step.op) {
                unknown_operations.insert(step.op.clone());
            }
            if fixture.role == FixtureRole::Original {
                original_ops.insert(step.op.clone());
            } else {
                heldout_ops.insert(step.op.clone());
            }
        }
    }

    // A held-out operation is "new" when no original fixture uses it. This is
    // the special-purpose-operation detector: a variation that needed an
    // operation outside the original's vocabulary would list it here.
    let new_heldout_operations: Vec<String> =
        heldout_ops.difference(&original_ops).cloned().collect();

    let all_operations_general = unknown_operations.is_empty();
    let heldout_introduces_new_operations = !new_heldout_operations.is_empty();
    GeneralizationReport {
        all_operations_general,
        unknown_operations: unknown_operations.into_iter().collect(),
        heldout_introduces_new_operations,
        new_heldout_operations,
        generalization_holds: all_operations_general && !heldout_introduces_new_operations,
    }
}

// ---------------------------------------------------------------------------
// Acceptance evaluation
// ---------------------------------------------------------------------------

/// A neutral measured-geometry record the acceptance thresholds are decided
/// against. The real-Blender suite fills it from a bridge inspection; the
/// deterministic suite fills it from controlled data.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MeasuredGeometry {
    /// Measured world-space minimum corner (meters).
    pub bounds_min_m: [f64; 3],
    /// Measured world-space maximum corner (meters).
    pub bounds_max_m: [f64; 3],
    /// Whether the measured solid is closed (watertight).
    pub closed_solid: bool,
    /// Measured connected-component count.
    pub connected_component_count: u32,
}

impl MeasuredGeometry {
    /// Builds a measurement record from bridge [`GeometryMeasurements`],
    /// returning `None` when the bounds are not finite (the caller treats a
    /// `None` as a failed inspection).
    #[must_use]
    pub fn from_measurements(measurements: &GeometryMeasurements) -> Option<Self> {
        let bounds_min_m = measurements.bounds_min_m?;
        let bounds_max_m = measurements.bounds_max_m?;
        if !bounds_min_m
            .iter()
            .chain(bounds_max_m.iter())
            .all(|value| value.is_finite())
        {
            return None;
        }
        let closed_solid = measurements.boundary_edge_count == 0
            && measurements.nonmanifold_edge_count == 0
            && measurements.loose_edge_count == 0
            && measurements.nonfinite_coordinate_count == 0;
        let Ok(connected_component_count) = u32::try_from(measurements.connected_component_count)
        else {
            // A component count beyond u32 cannot be represented in the
            // acceptance contract; fail the inspection rather than truncate.
            return None;
        };
        Some(Self {
            bounds_min_m,
            bounds_max_m,
            closed_solid,
            connected_component_count,
        })
    }

    /// The measured world-space extents (meters).
    #[must_use]
    pub fn dimensions_m(&self) -> [f64; 3] {
        [
            self.bounds_max_m[0] - self.bounds_min_m[0],
            self.bounds_max_m[1] - self.bounds_min_m[1],
            self.bounds_max_m[2] - self.bounds_min_m[2],
        ]
    }
}

/// One decided acceptance check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckOutcome {
    /// The check name (e.g. `"bounds_min"`, `"dimensions"`, `"closed_solid"`).
    pub name: String,
    /// Whether the check passed.
    pub passed: bool,
    /// Human-readable detail (measured vs expected).
    pub detail: String,
}

/// The outcome of evaluating a measured geometry against acceptance
/// thresholds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcceptanceOutcome {
    /// Whether every required check passed.
    pub passed: bool,
    /// The individual check outcomes, in evaluation order.
    pub checks: Vec<CheckOutcome>,
    /// The failure messages of the checks that did not pass.
    pub failures: Vec<String>,
}

/// Decides a measured geometry against a fixture's acceptance thresholds.
///
/// Bounds, dimensions, closed-solid and connected-component checks are all
/// required; a tolerance of [`AcceptanceThresholds::tolerance_m`] is applied
/// to the geometric comparisons (the LM-016 float32 convention).
#[must_use]
pub fn evaluate_acceptance(
    measured: &MeasuredGeometry,
    thresholds: &AcceptanceThresholds,
) -> AcceptanceOutcome {
    let tolerance = thresholds.tolerance_m;
    let mut checks: Vec<CheckOutcome> = Vec::new();

    let mut push = |name: &str, passed: bool, detail: String| {
        checks.push(CheckOutcome {
            name: name.to_owned(),
            passed,
            detail,
        });
    };

    let bounds_min_ok = vector_close(measured.bounds_min_m, thresholds.bounds_min_m, tolerance);
    push(
        "bounds_min",
        bounds_min_ok,
        format!(
            "measured {:?} vs expected {:?} (tolerance {tolerance})",
            measured.bounds_min_m, thresholds.bounds_min_m
        ),
    );
    let bounds_max_ok = vector_close(measured.bounds_max_m, thresholds.bounds_max_m, tolerance);
    push(
        "bounds_max",
        bounds_max_ok,
        format!(
            "measured {:?} vs expected {:?} (tolerance {tolerance})",
            measured.bounds_max_m, thresholds.bounds_max_m
        ),
    );
    let measured_dims = measured.dimensions_m();
    let dimensions_ok = vector_close(measured_dims, thresholds.dimensions_m, tolerance);
    push(
        "dimensions",
        dimensions_ok,
        format!(
            "measured {:?} vs expected {:?} (tolerance {tolerance})",
            measured_dims, thresholds.dimensions_m
        ),
    );
    if thresholds.closed_solid {
        push(
            "closed_solid",
            measured.closed_solid,
            format!(
                "measured closed_solid={} (required true)",
                measured.closed_solid
            ),
        );
    }
    let components_ok =
        measured.connected_component_count == thresholds.expected_connected_components;
    push(
        "connected_components",
        components_ok,
        format!(
            "measured {} vs expected {}",
            measured.connected_component_count, thresholds.expected_connected_components
        ),
    );

    let failures: Vec<String> = checks
        .iter()
        .filter(|check| !check.passed)
        .map(|check| format!("{}: {}", check.name, check.detail))
        .collect();
    let passed = failures.is_empty();
    AcceptanceOutcome {
        passed,
        checks,
        failures,
    }
}

/// Element-wise closeness within `tolerance`.
fn vector_close(actual: [f64; 3], expected: [f64; 3], tolerance: f64) -> bool {
    actual
        .iter()
        .zip(expected)
        .all(|(got, want)| (got - want).abs() <= tolerance)
}

// ---------------------------------------------------------------------------
// Trial records and the benchmark report (requirements 3 and 4)
// ---------------------------------------------------------------------------

/// One benchmark trial record: everything the evaluation must record
/// (assignment requirement 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrialRecord {
    /// The fixture this trial exercised.
    pub fixture_id: String,
    /// Whether the fixture is the original or a held-out variation.
    pub role: FixtureRole,
    /// The evaluation arm (`deterministic`, `baseline` or `guided`).
    pub arm: String,
    /// Trial ordinal within the fixture/arm (1-based).
    pub trial: u32,
    /// Whether the trial reached a terminal completed state.
    pub completed: bool,
    /// Achieved world-space extents (meters), when measured.
    pub achieved_dimensions_m: Option<[f64; 3]>,
    /// Achieved world-space bounds (meters), when measured.
    pub achieved_bounds_m: Option<([f64; 3], [f64; 3])>,
    /// Advisory visual findings from the inspector (empty for non-model arms;
    /// never decisive for promotion — DESIGN.md 10.2).
    pub visual_findings: Vec<String>,
    /// Number of corrections applied.
    pub corrections: u32,
    /// Elapsed wall-clock time for the trial, in milliseconds.
    pub elapsed_ms: u64,
    /// Number of human decision points (waiting outcomes).
    pub interventions: u32,
    /// Whether the trial passed its acceptance thresholds.
    pub passed: bool,
    /// Failure messages when the trial did not pass.
    pub failures: Vec<String>,
}

/// A recorded failure (assignment requirement 4: publish failures).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FailureRecord {
    /// The fixture the failure occurred in (empty for spec-level failures).
    pub fixture_id: String,
    /// The arm/stage the failure occurred in.
    pub stage: String,
    /// The failure detail.
    pub detail: String,
}

/// A recorded limitation (assignment requirement 4: publish limitations).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitationRecord {
    /// Stable limitation identifier.
    pub id: String,
    /// The limitation detail.
    pub detail: String,
}

/// Aggregate benchmark results.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkSummary {
    /// Total number of trial records.
    pub total_trials: usize,
    /// Trials that completed.
    pub completed: usize,
    /// Trials that passed.
    pub passed: usize,
    /// Trials that did not pass.
    pub failed: usize,
    /// Completion rate in `[0.0, 1.0]`.
    pub completion_rate: f64,
    /// Total corrections across trials.
    pub total_corrections: u64,
    /// Total interventions across trials.
    pub total_interventions: u64,
}

/// The published benchmark report: trial records plus failures and
/// limitations (assignment requirement 4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkReport {
    /// The benchmark specification id.
    pub spec_id: String,
    /// The specification version.
    pub spec_version: String,
    /// What produced this report (e.g. `deterministic-suite`, `live-evaluation`).
    pub generated_by: String,
    /// The per-trial records.
    pub trials: Vec<TrialRecord>,
    /// Recorded failures.
    pub failures: Vec<FailureRecord>,
    /// Recorded limitations.
    pub limitations: Vec<LimitationRecord>,
    /// Aggregate results.
    pub summary: BenchmarkSummary,
}

impl BenchmarkReport {
    /// Computes the summary from the trial records.
    #[must_use]
    pub fn summarize(trials: &[TrialRecord]) -> BenchmarkSummary {
        let total_trials = trials.len();
        let completed = trials.iter().filter(|trial| trial.completed).count();
        let passed = trials.iter().filter(|trial| trial.passed).count();
        let failed = total_trials - passed;
        let completion_rate = if total_trials == 0 {
            0.0
        } else {
            completed as f64 / total_trials as f64
        };
        BenchmarkSummary {
            total_trials,
            completed,
            passed,
            failed,
            completion_rate,
            total_corrections: trials
                .iter()
                .map(|trial| u64::from(trial.corrections))
                .sum(),
            total_interventions: trials
                .iter()
                .map(|trial| u64::from(trial.interventions))
                .sum(),
        }
    }

    /// Serializes the report to pretty JSON.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InternalFault`] if serialization fails (the
    /// report types are always serializable, so this is unreachable in
    /// practice).
    pub fn to_json(&self) -> Result<String, ContractError> {
        serde_json::to_string_pretty(self).map_err(|error| {
            ContractError::internal_fault(format!("report serialization: {error}"))
        })
    }
}

// ---------------------------------------------------------------------------
// The deterministic suite
// ---------------------------------------------------------------------------

/// Runs the deterministic benchmark suite against a validated specification
/// (DESIGN.md 14.1: deterministic checks kept separate from subjective
/// review).
///
/// The suite:
///
/// 1. re-validates the specification (it must already be valid);
/// 2. runs the structural generalization check (A2);
/// 3. for every fixture, exercises the acceptance evaluator against
///    *controlled* measurements — the fixture's declared acceptance geometry
///    (a known-good control that must pass) and a deliberately perturbed
///    geometry (a known-bad control that must fail) — so the evaluator's
///    discrimination is demonstrated deterministically; and
/// 4. assembles a [`BenchmarkReport`] with the trials, any failures and the
///    standing limitations of this tier.
///
/// The measurements here are controlled, not real Blender geometry; the
/// real-geometry tier is evidenced separately (see the recorded limitations).
#[must_use]
pub fn run_deterministic_suite(spec: &BenchmarkSpec) -> BenchmarkReport {
    let mut trials: Vec<TrialRecord> = Vec::new();
    let mut failures: Vec<FailureRecord> = Vec::new();

    // 1. Re-validation (should be clean; a failure here is a spec defect).
    if let Err(error) = spec.validate() {
        failures.push(FailureRecord {
            fixture_id: String::new(),
            stage: "spec-validation".to_owned(),
            detail: error.to_string(),
        });
    }

    // 2. Generalization check (A2).
    let generalization = check_generalization(spec);
    if !generalization.generalization_holds {
        for operation in &generalization.unknown_operations {
            failures.push(FailureRecord {
                fixture_id: String::new(),
                stage: "generalization".to_owned(),
                detail: format!("operation '{operation}' is not in the general registry"),
            });
        }
        for operation in &generalization.new_heldout_operations {
            failures.push(FailureRecord {
                fixture_id: String::new(),
                stage: "generalization".to_owned(),
                detail: format!(
                    "held-out fixture introduces operation '{operation}' not used by the original"
                ),
            });
        }
    }

    // 3. Per-fixture acceptance discrimination with controlled measurements.
    for fixture in &spec.fixtures {
        // Known-good control: the declared acceptance geometry.
        let known_good = MeasuredGeometry {
            bounds_min_m: fixture.acceptance.bounds_min_m,
            bounds_max_m: fixture.acceptance.bounds_max_m,
            closed_solid: fixture.acceptance.closed_solid,
            connected_component_count: fixture.acceptance.expected_connected_components,
        };
        let good = evaluate_acceptance(&known_good, &fixture.acceptance);
        let elapsed_ms = 0; // controlled evaluation: no wall-clock work.
        trials.push(TrialRecord {
            fixture_id: fixture.id.clone(),
            role: fixture.role,
            arm: "deterministic".to_owned(),
            trial: 1,
            completed: true,
            achieved_dimensions_m: Some(known_good.dimensions_m()),
            achieved_bounds_m: Some((known_good.bounds_min_m, known_good.bounds_max_m)),
            visual_findings: Vec::new(),
            corrections: 0,
            elapsed_ms,
            interventions: 0,
            passed: good.passed,
            failures: good.failures.clone(),
        });
        if !good.passed {
            failures.push(FailureRecord {
                fixture_id: fixture.id.clone(),
                stage: "deterministic/known-good".to_owned(),
                detail: format!(
                    "the declared acceptance geometry failed its own thresholds: {}",
                    good.failures.join("; ")
                ),
            });
        }

        // Known-bad control: perturb each extent by 10x the tolerance, which
        // must fail the dimensions/bounds checks. This demonstrates the
        // evaluator discriminates rather than passing everything.
        let perturbation = fixture.acceptance.tolerance_m * 10.0;
        let known_bad = MeasuredGeometry {
            bounds_min_m: fixture.acceptance.bounds_min_m,
            bounds_max_m: [
                fixture.acceptance.bounds_max_m[0] + perturbation,
                fixture.acceptance.bounds_max_m[1] + perturbation,
                fixture.acceptance.bounds_max_m[2] + perturbation,
            ],
            closed_solid: fixture.acceptance.closed_solid,
            connected_component_count: fixture.acceptance.expected_connected_components,
        };
        let bad = evaluate_acceptance(&known_bad, &fixture.acceptance);
        trials.push(TrialRecord {
            fixture_id: fixture.id.clone(),
            role: fixture.role,
            arm: "deterministic".to_owned(),
            trial: 2,
            completed: true,
            achieved_dimensions_m: Some(known_bad.dimensions_m()),
            achieved_bounds_m: Some((known_bad.bounds_min_m, known_bad.bounds_max_m)),
            visual_findings: Vec::new(),
            corrections: 0,
            elapsed_ms,
            interventions: 0,
            passed: bad.passed,
            failures: bad.failures.clone(),
        });
        // The known-bad control is *expected* to fail; a pass would mean the
        // evaluator does not discriminate, which is itself a failure.
        if bad.passed {
            failures.push(FailureRecord {
                fixture_id: fixture.id.clone(),
                stage: "deterministic/known-bad".to_owned(),
                detail: "a geometry perturbed beyond tolerance wrongly passed acceptance"
                    .to_owned(),
            });
        }
    }

    // 4. Standing limitations of this tier (published, not hidden).
    let limitations = vec![
        LimitationRecord {
            id: "deterministic-tier-uses-controlled-measurements".to_owned(),
            detail: "The deterministic suite exercises the benchmark harness (spec validation, \
                     generalization proof, acceptance discrimination, reporting) with controlled \
                     measurements; it does not build real geometry. Real-geometry verification is \
                     the real-Blender tier."
                .to_owned(),
        },
        LimitationRecord {
            id: "single-fixture-family".to_owned(),
            detail: "Evidence covers one stepped-housing fixture family (original plus held-out \
                     variations); no claim of universal reconstruction is made (scope boundary)."
                .to_owned(),
        },
    ];

    let summary = BenchmarkReport::summarize(&trials);
    BenchmarkReport {
        spec_id: spec.spec_id.clone(),
        spec_version: spec.spec_version.clone(),
        generated_by: "deterministic-suite".to_owned(),
        trials,
        failures,
        limitations,
        summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A minimal valid spec used as the base for negative tests.
    fn minimal_spec() -> BenchmarkSpec {
        serde_json::from_value(json!({
            "schema_version": 1,
            "spec_id": "test-benchmark",
            "spec_version": "1.0.0",
            "fixture_family": "test_family",
            "description": "test",
            "units": "meters",
            "tolerance_convention": "test",
            "general_operations": ["mesh.create_cube", "mesh.inspect"],
            "view_alignment": {
                "views": ["front"],
                "projection": "orthographic",
                "frame": "centered",
                "render_width_px": 64,
                "render_height_px": 64,
                "alignment_note": "test"
            },
            "trial_protocol": {
                "min_trials_per_fixture": 1,
                "baseline": { "id": "baseline", "description": "b" },
                "guided": { "id": "guided", "description": "g", "max_cycles": 2, "max_inferences": 1 },
                "model_settings": {
                    "source": "environment",
                    "required_env": ["LIBREMODELOR_PROVIDER_MODEL"],
                    "optional_env": [],
                    "note": "test"
                },
                "scoring": {
                    "pass": "p",
                    "completion_rate": "c",
                    "iterations": "i",
                    "interventions": "v",
                    "report": "r"
                }
            },
            "fixtures": [
                {
                    "id": "original",
                    "role": "original",
                    "description": "o",
                    "dimensions": { "overall_dimensions_m": [1.0, 1.0, 1.0] },
                    "acceptance": {
                        "bounds_min_m": [0.0, 0.0, 0.0],
                        "bounds_max_m": [1.0, 1.0, 1.0],
                        "dimensions_m": [1.0, 1.0, 1.0],
                        "closed_solid": true,
                        "expected_connected_components": 1,
                        "tolerance_m": 1e-6
                    },
                    "operations": [
                        { "op": "mesh.create_cube", "object_id": "box", "args": { "size_m": 1.0 } },
                        { "op": "mesh.inspect", "object_id": "box", "args": {} }
                    ]
                }
            ]
        }))
        .expect("minimal spec must parse")
    }

    #[test]
    fn minimal_spec_validates() {
        assert!(minimal_spec().validate().is_ok());
    }

    #[test]
    fn wrong_units_rejected() {
        let mut spec = minimal_spec();
        spec.units = "millimeters".to_owned();
        assert!(spec.validate().is_err());
    }

    #[test]
    fn unsupported_schema_version_rejected() {
        let mut spec = minimal_spec();
        spec.schema_version = 2;
        assert!(spec.validate().is_err());
    }

    #[test]
    fn special_purpose_operation_rejected() {
        let mut spec = minimal_spec();
        spec.fixtures[0].operations[0].op = "mesh.create_housing".to_owned();
        let error = spec
            .validate()
            .expect_err("special-purpose op must be rejected");
        assert!(error.to_string().contains("special-purpose"));
    }

    #[test]
    fn family_requires_an_original() {
        let mut spec = minimal_spec();
        spec.fixtures[0].role = FixtureRole::Heldout;
        assert!(spec.validate().is_err());
    }

    #[test]
    fn duplicate_fixture_ids_rejected() {
        let mut spec = minimal_spec();
        let mut duplicate = spec.fixtures[0].clone();
        duplicate.role = FixtureRole::Heldout;
        spec.fixtures.push(duplicate);
        assert!(spec.validate().is_err());
    }

    #[test]
    fn inconsistent_overall_dimensions_rejected() {
        let mut spec = minimal_spec();
        spec.fixtures[0]
            .dimensions
            .insert("overall_dimensions_m".to_owned(), json!([1.0, 1.0, 2.0]));
        assert!(spec.validate().is_err());
    }

    #[test]
    fn nonfinite_dimension_rejected() {
        let mut spec = minimal_spec();
        spec.fixtures[0].acceptance.dimensions_m = [f64::NAN, 1.0, 1.0];
        assert!(spec.validate().is_err());
    }

    #[test]
    fn generalization_holds_for_clean_family() {
        // Add a held-out variation that reuses only the original's operations.
        let mut spec = minimal_spec();
        let mut heldout = spec.fixtures[0].clone();
        heldout.id = "heldout".to_owned();
        heldout.role = FixtureRole::Heldout;
        spec.fixtures.push(heldout);
        let report = check_generalization(&spec);
        assert!(report.generalization_holds, "{}", report.summary());
        assert!(report.unknown_operations.is_empty());
        assert!(report.new_heldout_operations.is_empty());
    }

    #[test]
    fn generalization_detects_special_purpose_heldout_op() {
        let mut spec = minimal_spec();
        let mut heldout = spec.fixtures[0].clone();
        heldout.id = "heldout".to_owned();
        heldout.role = FixtureRole::Heldout;
        heldout.operations[0].op = "mesh.create_dedicated_housing".to_owned();
        spec.fixtures.push(heldout);
        let report = check_generalization(&spec);
        assert!(!report.generalization_holds);
        assert!(report.heldout_introduces_new_operations);
        assert_eq!(
            report.new_heldout_operations,
            vec!["mesh.create_dedicated_housing"]
        );
    }

    fn thresholds() -> AcceptanceThresholds {
        AcceptanceThresholds {
            bounds_min_m: [0.0, 0.0, 0.0],
            bounds_max_m: [1.0, 1.0, 1.0],
            dimensions_m: [1.0, 1.0, 1.0],
            closed_solid: true,
            expected_connected_components: 1,
            tolerance_m: 1e-6,
        }
    }

    #[test]
    fn acceptance_passes_exact_geometry() {
        let measured = MeasuredGeometry {
            bounds_min_m: [0.0, 0.0, 0.0],
            bounds_max_m: [1.0, 1.0, 1.0],
            closed_solid: true,
            connected_component_count: 1,
        };
        let outcome = evaluate_acceptance(&measured, &thresholds());
        assert!(outcome.passed, "{:?}", outcome.failures);
    }

    #[test]
    fn acceptance_fails_within_reported_tolerance() {
        let measured = MeasuredGeometry {
            bounds_min_m: [0.0, 0.0, 0.0],
            bounds_max_m: [1.0 + 1e-3, 1.0, 1.0],
            closed_solid: true,
            connected_component_count: 1,
        };
        let outcome = evaluate_acceptance(&measured, &thresholds());
        assert!(!outcome.passed);
        assert!(outcome.failures.iter().any(|f| f.contains("dimensions")));
    }

    #[test]
    fn acceptance_fails_open_solid() {
        let measured = MeasuredGeometry {
            bounds_min_m: [0.0, 0.0, 0.0],
            bounds_max_m: [1.0, 1.0, 1.0],
            closed_solid: false,
            connected_component_count: 1,
        };
        let outcome = evaluate_acceptance(&measured, &thresholds());
        assert!(!outcome.passed);
        assert!(outcome.failures.iter().any(|f| f.contains("closed_solid")));
    }

    #[test]
    fn deterministic_suite_runs_and_discriminates() {
        let mut spec = minimal_spec();
        let mut heldout = spec.fixtures[0].clone();
        heldout.id = "heldout".to_owned();
        heldout.role = FixtureRole::Heldout;
        spec.fixtures.push(heldout);

        let report = run_deterministic_suite(&spec);
        // Two fixtures x two controlled trials (known-good + known-bad).
        assert_eq!(report.trials.len(), 4);
        // The known-good trials pass; the known-bad trials fail (as intended).
        let good: Vec<&TrialRecord> = report.trials.iter().filter(|t| t.trial == 1).collect();
        let bad: Vec<&TrialRecord> = report.trials.iter().filter(|t| t.trial == 2).collect();
        assert!(good.iter().all(|t| t.passed));
        assert!(bad.iter().all(|t| !t.passed));
        // No unexpected failures: the only "failures" would be harness defects.
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert!(!report.limitations.is_empty());
        assert_eq!(report.summary.total_trials, 4);
    }

    #[test]
    fn report_json_round_trips() {
        let spec = minimal_spec();
        let report = run_deterministic_suite(&spec);
        let json_text = report.to_json().expect("report must serialize");
        let parsed: BenchmarkReport = serde_json::from_str(&json_text).expect("report must parse");
        assert_eq!(parsed.spec_id, report.spec_id);
        assert_eq!(parsed.trials.len(), report.trials.len());
    }
}
