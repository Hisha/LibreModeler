//! Geometry inspection checks and the revision promotion gate
//! (LM-008; DESIGN.md 7.3, 10.1, 10.2).
//!
//! Backends return [`GeometryMeasurements`] for an object; this module
//! evaluates them against a [`CheckPlan`] and produces a [`CheckReport`]
//! whose results state pass / fail / skipped / inconclusive status with
//! measured values, tolerances and evidence references (DESIGN.md 10.2).
//!
//! Design constraints enforced here:
//!
//! - **Explicit units**: every length field is meters (`_m` suffix);
//!   dimension checks compare measured extents to an expected triple in
//!   meters within a declared, finite, non-negative `tolerance_m`
//!   (per-axis absolute difference, boundary inclusive).
//! - **Applicability** (DESIGN.md 10.1): the manifold check is only
//!   evaluated when it is in the plan *and* appropriate to the mesh —
//!   an open surface or a mesh without faces is `Skipped` with a recorded
//!   reason, never silently passed. Self-intersection detection is a
//!   declared capability gap (LM-008 scope boundary): that check is always
//!   `Skipped` and names the gap.
//! - **A lying or unavailable backend must not pass checks**: internally
//!   inconsistent measurements (e.g. non-finite bounds reported while zero
//!   non-finite coordinates were counted) make every check
//!   [`CheckStatus::Inconclusive`], and an unavailable measurement makes
//!   every check inconclusive too — a required inconclusive check prevents
//!   automatic acceptance (DESIGN.md 10.2).
//! - **Promotion gate** (DESIGN.md 7.3 — "validate staged output before
//!   promoting it"): [`decide_promotion`] rejects a revision whenever a
//!   *required* check is [`CheckStatus::Fail`] or [`CheckStatus::Inconclusive`].
//!   Skipped required checks do not block (a skip means "not applicable to
//!   this mesh", with a recorded reason — otherwise open meshes could never
//!   be accepted); optional checks never block.

use serde::{Deserialize, Serialize};

use crate::error::ContractError;
use crate::id::ObjectId;

// ---------------------------------------------------------------------------
// Measurements and topology summaries
// ---------------------------------------------------------------------------

/// The geometry measurement payload a backend reports for one object
/// (LM-008; DESIGN.md 10.1 geometry evidence).
///
/// Lengths are world-space meters. Bounds are `None` exactly when the mesh
/// has at least one non-finite coordinate component or no vertices at all
/// (JSON cannot carry NaN, so the wire form uses `null`); the
/// finite-coordinates *check* — not this type — is what fails on such a
/// mesh, keeping the invalid fixture representable. Counts are
/// dimensionless; edge classification follows bmesh semantics: a boundary
/// edge has one incident face, a non-manifold edge more than two, a loose
/// edge none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeometryMeasurements {
    /// World-space axis-aligned bounds minimum (meters), or `None` when
    /// the mesh has non-finite coordinates or no vertices.
    pub bounds_min_m: Option<[f64; 3]>,
    /// World-space axis-aligned bounds maximum (meters), or `None` under
    /// the same conditions as [`Self::bounds_min_m`].
    pub bounds_max_m: Option<[f64; 3]>,
    /// Number of mesh vertices.
    pub vertex_count: usize,
    /// Number of mesh edges.
    pub edge_count: usize,
    /// Number of mesh faces.
    pub face_count: usize,
    /// Number of non-finite (NaN or infinite) scalar coordinate
    /// components across all vertices.
    pub nonfinite_coordinate_count: usize,
    /// Edges with exactly one incident face (open boundary).
    pub boundary_edge_count: usize,
    /// Edges with more than two incident faces.
    pub nonmanifold_edge_count: usize,
    /// Edges with no incident face.
    pub loose_edge_count: usize,
    /// Vertices with no incident edge.
    pub loose_vertex_count: usize,
    /// Connected components over edge-adjacent vertices (union-find).
    pub connected_component_count: usize,
}

impl GeometryMeasurements {
    /// World-space extents (max - min per axis) in meters, or `None` when
    /// bounds are not reported (non-finite coordinates or empty mesh).
    #[must_use]
    pub fn dimensions_m(&self) -> Option<[f64; 3]> {
        let (min, max) = (self.bounds_min_m?, self.bounds_max_m?);
        Some([max[0] - min[0], max[1] - min[1], max[2] - min[2]])
    }

    /// Whether the mesh bounds a closed solid volume.
    ///
    /// Heuristic classification (DESIGN.md 10.1): at least one face, no
    /// boundary edges and no loose edges. This is not a full 2-manifold
    /// proof — the [`CheckKind::Manifold`] check decides that separately.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.face_count > 0 && self.boundary_edge_count == 0 && self.loose_edge_count == 0
    }

    /// Extracts the [`TopologySummary`] carried by every [`CheckReport`].
    #[must_use]
    pub fn topology_summary(&self) -> TopologySummary {
        TopologySummary {
            vertex_count: self.vertex_count,
            edge_count: self.edge_count,
            face_count: self.face_count,
            boundary_edge_count: self.boundary_edge_count,
            nonmanifold_edge_count: self.nonmanifold_edge_count,
            loose_edge_count: self.loose_edge_count,
            loose_vertex_count: self.loose_vertex_count,
            connected_component_count: self.connected_component_count,
            closed: self.is_closed(),
        }
    }

    /// Returns a human-readable reason when the measurement document is
    /// internally inconsistent — a backend reporting such a document must
    /// never pass checks (DESIGN.md 10.2: a required inconclusive check
    /// prevents an automatic pass).
    ///
    /// Consistency rules:
    ///
    /// - bounds are reported as a pair (both ends present or both absent);
    /// - reported bounds are finite;
    /// - an empty mesh (`vertex_count == 0`) reports no bounds;
    /// - a non-empty mesh reports bounds exactly when it has no non-finite
    ///   coordinate components.
    fn consistency_violation(&self) -> Option<String> {
        let bounds_paired = self.bounds_min_m.is_some() == self.bounds_max_m.is_some();
        if !bounds_paired {
            return Some("bounds_min_m and bounds_max_m must be present together".to_owned());
        }
        if let (Some(min), Some(max)) = (self.bounds_min_m.as_ref(), self.bounds_max_m.as_ref()) {
            let all_finite = min.iter().chain(max.iter()).all(|value| value.is_finite());
            if !all_finite {
                return Some("reported bounds must be finite".to_owned());
            }
        }
        if self.vertex_count == 0 {
            if self.bounds_min_m.is_some() {
                return Some("an empty mesh must not report bounds".to_owned());
            }
            return None;
        }
        let bounds_present = self.bounds_min_m.is_some();
        let finite = self.nonfinite_coordinate_count == 0;
        match (bounds_present, finite) {
            (true, true) | (false, false) => None,
            (false, true) => Some("mesh reports finite coordinates but no bounds".to_owned()),
            (true, false) => Some(format!(
                "mesh reports {} non-finite coordinate components but still reports bounds",
                self.nonfinite_coordinate_count
            )),
        }
    }
}

/// A topology summary of one mesh (LM-008; DESIGN.md 10.1). Carried by
/// every [`CheckReport`] so a report always states the topology it was
/// evaluated against.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopologySummary {
    /// Number of mesh vertices.
    pub vertex_count: usize,
    /// Number of mesh edges.
    pub edge_count: usize,
    /// Number of mesh faces.
    pub face_count: usize,
    /// Edges with exactly one incident face (open boundary).
    pub boundary_edge_count: usize,
    /// Edges with more than two incident faces.
    pub nonmanifold_edge_count: usize,
    /// Edges with no incident face.
    pub loose_edge_count: usize,
    /// Vertices with no incident edge.
    pub loose_vertex_count: usize,
    /// Connected components over edge-adjacent vertices.
    pub connected_component_count: usize,
    /// Whether the mesh bounds a closed solid volume (heuristic;
    /// see [`GeometryMeasurements::is_closed`]).
    pub closed: bool,
}

// ---------------------------------------------------------------------------
// Check contract
// ---------------------------------------------------------------------------

/// The kind of geometry check (LM-008; DESIGN.md 10.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    /// Structural bounds check: finite, ordered (min ≤ max per axis)
    /// world-space bounds.
    Bounds,
    /// Dimensions check: measured world-space extents match an expected
    /// triple (meters) within a declared tolerance.
    Dimensions,
    /// Finite-coordinates check: no non-finite scalar coordinate
    /// components.
    FiniteCoordinates,
    /// Manifold check (applicability-gated): every edge has exactly two
    /// incident faces. Only evaluated when requested and appropriate.
    Manifold,
    /// Self-intersection detection — a declared capability gap (LM-008
    /// scope boundary); always skipped, naming the gap.
    SelfIntersection,
}

impl CheckKind {
    /// Stable lowercase snake_case label used in messages and reports.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bounds => "bounds",
            Self::Dimensions => "dimensions",
            Self::FiniteCoordinates => "finite_coordinates",
            Self::Manifold => "manifold",
            Self::SelfIntersection => "self_intersection",
        }
    }
}

impl std::fmt::Display for CheckKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The four check statuses of DESIGN.md 10.2: "Report each check as pass,
/// fail, skipped, or inconclusive with measured values and evidence."
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    /// The check criterion is satisfied.
    Pass,
    /// The check criterion is violated.
    Fail,
    /// The check does not apply to this mesh (reason recorded); this never
    /// blocks promotion.
    Skipped,
    /// The check could not be evaluated (measurement unavailable or
    /// untrustworthy); a *required* inconclusive check blocks promotion.
    Inconclusive,
}

/// A measured or expected check value with explicit units (DESIGN.md
/// 10.2: "measured values and evidence").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CheckValue {
    /// A world-space bounds pair in meters.
    BoundsMeters {
        /// Bounds minimum per axis (meters).
        min_m: [f64; 3],
        /// Bounds maximum per axis (meters).
        max_m: [f64; 3],
    },
    /// World-space extents in meters.
    ExtentsMeters {
        /// Extent per axis (meters).
        extents_m: [f64; 3],
    },
    /// A dimensionless count.
    Count {
        /// The count.
        value: usize,
    },
    /// A boolean verdict.
    Flag {
        /// The verdict.
        value: bool,
    },
}

/// One check declaration inside a [`CheckPlan`] (DESIGN.md 10.2: "Each
/// task defines mandatory checks, tolerances, and optional quality
/// indicators").
///
/// Only [`CheckKind::Dimensions`] carries an expected criterion: an
/// expected extents triple (meters) and a finite, non-negative tolerance
/// (meters). Any other kind must not carry expected values or tolerances —
/// dimension checks without explicit units and tolerances are rejected at
/// plan validation (acceptance criterion: "dimension tests use explicit
/// units and tolerances").
#[derive(Debug, Clone, PartialEq)]
pub struct CheckSpec {
    /// The kind of check.
    pub kind: CheckKind,
    /// Whether the check is required (mandatory) or an optional quality
    /// indicator. Only required failures/inconclusives block promotion.
    pub required: bool,
    /// Expected world-space extents (meters); only for
    /// [`CheckKind::Dimensions`].
    pub expected_dimensions_m: Option<[f64; 3]>,
    /// Per-axis absolute tolerance (meters); only for
    /// [`CheckKind::Dimensions`].
    pub tolerance_m: Option<f64>,
}

impl CheckSpec {
    /// Declares a check without an expected criterion (bounds, finite
    /// coordinates, manifold, self-intersection). Such checks carry no
    /// expected values or tolerances; [`CheckSpec::try_new`] rejects
    /// dimension-style checks declared this way.
    #[must_use]
    pub fn simple(kind: CheckKind, required: bool) -> Self {
        Self {
            kind,
            required,
            expected_dimensions_m: None,
            tolerance_m: None,
        }
    }

    /// Declares a validated [`CheckSpec`].
    ///
    /// # Errors
    ///
    /// [`ContractError::InvalidField`] when:
    ///
    /// - `kind` is [`CheckKind::Dimensions`] but `expected_dimensions_m`
    ///   or `tolerance_m` is missing (explicit units and tolerance are
    ///   mandatory for dimension checks);
    /// - `kind` is not [`CheckKind::Dimensions`] but expected values or a
    ///   tolerance are supplied;
    /// - an expected extent is non-finite or negative;
    /// - a tolerance is non-finite or negative.
    pub fn try_new(
        kind: CheckKind,
        required: bool,
        expected_dimensions_m: Option<[f64; 3]>,
        tolerance_m: Option<f64>,
    ) -> Result<Self, ContractError> {
        match kind {
            CheckKind::Dimensions => {
                let expected = expected_dimensions_m.ok_or_else(|| {
                    ContractError::invalid_field(
                        "expected_dimensions_m",
                        "dimensions check requires an expected extents triple in meters",
                    )
                })?;
                let tolerance = tolerance_m.ok_or_else(|| {
                    ContractError::invalid_field(
                        "tolerance_m",
                        "dimensions check requires an explicit per-axis tolerance in meters",
                    )
                })?;
                for (index, extent) in expected.iter().enumerate() {
                    if !extent.is_finite() {
                        return Err(ContractError::non_finite(format!(
                            "expected_dimensions_m[{index}]"
                        )));
                    }
                    if *extent < 0.0 {
                        return Err(ContractError::invalid_field(
                            format!("expected_dimensions_m[{index}]"),
                            "expected extents must not be negative",
                        ));
                    }
                }
                if !tolerance.is_finite() {
                    return Err(ContractError::non_finite("tolerance_m"));
                }
                if tolerance < 0.0 {
                    return Err(ContractError::invalid_field(
                        "tolerance_m",
                        "tolerance must not be negative",
                    ));
                }
                Ok(Self {
                    kind,
                    required,
                    expected_dimensions_m: Some(expected),
                    tolerance_m: Some(tolerance),
                })
            }
            _ => {
                if expected_dimensions_m.is_some() || tolerance_m.is_some() {
                    return Err(ContractError::invalid_field(
                        "expected_dimensions_m",
                        format!("{} check does not take expected values or tolerances", kind),
                    ));
                }
                Ok(Self::simple(kind, required))
            }
        }
    }
}

/// An ordered set of distinct checks to evaluate against one object
/// (DESIGN.md 10.2). The plan is validated before evaluation: non-empty,
/// no duplicate kinds, and every spec carries its explicit units and
/// tolerance where required.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckPlan {
    specs: Vec<CheckSpec>,
}

impl CheckPlan {
    /// Builds a validated plan.
    ///
    /// # Errors
    ///
    /// [`ContractError::InvalidField`] when the plan is empty, repeats a
    /// [`CheckKind`], or carries an invalid spec (see
    /// [`CheckSpec::try_new`]).
    pub fn try_new(specs: Vec<CheckSpec>) -> Result<Self, ContractError> {
        if specs.is_empty() {
            return Err(ContractError::invalid_field(
                "checks",
                "a check plan must contain at least one check",
            ));
        }
        let mut seen: Vec<CheckKind> = Vec::with_capacity(specs.len());
        for spec in &specs {
            if seen.contains(&spec.kind) {
                return Err(ContractError::invalid_field(
                    "checks",
                    format!("duplicate check kind '{}'", spec.kind),
                ));
            }
            seen.push(spec.kind);
            // Re-validate: specs built by hand (or deserialized in a
            // future wire form) must satisfy the same rules.
            CheckSpec::try_new(
                spec.kind,
                spec.required,
                spec.expected_dimensions_m,
                spec.tolerance_m,
            )?;
        }
        Ok(Self { specs })
    }

    /// The declared checks, in declaration order.
    #[must_use]
    pub fn specs(&self) -> &[CheckSpec] {
        &self.specs
    }
}

/// The outcome of measuring one object (LM-008 objective: "return backend
/// measurements"). An unavailable measurement makes every planned check
/// [`CheckStatus::Inconclusive`] — it must never pass silently
/// (DESIGN.md 10.2).
#[derive(Debug, Clone, PartialEq)]
pub enum MeasurementOutcome {
    /// The backend returned measurements.
    Measured(GeometryMeasurements),
    /// The measurement failed or is unavailable; the reason is recorded
    /// and propagated into every check result.
    Unavailable(String),
}

/// One evaluated check result (DESIGN.md 10.2: status, measured values,
/// tolerance and evidence references).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckResult {
    /// The kind of check.
    pub kind: CheckKind,
    /// The object the check was evaluated against.
    pub object_id: ObjectId,
    /// The evaluation status.
    pub status: CheckStatus,
    /// Whether the check was required in its plan.
    pub required: bool,
    /// The measured value, when a measurement was available and usable.
    pub measured: Option<CheckValue>,
    /// The expected criterion from the spec, when the spec declares one.
    pub expected: Option<CheckValue>,
    /// The per-axis tolerance (meters), when the spec declares one.
    pub tolerance_m: Option<f64>,
    /// Human-readable reason for a fail, skip or inconclusive status
    /// (skipped checks must record why — DESIGN.md 10.1).
    pub reason: Option<String>,
    /// Evidence references for this result (DESIGN.md 11.1). The pure
    /// evaluator never fabricates references; callers attach the evidence
    /// artifacts they persist (e.g. the saved measurement document).
    pub evidence: Vec<crate::evidence::EvidenceRef>,
}

/// The evaluated check report for one object (DESIGN.md 10.2). Always
/// carries the [`TopologySummary`] the checks were evaluated against, or
/// `None` when no usable measurement existed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckReport {
    /// The object the report covers.
    pub object_id: ObjectId,
    /// One result per planned check, in plan order.
    pub results: Vec<CheckResult>,
    /// The topology summary of the measured mesh, when available.
    pub topology: Option<TopologySummary>,
}

impl CheckReport {
    /// The reasons a revision must not be promoted: every *required*
    /// check that is [`CheckStatus::Fail`] or [`CheckStatus::Inconclusive`]
    /// (DESIGN.md 10.2: "A required inconclusive check prevents an
    /// automatic pass"). Skipped required checks do not block — a skip
    /// means "not applicable to this mesh" with a recorded reason.
    #[must_use]
    pub fn blocking_reasons(&self) -> Vec<String> {
        self.results
            .iter()
            .filter(|result| result.required)
            .filter_map(|result| {
                let detail = result
                    .reason
                    .as_deref()
                    .unwrap_or("no reason recorded")
                    .to_owned();
                match result.status {
                    CheckStatus::Fail => {
                        Some(format!("required check {} failed: {detail}", result.kind))
                    }
                    CheckStatus::Inconclusive => Some(format!(
                        "required check {} is inconclusive: {detail}",
                        result.kind
                    )),
                    CheckStatus::Pass | CheckStatus::Skipped => None,
                }
            })
            .collect()
    }

    /// Finds the result for one check kind.
    #[must_use]
    pub fn result(&self, kind: CheckKind) -> Option<&CheckResult> {
        self.results.iter().find(|result| result.kind == kind)
    }
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

/// Evaluates `plan` against `outcome` for `object_id`, producing a
/// [`CheckReport`] (LM-008; DESIGN.md 10.1, 10.2).
///
/// Applicability rules (DESIGN.md 10.1 — "checks must state their
/// applicability"):
///
/// - the manifold check is only evaluated when the plan requests it; on an
///   open mesh or a mesh without faces it is `Skipped` with a recorded
///   reason, and on a mesh with non-finite coordinates it is
///   `Inconclusive` (topology measurement unreliable);
/// - the self-intersection check is a declared capability gap and is
///   always `Skipped`, naming the gap;
/// - internally inconsistent measurements make every check
///   `Inconclusive`; an unavailable measurement does the same.
#[must_use]
pub fn evaluate_plan(
    plan: &CheckPlan,
    object_id: &ObjectId,
    outcome: &MeasurementOutcome,
) -> CheckReport {
    match outcome {
        MeasurementOutcome::Unavailable(reason) => {
            let results = plan
                .specs()
                .iter()
                .map(|spec| CheckResult {
                    kind: spec.kind,
                    object_id: object_id.clone(),
                    status: CheckStatus::Inconclusive,
                    required: spec.required,
                    measured: None,
                    expected: expected_value(spec),
                    tolerance_m: spec.tolerance_m,
                    reason: Some(format!("measurement unavailable: {reason}")),
                    evidence: Vec::new(),
                })
                .collect();
            CheckReport {
                object_id: object_id.clone(),
                results,
                topology: None,
            }
        }
        MeasurementOutcome::Measured(measurements) => {
            if let Some(violation) = measurements.consistency_violation() {
                let results = plan
                    .specs()
                    .iter()
                    .map(|spec| CheckResult {
                        kind: spec.kind,
                        object_id: object_id.clone(),
                        status: CheckStatus::Inconclusive,
                        required: spec.required,
                        measured: None,
                        expected: expected_value(spec),
                        tolerance_m: spec.tolerance_m,
                        reason: Some(format!("measurements internally inconsistent: {violation}")),
                        evidence: Vec::new(),
                    })
                    .collect();
                return CheckReport {
                    object_id: object_id.clone(),
                    results,
                    topology: None,
                };
            }
            let results = plan
                .specs()
                .iter()
                .map(|spec| evaluate_spec(spec, object_id, measurements))
                .collect();
            CheckReport {
                object_id: object_id.clone(),
                results,
                topology: Some(measurements.topology_summary()),
            }
        }
    }
}

/// The expected criterion a spec declares, as a [`CheckValue`].
fn expected_value(spec: &CheckSpec) -> Option<CheckValue> {
    spec.expected_dimensions_m
        .map(|extents| CheckValue::ExtentsMeters { extents_m: extents })
}

/// Evaluates one spec against consistent measurements.
fn evaluate_spec(
    spec: &CheckSpec,
    object_id: &ObjectId,
    measurements: &GeometryMeasurements,
) -> CheckResult {
    let (status, measured, reason) = match spec.kind {
        CheckKind::Bounds => evaluate_bounds(measurements),
        CheckKind::Dimensions => evaluate_dimensions(spec, measurements),
        CheckKind::FiniteCoordinates => evaluate_finite_coordinates(measurements),
        CheckKind::Manifold => evaluate_manifold(measurements),
        CheckKind::SelfIntersection => (
            CheckStatus::Skipped,
            None,
            Some(
                "self-intersection detection is a declared capability gap \
                 (LM-008 scope boundary; DESIGN.md 10.1) and is deferred"
                    .to_owned(),
            ),
        ),
    };
    CheckResult {
        kind: spec.kind,
        object_id: object_id.clone(),
        status,
        required: spec.required,
        measured,
        expected: expected_value(spec),
        tolerance_m: spec.tolerance_m,
        reason,
        evidence: Vec::new(),
    }
}

/// Bounds: finite, ordered world-space bounds (min ≤ max per axis).
fn evaluate_bounds(
    measurements: &GeometryMeasurements,
) -> (CheckStatus, Option<CheckValue>, Option<String>) {
    if measurements.vertex_count == 0 {
        return (
            CheckStatus::Skipped,
            None,
            Some("mesh has no vertices; bounds are not applicable".to_owned()),
        );
    }
    match (measurements.bounds_min_m, measurements.bounds_max_m) {
        (Some(min), Some(max)) => {
            let mut offenders = Vec::new();
            for axis in ["x", "y", "z"] {
                let index = match axis {
                    "x" => 0,
                    "y" => 1,
                    _ => 2,
                };
                if min[index] > max[index] {
                    offenders.push(format!("{axis}: min {min:?} exceeds max {max:?}"));
                }
            }
            if offenders.is_empty() {
                (
                    CheckStatus::Pass,
                    Some(CheckValue::BoundsMeters {
                        min_m: min,
                        max_m: max,
                    }),
                    None,
                )
            } else {
                (
                    CheckStatus::Fail,
                    Some(CheckValue::BoundsMeters {
                        min_m: min,
                        max_m: max,
                    }),
                    Some(format!(
                        "bounds are not ordered (min must not exceed max per axis): {}",
                        offenders.join("; ")
                    )),
                )
            }
        }
        // Consistency guarantees bounds are absent exactly when the mesh
        // has non-finite coordinates (a non-empty mesh).
        _ => (
            CheckStatus::Fail,
            None,
            Some(format!(
                "bounds are not finite: the mesh has {} non-finite coordinate components",
                measurements.nonfinite_coordinate_count
            )),
        ),
    }
}

/// Dimensions: measured extents match the expected triple (meters) within
/// the declared per-axis absolute tolerance (boundary inclusive).
fn evaluate_dimensions(
    spec: &CheckSpec,
    measurements: &GeometryMeasurements,
) -> (CheckStatus, Option<CheckValue>, Option<String>) {
    // Plan validation guarantees both fields for a dimensions spec.
    let expected = spec
        .expected_dimensions_m
        .expect("plan validation guarantees expected dimensions");
    let tolerance = spec
        .tolerance_m
        .expect("plan validation guarantees tolerance");
    let Some(extents) = measurements.dimensions_m() else {
        return (
            CheckStatus::Inconclusive,
            None,
            Some("measured dimensions unavailable: bounds are not finite".to_owned()),
        );
    };
    let mut offenders = Vec::new();
    for axis in ["x", "y", "z"] {
        let index = match axis {
            "x" => 0,
            "y" => 1,
            _ => 2,
        };
        let difference = (extents[index] - expected[index]).abs();
        if difference > tolerance {
            offenders.push(format!(
                "{axis}: measured {:.9} m differs from expected {:.9} m by {:.9} m (tolerance {:.9} m)",
                extents[index], expected[index], difference, tolerance
            ));
        }
    }
    let measured = Some(CheckValue::ExtentsMeters { extents_m: extents });
    if offenders.is_empty() {
        (CheckStatus::Pass, measured, None)
    } else {
        (
            CheckStatus::Fail,
            measured,
            Some(format!(
                "dimensions outside tolerance: {}",
                offenders.join("; ")
            )),
        )
    }
}

/// Finite coordinates: no non-finite scalar coordinate components.
fn evaluate_finite_coordinates(
    measurements: &GeometryMeasurements,
) -> (CheckStatus, Option<CheckValue>, Option<String>) {
    let count = measurements.nonfinite_coordinate_count;
    let measured = Some(CheckValue::Count { value: count });
    if count == 0 {
        (CheckStatus::Pass, measured, None)
    } else {
        (
            CheckStatus::Fail,
            measured,
            Some(format!(
                "mesh has {count} non-finite coordinate component(s)"
            )),
        )
    }
}

/// Manifold: applicability-gated (DESIGN.md 10.1). Evaluated only on a
/// closed, finite mesh with faces; the criterion is that every edge has
/// exactly two incident faces.
fn evaluate_manifold(
    measurements: &GeometryMeasurements,
) -> (CheckStatus, Option<CheckValue>, Option<String>) {
    if measurements.face_count == 0 {
        return (
            CheckStatus::Skipped,
            None,
            Some("mesh has no faces; the manifold check is not applicable".to_owned()),
        );
    }
    if measurements.nonfinite_coordinate_count > 0 {
        return (
            CheckStatus::Inconclusive,
            None,
            Some(format!(
                "mesh has {} non-finite coordinate components; topology measurement is unreliable",
                measurements.nonfinite_coordinate_count
            )),
        );
    }
    if measurements.boundary_edge_count > 0 {
        return (
            CheckStatus::Skipped,
            None,
            Some(format!(
                "mesh is open ({} boundary edges); the manifold check applies to closed solids only",
                measurements.boundary_edge_count
            )),
        );
    }
    let manifold = measurements.nonmanifold_edge_count == 0 && measurements.loose_edge_count == 0;
    let measured = Some(CheckValue::Flag { value: manifold });
    if manifold {
        (CheckStatus::Pass, measured, None)
    } else {
        (
            CheckStatus::Fail,
            measured,
            Some(format!(
                "mesh is not a closed 2-manifold: {} non-manifold edges, {} loose edges",
                measurements.nonmanifold_edge_count, measurements.loose_edge_count
            )),
        )
    }
}

// ---------------------------------------------------------------------------
// Promotion gate (DESIGN.md 7.3)
// ---------------------------------------------------------------------------

/// The promotion decision for a staged revision (DESIGN.md 7.3 —
/// "validate staged output before promoting it").
#[derive(Debug, Clone, PartialEq)]
pub enum PromotionDecision {
    /// The revision passes its required checks and may be promoted to the
    /// current revision.
    Promote,
    /// The revision fails required checks and must not be promoted; the
    /// reasons name each blocking check.
    Reject {
        /// One reason per blocking (required fail/inconclusive) check.
        reasons: Vec<String>,
    },
}

/// Decides whether a revision may be promoted given its check report
/// (LM-008: "prevent promotion of a revision that fails a required
/// check"; DESIGN.md 10.2).
///
/// A revision is promoted only when no *required* check is
/// [`CheckStatus::Fail`] or [`CheckStatus::Inconclusive`]. Skipped
/// required checks do not block (a skip means "not applicable to this
/// mesh", with a recorded reason — otherwise open meshes could never be
/// accepted); optional checks never block.
#[must_use]
pub fn decide_promotion(report: &CheckReport) -> PromotionDecision {
    let reasons = report.blocking_reasons();
    if reasons.is_empty() {
        PromotionDecision::Promote
    } else {
        PromotionDecision::Reject { reasons }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCategory;

    fn object_id() -> ObjectId {
        ObjectId::new("fixture").expect("test ids are valid tokens")
    }

    /// A closed unit cube centered at the origin: the known closed
    /// fixture (acceptance criterion: "known closed ... mesh fixtures").
    fn closed_cube() -> GeometryMeasurements {
        GeometryMeasurements {
            bounds_min_m: Some([-0.5, -0.5, -0.5]),
            bounds_max_m: Some([0.5, 0.5, 0.5]),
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

    /// A single-quad plane: the known open fixture.
    fn open_plane() -> GeometryMeasurements {
        GeometryMeasurements {
            bounds_min_m: Some([-0.5, -0.5, 0.0]),
            bounds_max_m: Some([0.5, 0.5, 0.0]),
            vertex_count: 4,
            edge_count: 4,
            face_count: 1,
            nonfinite_coordinate_count: 0,
            boundary_edge_count: 4,
            nonmanifold_edge_count: 0,
            loose_edge_count: 0,
            loose_vertex_count: 0,
            connected_component_count: 1,
        }
    }

    /// A cube with one NaN coordinate: the known invalid fixture (bounds
    /// cannot be represented, so they are absent).
    fn invalid_cube() -> GeometryMeasurements {
        GeometryMeasurements {
            bounds_min_m: None,
            bounds_max_m: None,
            vertex_count: 8,
            edge_count: 12,
            face_count: 6,
            nonfinite_coordinate_count: 1,
            boundary_edge_count: 0,
            nonmanifold_edge_count: 0,
            loose_edge_count: 0,
            loose_vertex_count: 0,
            connected_component_count: 1,
        }
    }

    fn plan(specs: Vec<CheckSpec>) -> CheckPlan {
        CheckPlan::try_new(specs).expect("test plans are valid")
    }

    fn dimensions_spec(expected: [f64; 3], tolerance: f64, required: bool) -> CheckSpec {
        CheckSpec::try_new(
            CheckKind::Dimensions,
            required,
            Some(expected),
            Some(tolerance),
        )
        .expect("test dimensions specs are valid")
    }

    // -- Plan validation -----------------------------------------------------

    #[test]
    fn empty_plan_is_rejected() {
        let error = CheckPlan::try_new(Vec::new()).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
    }

    #[test]
    fn duplicate_kinds_are_rejected() {
        let error = CheckPlan::try_new(vec![
            CheckSpec::simple(CheckKind::Bounds, true),
            CheckSpec::simple(CheckKind::Bounds, false),
        ])
        .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
    }

    #[test]
    fn dimensions_spec_requires_explicit_units_and_tolerance() {
        // Missing expected extents.
        let error = CheckSpec::try_new(CheckKind::Dimensions, true, None, Some(1e-6)).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        // Missing tolerance.
        let error =
            CheckSpec::try_new(CheckKind::Dimensions, true, Some([1.0; 3]), None).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        // Negative tolerance.
        let error = CheckSpec::try_new(CheckKind::Dimensions, true, Some([1.0; 3]), Some(-1.0))
            .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        // Negative expected extent.
        let error = CheckSpec::try_new(
            CheckKind::Dimensions,
            true,
            Some([1.0, -1.0, 1.0]),
            Some(1e-6),
        )
        .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        // Non-finite expected extent.
        let error =
            CheckSpec::try_new(CheckKind::Dimensions, true, Some([f64::NAN; 3]), Some(1e-6))
                .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        // Non-dimension checks must not carry expected values/tolerances.
        let error =
            CheckSpec::try_new(CheckKind::Bounds, true, Some([1.0; 3]), Some(1e-6)).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
    }

    // -- Bounds check (R001) --------------------------------------------------

    #[test]
    fn bounds_check_passes_for_ordered_finite_bounds() {
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Bounds, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(closed_cube()),
        );
        let result = report.result(CheckKind::Bounds).expect("bounds result");
        assert_eq!(result.status, CheckStatus::Pass);
        assert_eq!(
            result.measured,
            Some(CheckValue::BoundsMeters {
                min_m: [-0.5, -0.5, -0.5],
                max_m: [0.5, 0.5, 0.5],
            })
        );
        assert!(result.reason.is_none());
    }

    #[test]
    fn bounds_check_fails_for_nonfinite_mesh() {
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Bounds, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(invalid_cube()),
        );
        let result = report.result(CheckKind::Bounds).expect("bounds result");
        assert_eq!(result.status, CheckStatus::Fail);
        let reason = result.reason.as_deref().expect("fail reason");
        assert!(reason.contains("non-finite"), "reason: {reason}");
        assert!(reason.contains('1'), "reason must name the count: {reason}");
    }

    #[test]
    fn bounds_check_fails_when_min_exceeds_max() {
        let mut measurements = closed_cube();
        measurements.bounds_min_m = Some([0.75, -0.5, -0.5]);
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Bounds, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(measurements),
        );
        let result = report.result(CheckKind::Bounds).expect("bounds result");
        assert_eq!(result.status, CheckStatus::Fail);
        assert!(
            result.reason.as_deref().expect("reason").contains('x'),
            "reason must name the axis"
        );
    }

    #[test]
    fn bounds_check_skipped_for_empty_mesh() {
        let measurements = GeometryMeasurements {
            bounds_min_m: None,
            bounds_max_m: None,
            vertex_count: 0,
            edge_count: 0,
            face_count: 0,
            nonfinite_coordinate_count: 0,
            boundary_edge_count: 0,
            nonmanifold_edge_count: 0,
            loose_edge_count: 0,
            loose_vertex_count: 0,
            connected_component_count: 0,
        };
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Bounds, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(measurements),
        );
        let result = report.result(CheckKind::Bounds).expect("bounds result");
        assert_eq!(result.status, CheckStatus::Skipped);
        assert!(result.reason.is_some(), "skip reason must be recorded");
        // A skip is "not applicable" and never blocks promotion.
        assert_eq!(decide_promotion(&report), PromotionDecision::Promote);
    }

    // -- Dimensions check (R002, A002) ----------------------------------------

    #[test]
    fn dimensions_check_uses_explicit_units_and_tolerance() {
        let measurements = closed_cube(); // extents [1, 1, 1] m
        let report = evaluate_plan(
            &plan(vec![dimensions_spec([1.0, 1.0, 1.0], 1e-6, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(measurements),
        );
        let result = report
            .result(CheckKind::Dimensions)
            .expect("dimensions result");
        assert_eq!(result.status, CheckStatus::Pass);
        assert_eq!(result.tolerance_m, Some(1e-6));
        assert_eq!(
            result.expected,
            Some(CheckValue::ExtentsMeters {
                extents_m: [1.0, 1.0, 1.0]
            })
        );
        assert_eq!(
            result.measured,
            Some(CheckValue::ExtentsMeters {
                extents_m: [1.0, 1.0, 1.0]
            })
        );
    }

    #[test]
    fn dimensions_check_passes_at_the_tolerance_boundary() {
        // A difference exactly equal to the tolerance passes (the
        // comparison is inclusive); 0.5 is exact in binary floating
        // point, so the boundary is unambiguous.
        let measurements = GeometryMeasurements {
            bounds_min_m: Some([0.0, 0.0, 0.0]),
            bounds_max_m: Some([1.5, 1.0, 1.0]),
            ..closed_cube()
        };
        let report = evaluate_plan(
            &plan(vec![dimensions_spec([1.0, 1.0, 1.0], 0.5, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(measurements),
        );
        assert_eq!(
            report.result(CheckKind::Dimensions).expect("result").status,
            CheckStatus::Pass
        );
        // Just beyond the tolerance fails.
        let measurements = GeometryMeasurements {
            bounds_min_m: Some([0.0, 0.0, 0.0]),
            bounds_max_m: Some([1.5 + 2.0_f64.powi(-52), 1.0, 1.0]),
            ..closed_cube()
        };
        let report = evaluate_plan(
            &plan(vec![dimensions_spec([1.0, 1.0, 1.0], 0.5, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(measurements),
        );
        assert_eq!(
            report.result(CheckKind::Dimensions).expect("result").status,
            CheckStatus::Fail
        );
    }

    #[test]
    fn dimensions_check_fails_outside_tolerance() {
        let report = evaluate_plan(
            &plan(vec![dimensions_spec([1.0, 1.0, 2.0], 1e-3, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(closed_cube()),
        );
        let result = report
            .result(CheckKind::Dimensions)
            .expect("dimensions result");
        assert_eq!(result.status, CheckStatus::Fail);
        let reason = result.reason.as_deref().expect("fail reason");
        assert!(reason.contains('z'), "reason must name the axis: {reason}");
        assert!(reason.contains("tolerance"), "reason: {reason}");
    }

    #[test]
    fn dimensions_check_is_inconclusive_without_usable_bounds() {
        // Invalid fixture: bounds absent -> dimensions cannot be measured.
        let report = evaluate_plan(
            &plan(vec![dimensions_spec([1.0, 1.0, 1.0], 1e-6, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(invalid_cube()),
        );
        let result = report
            .result(CheckKind::Dimensions)
            .expect("dimensions result");
        assert_eq!(result.status, CheckStatus::Inconclusive);
        // Required inconclusive blocks promotion (A003).
        assert!(matches!(
            decide_promotion(&report),
            PromotionDecision::Reject { .. }
        ));
    }

    // -- Finite-coordinates check (R003) --------------------------------------

    #[test]
    fn finite_coordinates_check_passes_and_fails() {
        let plan = plan(vec![CheckSpec::simple(CheckKind::FiniteCoordinates, true)]);
        let passing = evaluate_plan(
            &plan,
            &object_id(),
            &MeasurementOutcome::Measured(closed_cube()),
        );
        let result = passing
            .result(CheckKind::FiniteCoordinates)
            .expect("result");
        assert_eq!(result.status, CheckStatus::Pass);
        assert_eq!(result.measured, Some(CheckValue::Count { value: 0 }));

        let failing = evaluate_plan(
            &plan,
            &object_id(),
            &MeasurementOutcome::Measured(invalid_cube()),
        );
        let result = failing
            .result(CheckKind::FiniteCoordinates)
            .expect("result");
        assert_eq!(result.status, CheckStatus::Fail);
        assert_eq!(result.measured, Some(CheckValue::Count { value: 1 }));
        let reason = result.reason.as_deref().expect("fail reason");
        assert!(reason.contains('1'), "reason must name the count: {reason}");
    }

    // -- Topology summaries (R004) --------------------------------------------

    #[test]
    fn every_report_carries_its_topology_summary() {
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Bounds, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(open_plane()),
        );
        let topology = report.topology.expect("topology");
        assert_eq!(
            topology,
            TopologySummary {
                vertex_count: 4,
                edge_count: 4,
                face_count: 1,
                boundary_edge_count: 4,
                nonmanifold_edge_count: 0,
                loose_edge_count: 0,
                loose_vertex_count: 0,
                connected_component_count: 1,
                closed: false,
            }
        );
        assert!(closed_cube().is_closed());
        assert!(!open_plane().is_closed());
    }

    #[test]
    fn unavailable_measurement_has_no_topology() {
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Bounds, true)]),
            &object_id(),
            &MeasurementOutcome::Unavailable("backend timed out".to_owned()),
        );
        assert!(report.topology.is_none());
    }

    // -- Manifold applicability (R006) ----------------------------------------

    #[test]
    fn manifold_check_is_not_evaluated_when_not_requested() {
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Bounds, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(open_plane()),
        );
        assert!(report.result(CheckKind::Manifold).is_none());
    }

    #[test]
    fn manifold_check_skips_open_mesh_with_recorded_reason() {
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Manifold, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(open_plane()),
        );
        let result = report.result(CheckKind::Manifold).expect("manifold result");
        assert_eq!(result.status, CheckStatus::Skipped);
        let reason = result
            .reason
            .as_deref()
            .expect("skip reason must be recorded");
        assert!(reason.contains("open"), "reason: {reason}");
        assert!(
            reason.contains('4'),
            "reason must name the boundary count: {reason}"
        );
        // A skipped required check does not block promotion (DESIGN.md
        // 10.1: an open surface need not be manifold in the same sense).
        assert_eq!(decide_promotion(&report), PromotionDecision::Promote);
    }

    #[test]
    fn manifold_check_evaluates_closed_meshes() {
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Manifold, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(closed_cube()),
        );
        let result = report.result(CheckKind::Manifold).expect("manifold result");
        assert_eq!(result.status, CheckStatus::Pass);
        assert_eq!(result.measured, Some(CheckValue::Flag { value: true }));
    }

    #[test]
    fn manifold_check_fails_non_manifold_closed_mesh() {
        // Two cubes sharing a face: no boundary edges, but shared-face
        // edges carry four incident faces.
        let mut measurements = closed_cube();
        measurements.edge_count = 22;
        measurements.face_count = 10;
        measurements.nonmanifold_edge_count = 1;
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Manifold, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(measurements),
        );
        let result = report.result(CheckKind::Manifold).expect("manifold result");
        assert_eq!(result.status, CheckStatus::Fail);
        assert_eq!(result.measured, Some(CheckValue::Flag { value: false }));
    }

    #[test]
    fn manifold_check_is_inconclusive_for_nonfinite_meshes() {
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Manifold, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(invalid_cube()),
        );
        let result = report.result(CheckKind::Manifold).expect("manifold result");
        assert_eq!(result.status, CheckStatus::Inconclusive);
        assert!(
            result
                .reason
                .as_deref()
                .expect("reason")
                .contains("unreliable"),
            "reason must explain the inconclusive status"
        );
    }

    #[test]
    fn manifold_check_skips_mesh_without_faces() {
        let mut measurements = closed_cube();
        measurements.face_count = 0;
        measurements.boundary_edge_count = 0;
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Manifold, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(measurements),
        );
        let result = report.result(CheckKind::Manifold).expect("manifold result");
        assert_eq!(result.status, CheckStatus::Skipped);
        assert!(result.reason.is_some());
    }

    // -- Self-intersection capability gap (R008) -------------------------------

    #[test]
    fn self_intersection_is_always_skipped_naming_the_capability_gap() {
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::SelfIntersection, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(closed_cube()),
        );
        let result = report
            .result(CheckKind::SelfIntersection)
            .expect("self-intersection result");
        assert_eq!(result.status, CheckStatus::Skipped);
        let reason = result.reason.as_deref().expect("skip reason");
        assert!(reason.contains("capability gap"), "reason: {reason}");
        // A skipped check never blocks promotion, even when required.
        assert_eq!(decide_promotion(&report), PromotionDecision::Promote);
    }

    // -- Inconsistent / unavailable measurements (A003) ------------------------

    #[test]
    fn bounds_present_with_nonfinite_coordinates_is_inconclusive() {
        // A lying backend: non-finite coordinates counted, yet bounds
        // reported. Every check must be inconclusive.
        let mut measurements = closed_cube();
        measurements.nonfinite_coordinate_count = 2;
        let report = evaluate_plan(
            &plan(vec![
                CheckSpec::simple(CheckKind::Bounds, true),
                CheckSpec::simple(CheckKind::FiniteCoordinates, true),
            ]),
            &object_id(),
            &MeasurementOutcome::Measured(measurements),
        );
        for result in &report.results {
            assert_eq!(result.status, CheckStatus::Inconclusive, "{result:?}");
            assert!(
                result
                    .reason
                    .as_deref()
                    .expect("reason")
                    .contains("inconsistent")
            );
        }
        assert!(report.topology.is_none());
        assert!(matches!(
            decide_promotion(&report),
            PromotionDecision::Reject { .. }
        ));
    }

    #[test]
    fn finite_coordinates_without_bounds_is_inconclusive() {
        let mut measurements = invalid_cube();
        measurements.nonfinite_coordinate_count = 0; // lying: counts say finite, bounds absent
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Bounds, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(measurements),
        );
        assert!(
            report
                .results
                .iter()
                .all(|result| { result.status == CheckStatus::Inconclusive })
        );
    }

    #[test]
    fn unpaired_bounds_are_inconclusive() {
        let mut measurements = closed_cube();
        measurements.bounds_min_m = None;
        let report = evaluate_plan(
            &plan(vec![CheckSpec::simple(CheckKind::Bounds, true)]),
            &object_id(),
            &MeasurementOutcome::Measured(measurements),
        );
        assert_eq!(
            report.result(CheckKind::Bounds).expect("result").status,
            CheckStatus::Inconclusive
        );
    }

    #[test]
    fn unavailable_measurement_makes_required_checks_inconclusive_and_blocks_promotion() {
        let report = evaluate_plan(
            &plan(vec![
                CheckSpec::simple(CheckKind::Bounds, true),
                CheckSpec::simple(CheckKind::FiniteCoordinates, true),
            ]),
            &object_id(),
            &MeasurementOutcome::Unavailable("blender exited with code 1".to_owned()),
        );
        for result in &report.results {
            assert_eq!(result.status, CheckStatus::Inconclusive, "{result:?}");
            assert!(
                result
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("measurement unavailable"))
            );
        }
        let decision = decide_promotion(&report);
        let PromotionDecision::Reject { reasons } = &decision else {
            panic!("required inconclusive checks must block promotion: {decision:?}");
        };
        assert_eq!(reasons.len(), 2);
    }

    // -- Promotion gate (R007) -------------------------------------------------

    #[test]
    fn required_fail_blocks_promotion_with_reasons() {
        let report = evaluate_plan(
            &plan(vec![
                CheckSpec::simple(CheckKind::Bounds, true),
                CheckSpec::simple(CheckKind::FiniteCoordinates, true),
            ]),
            &object_id(),
            &MeasurementOutcome::Measured(invalid_cube()),
        );
        let PromotionDecision::Reject { reasons } = decide_promotion(&report) else {
            panic!("invalid fixture must not promote");
        };
        assert_eq!(reasons.len(), 2, "both required checks fail: {reasons:?}");
        assert!(reasons.iter().any(|reason| reason.contains("bounds")));
        assert!(
            reasons
                .iter()
                .any(|reason| reason.contains("finite_coordinates"))
        );
    }

    #[test]
    fn optional_fail_does_not_block_promotion() {
        let report = evaluate_plan(
            &plan(vec![
                CheckSpec::simple(CheckKind::Bounds, true),
                dimensions_spec([2.0, 2.0, 2.0], 1e-6, false), // wrong expectation, optional
            ]),
            &object_id(),
            &MeasurementOutcome::Measured(closed_cube()),
        );
        assert_eq!(
            report.result(CheckKind::Dimensions).expect("result").status,
            CheckStatus::Fail
        );
        assert_eq!(decide_promotion(&report), PromotionDecision::Promote);
    }

    #[test]
    fn passing_report_promotes() {
        let report = evaluate_plan(
            &plan(vec![
                CheckSpec::simple(CheckKind::Bounds, true),
                CheckSpec::simple(CheckKind::FiniteCoordinates, true),
                CheckSpec::simple(CheckKind::Manifold, true),
                dimensions_spec([1.0, 1.0, 1.0], 1e-6, true),
            ]),
            &object_id(),
            &MeasurementOutcome::Measured(closed_cube()),
        );
        assert_eq!(decide_promotion(&report), PromotionDecision::Promote);
    }

    // -- Report serialization ---------------------------------------------------

    #[test]
    fn report_round_trips_through_serde() {
        let report = evaluate_plan(
            &plan(vec![
                CheckSpec::simple(CheckKind::Bounds, true),
                dimensions_spec([1.0, 1.0, 1.0], 1e-6, false),
            ]),
            &object_id(),
            &MeasurementOutcome::Measured(closed_cube()),
        );
        let json = serde_json::to_string(&report).expect("serialize");
        let back: CheckReport = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, report);
    }
}
