//! LM-018 spec-driven real-geometry fixture builder (DESIGN.md 14.1, 16).
//!
//! This module bridges the versioned benchmark specification
//! ([`libremodeler_core::benchmark::BenchmarkSpec`]) to the composable
//! hard-surface operations of [`crate::blender_ops`]. It executes a fixture's
//! ordered general-operation plan against a [`StagedScene`], building the real
//! geometry in Blender and returning the inspected measurements.
//!
//! **Generalization by construction (acceptance criterion A2):** the builder
//! dispatches *solely* on the general operation name carried by each
//! [`OperationStep`](libremodeler_core::benchmark::OperationStep). There is no
//! per-fixture branching, no fixture-id matching and no special-purpose code
//! path: a held-out variation is built by exactly the same dispatch as the
//! original, differing only in the data (dimensions/arrangement) its spec
//! steps carry. A step naming an operation outside the set this builder
//! dispatches is rejected with a structured error, so an unbuildable fixture
//! fails loudly instead of silently invoking a dedicated path.
//!
//! The dispatched operation set is the one the stepped-housing fixture family
//! composes from: `mesh.create_cube`, `mesh.create_cylinder`,
//! `object.transform`, the three `mesh.boolean_*` operations, `mesh.array`
//! and `mesh.inspect`. This is a documented limitation of the builder tier
//! (see the benchmark report's limitations), not a claim that the other
//! general operations are unavailable — they simply are not used by this
//! fixture family.

use std::path::Path;

use serde_json::Value;

use libremodeler_core::benchmark::{FixtureSpec, OperationStep};
use libremodeler_core::checks::GeometryMeasurements;
use libremodeler_core::error::ContractError;
use libremodeler_core::id::ObjectId;
use libremodeler_core::units::{Transform, Vector3};

use crate::blender_ops::{
    BooleanOperation, BooleanSolver, StagedScene, array_request, boolean_request,
    create_cube_request, create_cylinder_request, inspect_request, inspect_result,
    transform_request,
};

/// The outcome of building one fixture from its spec plan.
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltFixture {
    /// The fixture identifier this plan built.
    pub fixture_id: String,
    /// How many operation steps were executed.
    pub steps_executed: usize,
    /// The measurements captured from the plan's last `mesh.inspect` step,
    /// or `None` when the plan contains no inspection (the caller must then
    /// treat acceptance as unverifiable).
    pub measurements: Option<GeometryMeasurements>,
    /// The object id the captured measurements describe.
    pub measured_object_id: Option<String>,
    /// The staged native `.blend` file (the accepted revision once the
    /// mutating operations saved it).
    pub scene_path: std::path::PathBuf,
}

/// Executes a fixture's general-operation plan against a staged scene.
///
/// See the module documentation for the generalization guarantee: dispatch is
/// purely on the general operation name, with no per-fixture branching.
#[derive(Debug, Clone, Copy)]
pub struct FixtureBuilder<'a> {
    staged: &'a StagedScene,
}

impl<'a> FixtureBuilder<'a> {
    /// Creates a builder driving `staged`.
    #[must_use]
    pub fn new(staged: &'a StagedScene) -> Self {
        Self { staged }
    }

    /// Executes every operation of `fixture` in order and returns the captured
    /// measurements (from the plan's last `mesh.inspect` step, if any).
    ///
    /// # Errors
    ///
    /// Propagates any [`ContractError`] from the request builders, the bridge
    /// jobs or the result parsers, and rejects a step whose operation is
    /// outside the dispatched set with [`ContractError::InvalidField`].
    pub fn build(&self, fixture: &FixtureSpec) -> Result<BuiltFixture, ContractError> {
        let scene = self.staged.scene_path();
        let mut measurements: Option<GeometryMeasurements> = None;
        let mut measured_object_id: Option<String> = None;
        let mut steps_executed = 0usize;

        for step in &fixture.operations {
            if let Some(measured) = self.execute_step(scene, step)? {
                measurements = Some(measured);
                measured_object_id = step.object_id.clone();
            }
            steps_executed += 1;
        }

        Ok(BuiltFixture {
            fixture_id: fixture.id.clone(),
            steps_executed,
            measurements,
            measured_object_id,
            scene_path: scene.to_path_buf(),
        })
    }

    /// Executes one operation step. Returns the measurements when the step is
    /// a `mesh.inspect` (the only read-only, measuring operation), else
    /// `None`.
    fn execute_step(
        &self,
        scene: &Path,
        step: &OperationStep,
    ) -> Result<Option<GeometryMeasurements>, ContractError> {
        match step.op.as_str() {
            "mesh.create_cube" => {
                let size_m = require_f64(&step.args, "size_m")?;
                let request = create_cube_request(scene, size_m, &require_object_id(step)?)?;
                self.staged.run(&request)?;
                Ok(None)
            }
            "mesh.create_cylinder" => {
                let radius_m = require_f64(&step.args, "radius_m")?;
                let height_m = require_f64(&step.args, "height_m")?;
                let segments = require_u32(&step.args, "segments")?;
                let request = create_cylinder_request(
                    scene,
                    radius_m,
                    height_m,
                    segments,
                    &require_object_id(step)?,
                )?;
                self.staged.run(&request)?;
                Ok(None)
            }
            "object.transform" => {
                let translation = require_vector3(&step.args, "translation_m")?;
                let rotation = require_vector3(&step.args, "rotation_rad")?;
                let scale = require_f64(&step.args, "scale")?;
                let transform = Transform::try_new(vector3(translation)?, rotation, scale)?;
                let request = transform_request(scene, &require_object_id(step)?, &transform)?;
                self.staged.run(&request)?;
                Ok(None)
            }
            "mesh.boolean_union" | "mesh.boolean_difference" | "mesh.boolean_intersect" => {
                let operation = match step.op.as_str() {
                    "mesh.boolean_union" => BooleanOperation::Union,
                    "mesh.boolean_difference" => BooleanOperation::Difference,
                    _ => BooleanOperation::Intersect,
                };
                let target = require_object_id_from(step.target_id.as_deref(), "target_id")?;
                let operands = step
                    .operand_ids
                    .iter()
                    .map(|id| require_object_id_from(Some(id), "operand_ids"))
                    .collect::<Result<Vec<_>, _>>()?;
                let solver = parse_solver(step.args.get("solver"))?;
                let request = boolean_request(operation, scene, &target, &operands, solver)?;
                self.staged.run(&request)?;
                Ok(None)
            }
            "mesh.array" => {
                let count = require_u32(&step.args, "count")?;
                let offset = vector3(require_vector3(&step.args, "offset_m")?)?;
                let request = array_request(scene, &require_object_id(step)?, count, offset)?;
                self.staged.run(&request)?;
                Ok(None)
            }
            "mesh.inspect" => {
                let request = inspect_request(scene, &require_object_id(step)?)?;
                let response = self.staged.run(&request)?;
                let result = inspect_result(&response)?;
                Ok(Some(result.measurements))
            }
            other => Err(ContractError::invalid_field(
                "op",
                format!(
                    "'{other}' is not dispatched by the benchmark fixture builder; the \
                     stepped-housing family composes only from cube/cylinder creation, \
                     transform, boolean, array and inspect"
                ),
            )),
        }
    }
}

/// Parses an optional boolean solver argument (`"exact"` / `"fast"`; absent
/// selects the bridge default).
fn parse_solver(value: Option<&Value>) -> Result<Option<BooleanSolver>, ContractError> {
    match value {
        None => Ok(None),
        Some(Value::String(wire)) => match wire.as_str() {
            "exact" => Ok(Some(BooleanSolver::Exact)),
            "fast" => Ok(Some(BooleanSolver::Fast)),
            other => Err(ContractError::invalid_field(
                "args.solver",
                format!("must be 'exact' or 'fast', got '{other}'"),
            )),
        },
        Some(other) => Err(ContractError::invalid_field(
            "args.solver",
            format!("must be a string, got {other}"),
        )),
    }
}

/// Requires a finite f64 field in an operation's args object.
fn require_f64(args: &Value, field: &str) -> Result<f64, ContractError> {
    match args.get(field).and_then(Value::as_f64) {
        Some(value) if value.is_finite() => Ok(value),
        Some(_) => Err(ContractError::non_finite(format!("args.{field}"))),
        None => Err(ContractError::invalid_field(
            format!("args.{field}"),
            "must be a finite number",
        )),
    }
}

/// Requires a u32 field in an operation's args object.
fn require_u32(args: &Value, field: &str) -> Result<u32, ContractError> {
    match args.get(field).and_then(Value::as_u64) {
        Some(value) if value <= u32::MAX as u64 => Ok(value as u32),
        Some(_) => Err(ContractError::invalid_field(
            format!("args.{field}"),
            "must fit in a u32",
        )),
        None => Err(ContractError::invalid_field(
            format!("args.{field}"),
            "must be a non-negative integer",
        )),
    }
}

/// Requires a three-element finite numeric array in an operation's args.
fn require_vector3(args: &Value, field: &str) -> Result<[f64; 3], ContractError> {
    let Some(items) = args.get(field).and_then(Value::as_array) else {
        return Err(ContractError::invalid_field(
            format!("args.{field}"),
            "must be a three-element array",
        ));
    };
    if items.len() != 3 {
        return Err(ContractError::invalid_field(
            format!("args.{field}"),
            "must have exactly three elements",
        ));
    }
    let mut out = [0.0; 3];
    for (axis, item) in items.iter().enumerate() {
        let Some(number) = item.as_f64() else {
            return Err(ContractError::invalid_field(
                format!("args.{field}[{axis}]"),
                "must be a finite number",
            ));
        };
        if !number.is_finite() {
            return Err(ContractError::non_finite(format!("args.{field}[{axis}]")));
        }
        out[axis] = number;
    }
    Ok(out)
}

/// Builds a validated [`Vector3`] from a `[f64; 3]`.
fn vector3(values: [f64; 3]) -> Result<Vector3, ContractError> {
    Vector3::try_new(values[0], values[1], values[2])
}

/// Requires the step's `object_id` and validates it as an [`ObjectId`].
fn require_object_id(step: &OperationStep) -> Result<ObjectId, ContractError> {
    require_object_id_from(step.object_id.as_deref(), "object_id")
}

/// Validates an object-id string as an [`ObjectId`].
fn require_object_id_from(value: Option<&str>, field: &str) -> Result<ObjectId, ContractError> {
    let Some(value) = value else {
        return Err(ContractError::invalid_field(
            field,
            "operation step must name this object",
        ));
    };
    ObjectId::new(value)
}
