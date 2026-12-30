//! Typed bridge operations and the staged-scene lifecycle (LM-007;
//! DESIGN.md 7, 7.2, 8.2).
//!
//! This module builds validated [`BridgeRequest`]s for the composable mesh
//! operations implemented by the Python bridge
//! ([`BRIDGE_SCRIPT`](crate::blender::BRIDGE_SCRIPT)), owns the staged
//! native-file lifecycle ([`StagedScene`]) and parses the typed results
//! back out of bridge responses.
//!
//! Design constraints enforced here:
//!
//! - **Validation before execution**: every builder validates its
//!   arguments (finite positive dimensions in meters, radians for
//!   rotations, integer segment counts, absolute scene path, object id
//!   tokens via [`ObjectId`]) and returns [`ContractError::InvalidInput`]
//!   *before* any Blender job is spawned, naming the affected field or id.
//!   The bridge re-validates independently (it is the operation
//!   authority), so a rejected request never reaches — or modifies — the
//!   accepted revision file.
//! - **Explicit units and coordinate spaces**: length fields are suffixed
//!   `_m` (meters), angle fields `_radians`; the frame is Blender's native
//!   right-handed Z-up, which is the LibreModeler canonical frame (no axis
//!   conversion).
//! - **Stable object identity**: operations address objects by
//!   [`ObjectId`] (the `lm_object_id` custom property), never by display
//!   name.
//! - **Staged revisions** (DESIGN.md 7.3): a [`StagedScene`] binds one
//!   native `.blend` file; successful operations save back to it and
//!   [`StagedScene::accepted_revision_hash`] exposes its SHA-256 so tests
//!   can prove rejected operations leave the accepted revision unchanged.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use libremodeler_core::ContractError;
use libremodeler_core::RenderView;
use libremodeler_core::asset_delivery::{
    ExportedObjectEvidence, GltfContainerCounts, ReimportedObjectEvidence, SceneUnitFacts,
};
use libremodeler_core::checks::{
    CheckReport, GeometryMeasurements, PromotionDecision, decide_promotion,
};
use libremodeler_core::id::{MaterialId, ObjectId};
use libremodeler_core::material::{
    ImageDependencyReport, MaterialIntent, TextureReference, resolve_intent_images,
};
use libremodeler_core::storage::{StorageError, hash_file, sha256_hex};
use libremodeler_core::units::{Transform, Vector3};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::blender::{BlenderConfig, BridgeRequest, BridgeResponse, run_job};

/// Bridge operation name: describe the staged scene.
pub const OP_SCENE_DESCRIBE: &str = "scene.describe";
/// Bridge operation name: create a cylinder primitive.
pub const OP_CREATE_CYLINDER: &str = "mesh.create_cylinder";
/// Bridge operation name: create a cube primitive.
pub const OP_CREATE_CUBE: &str = "mesh.create_cube";
/// Bridge operation name: create a UV sphere primitive.
pub const OP_CREATE_SPHERE: &str = "mesh.create_sphere";
/// Bridge operation name: set an object's transform.
pub const OP_TRANSFORM: &str = "object.transform";
/// Bridge operation name: parent one object under another.
pub const OP_SET_PARENT: &str = "object.set_parent";
/// Bridge operation name: join source objects into a target object.
pub const OP_JOIN: &str = "object.join";
/// Bridge operation name: boolean union of operands into a target
/// (LM-016 hard-surface composition).
pub const OP_BOOLEAN_UNION: &str = "mesh.boolean_union";
/// Bridge operation name: boolean difference (operands subtracted from a
/// target; LM-016 hard-surface composition).
pub const OP_BOOLEAN_DIFFERENCE: &str = "mesh.boolean_difference";
/// Bridge operation name: boolean intersection (LM-016 hard-surface
/// composition).
pub const OP_BOOLEAN_INTERSECT: &str = "mesh.boolean_intersect";
/// Bridge operation name: bevel modifier application (LM-016).
pub const OP_BEVEL: &str = "mesh.bevel";
/// Bridge operation name: array pattern application (LM-016).
pub const OP_ARRAY: &str = "mesh.array";
/// Bridge operation name: apply an object's live modifier stack
/// (LM-016 general modifier application).
pub const OP_APPLY_MODIFIERS: &str = "object.apply_modifiers";
/// Bridge operation name: create a deterministic test-fixture object
/// (LM-008 acceptance fixtures: open and invalid mesh classes).
pub const OP_CREATE_FIXTURE: &str = "mesh.create_fixture";
/// Bridge operation name: measure one mesh object (read-only).
pub const OP_MESH_INSPECT: &str = "mesh.inspect";
/// Bridge operation name: render one inspection view (LM-009; read-only
/// w.r.t. the staged scene — DESIGN.md 6.3 visual inspection).
pub const OP_VIEW_RENDER: &str = "view.render";
/// Bridge operation name: assign a material intent to a tracked mesh
/// object (LM-019 material realization; DESIGN.md 9.1).
pub const OP_MATERIAL_ASSIGN: &str = "material.assign";
/// Bridge operation name: generate UVs for one tracked mesh object with
/// the documented initial method (LM-020; DESIGN.md 9.1; docs/uv.md).
pub const OP_UV_UNWRAP: &str = "mesh.uv_unwrap";
/// Bridge operation name: validate the UV assignment of one tracked mesh
/// object (read-only; LM-020; docs/uv.md).
pub const OP_UV_VALIDATE: &str = "mesh.uv_validate";
/// Bridge operation name: export tracked mesh objects to a new artifact
/// path (LM-021; DESIGN.md 8.1, 11.2; docs/export.md).
pub const OP_ASSET_EXPORT: &str = "asset.export";
/// Bridge operation name: import an artifact into an isolated workspace
/// and measure it (LM-021; docs/export.md).
pub const OP_ASSET_REIMPORT: &str = "asset.reimport";
/// The tested export format set (LM-021: "advertise other formats only
/// when tested"). Mirrors the bridge's `TESTED_EXPORT_FORMATS`; a format
/// enters the set only after the real-Blender export → re-import
/// fidelity evaluation (`crates/backends/tests/export_real.rs`) and
/// docs/export.md. FBX/STL/STEP require separate capability/fidelity
/// evaluation (LM-021 scope boundary) and are deliberately absent.
pub const TESTED_EXPORT_FORMATS: [&str; 1] = ["glb"];
/// Artifact extension per tested format (mirrors the bridge's
/// `EXPORT_FORMAT_EXTENSIONS`).
#[must_use]
pub fn export_format_extension(format: &str) -> Option<&'static str> {
    match format {
        "glb" => Some(".glb"),
        _ => None,
    }
}
/// Upper bound on render dimensions in pixels, mirrored by the bridge
/// (LM-009).
pub const MAX_DIMENSION_PX: u32 = 16_384;

// ---------------------------------------------------------------------------
// Request builders (validate before any job is spawned)
// ---------------------------------------------------------------------------

/// Validates and normalizes the staged scene path for a payload.
///
/// Scene paths travel through the JSON protocol as (lossy) strings, so
/// they must be absolute: the job's working directory is the job
/// directory, not the scene's directory, and relative paths would
/// resolve against the wrong location.
fn scene_path_string(scene_path: &Path) -> Result<String, ContractError> {
    if !scene_path.is_absolute() {
        return Err(ContractError::invalid_field(
            "scene_path",
            format!("must be an absolute path, got '{}'", scene_path.display()),
        ));
    }
    Ok(scene_path.to_string_lossy().into_owned())
}

/// Validates a finite, strictly positive length/scale argument.
fn positive_number(field: &str, value: f64) -> Result<f64, ContractError> {
    if !value.is_finite() {
        return Err(ContractError::non_finite(field));
    }
    if value <= 0.0 {
        return Err(ContractError::invalid_field(
            field,
            format!("must be greater than 0, got {value}"),
        ));
    }
    Ok(value)
}

/// Validates a radial segment count (Blender primitives need >= 3).
fn check_segments(value: u32) -> Result<u32, ContractError> {
    if value < 3 {
        return Err(ContractError::invalid_field(
            "segments",
            format!("must be at least 3, got {value}"),
        ));
    }
    Ok(value)
}

/// Builds a validated `scene.describe` request for the staged scene.
pub fn describe_request(scene_path: &Path) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    Ok(BridgeRequest::new(
        OP_SCENE_DESCRIBE,
        Some(json!({"scene_path": scene})),
    ))
}

/// Builds a validated `mesh.create_cylinder` request.
///
/// # Errors
///
/// [`ContractError::InvalidInput`] (or
/// [`ContractError::NonFiniteNumber`]) when `radius_m`/`height_m` are not
/// finite and positive, `segments` is below 3, or the scene path is not
/// absolute — before any job is spawned.
pub fn create_cylinder_request(
    scene_path: &Path,
    radius_m: f64,
    height_m: f64,
    segments: u32,
    object_id: &ObjectId,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    let radius_m = positive_number("radius_m", radius_m)?;
    let height_m = positive_number("height_m", height_m)?;
    let segments = check_segments(segments)?;
    Ok(BridgeRequest::new(
        OP_CREATE_CYLINDER,
        Some(json!({
            "scene_path": scene,
            "radius_m": radius_m,
            "height_m": height_m,
            "segments": segments,
            "object_id": object_id.as_str(),
        })),
    ))
}

/// Builds a validated `mesh.create_cube` request (`size_m` is the edge
/// length in meters).
///
/// # Errors
///
/// As [`create_cylinder_request`], with `size_m` in place of the radius
/// and height.
pub fn create_cube_request(
    scene_path: &Path,
    size_m: f64,
    object_id: &ObjectId,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    let size_m = positive_number("size_m", size_m)?;
    Ok(BridgeRequest::new(
        OP_CREATE_CUBE,
        Some(json!({
            "scene_path": scene,
            "size_m": size_m,
            "object_id": object_id.as_str(),
        })),
    ))
}

/// Builds a validated `mesh.create_sphere` request (UV sphere; `rings`
/// is the ring count, >= 2).
///
/// # Errors
///
/// As [`create_cylinder_request`], with `rings` additionally requiring
/// at least 2.
pub fn create_sphere_request(
    scene_path: &Path,
    radius_m: f64,
    segments: u32,
    rings: u32,
    object_id: &ObjectId,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    let radius_m = positive_number("radius_m", radius_m)?;
    let segments = check_segments(segments)?;
    if rings < 2 {
        return Err(ContractError::invalid_field(
            "rings",
            format!("must be at least 2, got {rings}"),
        ));
    }
    Ok(BridgeRequest::new(
        OP_CREATE_SPHERE,
        Some(json!({
            "scene_path": scene,
            "radius_m": radius_m,
            "segments": segments,
            "rings": rings,
            "object_id": object_id.as_str(),
        })),
    ))
}

/// Builds a validated `object.transform` request.
///
/// The transform is re-validated even though [`Transform`] is normally
/// constructed through a validating API: its fields are public, so a
/// struct literal could carry non-finite components.
///
/// # Errors
///
/// [`ContractError::NonFiniteNumber`] or [`ContractError::InvalidField`]
/// for a non-finite translation/rotation or non-positive scale, or a
/// non-absolute scene path.
pub fn transform_request(
    scene_path: &Path,
    object_id: &ObjectId,
    transform: &Transform,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    transform.validate()?;
    Ok(BridgeRequest::new(
        OP_TRANSFORM,
        Some(json!({
            "scene_path": scene,
            "object_id": object_id.as_str(),
            "translation_m": [
                transform.translation.x,
                transform.translation.y,
                transform.translation.z,
            ],
            "rotation_radians": transform.rotation_radians,
            "scale": transform.scale,
        })),
    ))
}

/// Builds a validated `object.set_parent` request.
///
/// # Errors
///
/// [`ContractError::InvalidField`] when `child_id` equals `parent_id` or
/// the scene path is not absolute. Deeper semantic checks (unknown ids,
/// cycles) are scene state and are enforced by the bridge.
pub fn set_parent_request(
    scene_path: &Path,
    child_id: &ObjectId,
    parent_id: &ObjectId,
    keep_world_transform: bool,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    if child_id == parent_id {
        return Err(ContractError::invalid_field(
            "parent_id",
            format!("must differ from child_id ('{}')", child_id.as_str()),
        ));
    }
    Ok(BridgeRequest::new(
        OP_SET_PARENT,
        Some(json!({
            "scene_path": scene,
            "child_id": child_id.as_str(),
            "parent_id": parent_id.as_str(),
            "keep_world_transform": keep_world_transform,
        })),
    ))
}

/// Builds a validated `object.join` request: `source_ids` are merged into
/// `target_id` (which survives with the combined geometry).
///
/// # Errors
///
/// [`ContractError::InvalidField`] when `source_ids` is empty, contains
/// duplicates, or contains `target_id`, or when the scene path is not
/// absolute. Existence and mesh-type checks are scene state and are
/// enforced by the bridge.
pub fn join_request(
    scene_path: &Path,
    target_id: &ObjectId,
    source_ids: &[ObjectId],
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    if source_ids.is_empty() {
        return Err(ContractError::invalid_field(
            "source_ids",
            "must not be empty",
        ));
    }
    for (index, source) in source_ids.iter().enumerate() {
        for previous in &source_ids[..index] {
            if source == previous {
                return Err(ContractError::invalid_field(
                    "source_ids",
                    format!("contains duplicate id '{}'", source.as_str()),
                ));
            }
        }
        if source == target_id {
            return Err(ContractError::invalid_field(
                "source_ids",
                format!("must not contain target_id '{}'", target_id.as_str()),
            ));
        }
    }
    Ok(BridgeRequest::new(
        OP_JOIN,
        Some(json!({
            "scene_path": scene,
            "target_id": target_id.as_str(),
            "source_ids": source_ids
                .iter()
                .map(ObjectId::as_str)
                .collect::<Vec<_>>(),
        })),
    ))
}

/// Boolean composition kind for the LM-016 boolean operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BooleanOperation {
    /// [`OP_BOOLEAN_UNION`]: merge the operands' volume into the target.
    Union,
    /// [`OP_BOOLEAN_DIFFERENCE`]: subtract the operands' volume from the
    /// target.
    Difference,
    /// [`OP_BOOLEAN_INTERSECT`]: keep only the volume shared with the
    /// operands.
    Intersect,
}

impl BooleanOperation {
    /// The bridge operation name for this kind.
    #[must_use]
    pub fn operation_name(self) -> &'static str {
        match self {
            Self::Union => OP_BOOLEAN_UNION,
            Self::Difference => OP_BOOLEAN_DIFFERENCE,
            Self::Intersect => OP_BOOLEAN_INTERSECT,
        }
    }
}

/// Boolean solver selection for LM-016 boolean operations.
///
/// Serialized as the bridge's lowercase wire form (`"exact"` / `"fast"`).
/// The bridge probes the running Blender build for the solver's
/// availability and reports a capability gap when it is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BooleanSolver {
    /// Blender's exact solver (the bridge default).
    Exact,
    /// Blender's fast (approximate) solver.
    Fast,
}

impl BooleanSolver {
    fn wire(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Fast => "fast",
        }
    }
}

/// Bevel limit-method selection for `mesh.bevel` (LM-016).
///
/// Serialized as the bridge's lowercase wire form (`"none"` / `"angle"` /
/// `"weight"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BevelLimitMethod {
    /// Bevel every edge.
    None,
    /// Bevel edges whose adjacent faces exceed the angle limit.
    Angle,
    /// Bevel edges by their per-edge bevel weight.
    Weight,
}

impl BevelLimitMethod {
    fn wire(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Angle => "angle",
            Self::Weight => "weight",
        }
    }
}

/// Validates that every component of a named vector argument is finite.
fn finite_vector(field: &str, vector: Vector3) -> Result<(), ContractError> {
    for (axis, value) in [("x", vector.x), ("y", vector.y), ("z", vector.z)] {
        if !value.is_finite() {
            return Err(ContractError::non_finite(format!("{field}.{axis}")));
        }
    }
    Ok(())
}

/// Builds a validated LM-016 boolean request.
///
/// Preconditions enforced here (the bridge re-validates against the
/// loaded scene): `operand_ids` is non-empty, contains no duplicates and
/// excludes `target_id`; the scene path is absolute. Scene-state
/// preconditions (target and operands exist and are meshes) and the
/// solver capability probe are enforced by the bridge.
///
/// # Errors
///
/// [`ContractError::InvalidField`] when `operand_ids` is empty, contains
/// duplicates or includes the target, or the scene path is not absolute.
pub fn boolean_request(
    operation: BooleanOperation,
    scene_path: &Path,
    target_id: &ObjectId,
    operand_ids: &[ObjectId],
    solver: Option<BooleanSolver>,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    if operand_ids.is_empty() {
        return Err(ContractError::invalid_field(
            "operand_ids",
            "must not be empty",
        ));
    }
    for (index, operand) in operand_ids.iter().enumerate() {
        for previous in &operand_ids[..index] {
            if operand == previous {
                return Err(ContractError::invalid_field(
                    "operand_ids",
                    format!("contains duplicate id '{}'", operand.as_str()),
                ));
            }
        }
        if operand == target_id {
            return Err(ContractError::invalid_field(
                "operand_ids",
                format!("must not contain target_id '{}'", target_id.as_str()),
            ));
        }
    }
    let mut payload = json!({
        "scene_path": scene,
        "target_id": target_id.as_str(),
        "operand_ids": operand_ids
            .iter()
            .map(ObjectId::as_str)
            .collect::<Vec<_>>(),
    });
    if let Some(solver) = solver {
        payload["solver"] = json!(solver.wire());
    }
    Ok(BridgeRequest::new(
        operation.operation_name(),
        Some(payload),
    ))
}

/// Builds a validated `mesh.bevel` request (LM-016).
///
/// Preconditions enforced here (the bridge re-validates against the
/// loaded scene): `width_m` is finite and greater than zero, `segments`
/// is at least 1, `angle_radians` (when present) is finite and at least
/// 0, and the scene path is absolute. The target object must exist and
/// be a mesh; the bridge enforces that.
///
/// # Errors
///
/// [`ContractError::NonFiniteNumber`] for non-finite dimensions or
/// angles, [`ContractError::InvalidField`] for out-of-range values or a
/// non-absolute scene path.
pub fn bevel_request(
    scene_path: &Path,
    object_id: &ObjectId,
    width_m: f64,
    segments: u32,
    limit_method: BevelLimitMethod,
    angle_radians: Option<f64>,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    let width_m = positive_number("width_m", width_m)?;
    if segments < 1 {
        return Err(ContractError::invalid_field(
            "segments",
            format!("must be at least 1, got {segments}"),
        ));
    }
    if let Some(angle) = angle_radians {
        if !angle.is_finite() {
            return Err(ContractError::non_finite("angle_radians"));
        }
        if angle < 0.0 {
            return Err(ContractError::invalid_field(
                "angle_radians",
                format!("must be at least 0, got {angle}"),
            ));
        }
    }
    let mut payload = json!({
        "scene_path": scene,
        "object_id": object_id.as_str(),
        "width_m": width_m,
        "segments": segments,
        "limit_method": limit_method.wire(),
    });
    if let Some(angle) = angle_radians {
        payload["angle_radians"] = json!(angle);
    }
    Ok(BridgeRequest::new(OP_BEVEL, Some(payload)))
}

/// Builds a validated `mesh.array` request (LM-016).
///
/// `offset_m` is the constant object-space offset between instances;
/// `count` of 1 is the identity pattern. Relative and object offsets are
/// out of scope (the bridge documents the same limitation).
///
/// # Errors
///
/// [`ContractError::InvalidField`] when `count` is below 1 or the scene
/// path is not absolute; [`ContractError::NonFiniteNumber`] when a
/// component of `offset_m` is not finite.
pub fn array_request(
    scene_path: &Path,
    object_id: &ObjectId,
    count: u32,
    offset_m: Vector3,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    if count < 1 {
        return Err(ContractError::invalid_field(
            "count",
            format!("must be at least 1, got {count}"),
        ));
    }
    finite_vector("offset_m", offset_m)?;
    Ok(BridgeRequest::new(
        OP_ARRAY,
        Some(json!({
            "scene_path": scene,
            "object_id": object_id.as_str(),
            "count": count,
            "offset_m": [offset_m.x, offset_m.y, offset_m.z],
        })),
    ))
}

/// Builds a validated `object.apply_modifiers` request (LM-016).
///
/// The bridge applies every live modifier on the object in stack order
/// and records each application; an empty stack is a successful no-op.
///
/// # Errors
///
/// [`ContractError::InvalidField`] when the scene path is not absolute.
pub fn apply_modifiers_request(
    scene_path: &Path,
    object_id: &ObjectId,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    Ok(BridgeRequest::new(
        OP_APPLY_MODIFIERS,
        Some(json!({
            "scene_path": scene,
            "object_id": object_id.as_str(),
        })),
    ))
}

/// A deterministic test-fixture kind for [`OP_CREATE_FIXTURE`] (LM-008
/// acceptance criteria: "known closed, open and invalid mesh fixtures").
/// The closed class is the existing [`OP_CREATE_CUBE`] primitive; these
/// kinds cover the open and invalid classes. They are fixture generators,
/// not modeling operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixtureKind {
    /// A single quad: an open surface with four boundary edges.
    OpenPlane,
    /// A cube with one NaN vertex coordinate: the invalid class that
    /// exercises the finite-coordinates check and the promotion gate.
    NonfiniteCube,
}

impl FixtureKind {
    /// The wire token the bridge expects (mirrors `FIXTURE_KINDS` in
    /// `adapters/blender/lm_bridge.py`).
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenPlane => "open_plane",
            Self::NonfiniteCube => "nonfinite_cube",
        }
    }
}

impl std::str::FromStr for FixtureKind {
    type Err = ContractError;

    /// Parses a wire token into a [`FixtureKind`].
    ///
    /// # Errors
    ///
    /// [`ContractError::InvalidInput`] on `kind` for unknown tokens.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "open_plane" => Ok(Self::OpenPlane),
            "nonfinite_cube" => Ok(Self::NonfiniteCube),
            other => Err(ContractError::invalid_field(
                "kind",
                format!("must be one of 'open_plane', 'nonfinite_cube', got '{other}'"),
            )),
        }
    }
}

/// Builds a validated `mesh.create_fixture` request.
///
/// # Errors
///
/// As [`create_cube_request`]: non-finite or non-positive `size_m`, or a
/// relative scene path — before any job is spawned.
pub fn create_fixture_request(
    scene_path: &Path,
    kind: FixtureKind,
    size_m: f64,
    object_id: &ObjectId,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    let size_m = positive_number("size_m", size_m)?;
    Ok(BridgeRequest::new(
        OP_CREATE_FIXTURE,
        Some(json!({
            "scene_path": scene,
            "object_id": object_id.as_str(),
            "kind": kind.as_str(),
            "size_m": size_m,
        })),
    ))
}

/// Builds a validated `mesh.inspect` request (read-only measurement of
/// one tracked mesh object).
///
/// # Errors
///
/// [`ContractError::InvalidInput`] when the scene path is not absolute —
/// before any job is spawned.
pub fn inspect_request(
    scene_path: &Path,
    object_id: &ObjectId,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    Ok(BridgeRequest::new(
        OP_MESH_INSPECT,
        Some(json!({
            "scene_path": scene,
            "object_id": object_id.as_str(),
        })),
    ))
}

/// Builds a validated `mesh.uv_unwrap` request (LM-020; DESIGN.md 9.1;
/// docs/uv.md).
///
/// The unwrap method and its parameters are fixed by the operation
/// contract (documented in `docs/uv.md` and pinned by the bridge): there
/// are no per-call knobs, so repeated unwraps of the same geometry
/// reproduce the same UV coordinates.
///
/// # Errors
///
/// [`ContractError::InvalidInput`] when the scene path is not absolute —
/// before any job is spawned.
pub fn uv_unwrap_request(
    scene_path: &Path,
    object_id: &ObjectId,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    Ok(BridgeRequest::new(
        OP_UV_UNWRAP,
        Some(json!({
            "scene_path": scene,
            "object_id": object_id.as_str(),
        })),
    ))
}

/// Builds a validated `mesh.uv_validate` request (LM-020; read-only UV
/// validation — docs/uv.md).
///
/// # Errors
///
/// [`ContractError::InvalidInput`] when the scene path is not absolute —
/// before any job is spawned.
pub fn uv_validate_request(
    scene_path: &Path,
    object_id: &ObjectId,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    Ok(BridgeRequest::new(
        OP_UV_VALIDATE,
        Some(json!({
            "scene_path": scene,
            "object_id": object_id.as_str(),
        })),
    ))
}

/// Validates and normalizes an artifact target path for an export
/// payload.
///
/// Artifact paths travel through the JSON protocol as (lossy) strings
/// and must be absolute, carry the format's extension, and differ from
/// the native scene path (DESIGN.md 11.2: deliverables never replace
/// native sources).
fn artifact_path_string(
    target: &Path,
    extension: &str,
    field: &str,
) -> Result<String, ContractError> {
    if !target.is_absolute() {
        return Err(ContractError::invalid_field(
            field,
            format!("must be an absolute path, got '{}'", target.display()),
        ));
    }
    let normalized = target.to_string_lossy().into_owned();
    if !normalized.ends_with(extension) {
        return Err(ContractError::invalid_field(
            field,
            format!("must end with {extension}, got '{}'", target.display()),
        ));
    }
    Ok(normalized)
}

/// Builds a validated `asset.export` request (LM-021).
///
/// Pre-spawn gates mirror the bridge contract so a bad request never
/// reaches Blender:
///
/// - `format` must be in [`TESTED_EXPORT_FORMATS`] (the tested set;
///   anything else is a typed missing-capability error — DESIGN.md 8.1
///   "supported formats");
/// - `target_path` must be absolute, carry the format's extension and
///   differ from the native scene path (DESIGN.md 11.2);
/// - `object_ids` must be duplicate-free (an empty slice omits the
///   field: export every tracked mesh object).
///
/// The new-path-by-default policy itself (existing target refused
/// unless `overwrite` is true) is enforced by the bridge, where the
/// filesystem state is observed.
///
/// # Errors
///
/// [`ContractError::MissingCapability`] for an untested format;
/// [`ContractError::InvalidField`] / [`ContractError::NonFiniteNumber`]
/// for malformed paths or duplicate object ids.
pub fn asset_export_request(
    scene_path: &Path,
    object_ids: &[ObjectId],
    format: &str,
    target_path: &Path,
    overwrite: bool,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    if !TESTED_EXPORT_FORMATS.contains(&format) {
        return Err(ContractError::missing_capability(format!(
            "export format '{format}' is not in the tested set {} (formats are \
             advertised only after the export/re-import fidelity evaluation; \
             docs/export.md)",
            TESTED_EXPORT_FORMATS.join(", ")
        )));
    }
    let extension = export_format_extension(format).expect("every tested format has an extension");
    let target = artifact_path_string(target_path, extension, "target_path")?;
    if target == scene {
        return Err(ContractError::invalid_field(
            "target_path",
            "must differ from the native scene_path",
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for id in object_ids {
        if !seen.insert(id.as_str()) {
            return Err(ContractError::invalid_field(
                "object_ids",
                format!("contains duplicate id '{}'", id.as_str()),
            ));
        }
    }
    let mut payload = json!({
        "scene_path": scene,
        "format": format,
        "target_path": target,
        "overwrite": overwrite,
    });
    if !object_ids.is_empty() {
        let ids: Vec<&str> = object_ids.iter().map(ObjectId::as_str).collect();
        payload
            .as_object_mut()
            .expect("json object")
            .insert("object_ids".to_string(), json!(ids));
    }
    Ok(BridgeRequest::new(OP_ASSET_EXPORT, Some(payload)))
}

/// Builds a validated `asset.reimport` request (LM-021).
///
/// The payload carries **no scene path**: re-import runs in an isolated
/// workspace (a fresh factory-startup Blender process that never loads
/// the native file). Pre-spawn gates: absolute path, `.glb` extension,
/// and an existing file (fail fast before the job is spawned; the
/// bridge re-checks).
///
/// # Errors
///
/// [`ContractError::InvalidField`] for a malformed path or a missing
/// artifact.
pub fn asset_reimport_request(glb_path: &Path) -> Result<BridgeRequest, ContractError> {
    let path = artifact_path_string(glb_path, ".glb", "glb_path")?;
    if !glb_path.is_file() {
        return Err(ContractError::invalid_field(
            "glb_path",
            format!("artifact does not exist: '{}'", glb_path.display()),
        ));
    }
    Ok(BridgeRequest::new(
        OP_ASSET_REIMPORT,
        Some(json!({ "glb_path": path })),
    ))
}

/// Lower-case wire token for a [`RenderView`] (the bridge view
/// vocabulary; exactly the seven core variants — LM-009).
/// The lower-case wire token of a view (also used as the inspection image
/// file stem by the deterministic workflow, LM-010).
#[must_use]
pub fn render_view_token(view: RenderView) -> &'static str {
    match view {
        RenderView::Front => "front",
        RenderView::Back => "back",
        RenderView::Left => "left",
        RenderView::Right => "right",
        RenderView::Top => "top",
        RenderView::Bottom => "bottom",
        RenderView::Perspective => "perspective",
    }
}

/// Compute device for a render job (LM-009 requirement: configurable
/// CPU/GPU renderer settings without requiring a GPU).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RenderDevice {
    /// Force the CPU device (Blender's default; headless-proven).
    Cpu,
    /// Request the GPU device. Blender falls back to CPU gracefully when
    /// no GPU compute device is available (probe-verified on Blender
    /// 5.3.0), so a GPU is never *required*.
    Gpu,
}

impl RenderDevice {
    /// The lower-case wire token (`cpu` / `gpu`).
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }
}

impl std::str::FromStr for RenderDevice {
    type Err = ContractError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "cpu" => Ok(Self::Cpu),
            "gpu" => Ok(Self::Gpu),
            other => Err(ContractError::invalid_field(
                "device",
                format!("must be 'cpu' or 'gpu', got '{other}'"),
            )),
        }
    }
}

/// Validates the render output path: absolute, clean (no `..`
/// components) and a `.png` file name.
///
/// The bridge normalizes `output_path` with `os.path.abspath`; requiring
/// a clean absolute path here keeps the Rust-side string identical to the
/// bridge's normalized echo, so the post-job echo check can compare
/// exactly.
fn output_path_string(output_path: &Path) -> Result<String, ContractError> {
    if !output_path.is_absolute() {
        return Err(ContractError::invalid_field(
            "output_path",
            format!("must be an absolute path, got '{}'", output_path.display()),
        ));
    }
    if output_path
        .components()
        .any(|component| component == std::path::Component::ParentDir)
    {
        return Err(ContractError::invalid_field(
            "output_path",
            format!(
                "must not contain '..' components, got '{}'",
                output_path.display()
            ),
        ));
    }
    let text = output_path.to_string_lossy().into_owned();
    if !text.ends_with(".png") {
        return Err(ContractError::invalid_field(
            "output_path",
            format!("must end with '.png', got '{text}'"),
        ));
    }
    Ok(text)
}

/// Validates one render dimension (LM-009: configurable resolution).
fn validate_dimension(field: &str, value: u32) -> Result<u32, ContractError> {
    if value == 0 || value > MAX_DIMENSION_PX {
        return Err(ContractError::invalid_field(
            field,
            format!("must be between 1 and {MAX_DIMENSION_PX}, got {value}"),
        ));
    }
    Ok(value)
}

/// Builds a validated `view.render` request (LM-009; DESIGN.md 6.3).
///
/// All validation runs *before* any job is spawned: view/device tokens,
/// image dimensions in `1..=16384`, and an absolute, clean `.png`
/// output path distinct from the scene path. The bridge re-validates
/// independently (it is the operation authority). The scene *file* is
/// not checked here — builders stay pure; the staged-file existence
/// check belongs to [`StagedScene::render_view`] (orchestration).
///
/// # Errors
///
/// [`ContractError::InvalidField`] for any invalid argument, naming the
/// affected field.
pub fn render_request(
    scene_path: &Path,
    view: RenderView,
    output_path: &Path,
    width_px: u32,
    height_px: u32,
    device: RenderDevice,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    let output = output_path_string(output_path)?;
    if output == scene {
        return Err(ContractError::invalid_field(
            "output_path",
            "must differ from scene_path",
        ));
    }
    validate_dimension("width_px", width_px)?;
    validate_dimension("height_px", height_px)?;
    Ok(BridgeRequest::new(
        OP_VIEW_RENDER,
        Some(json!({
            "scene_path": scene,
            "view": render_view_token(view),
            "output_path": output,
            "width_px": width_px,
            "height_px": height_px,
            "device": device.as_str(),
        })),
    ))
}

/// Builds the wire JSON of one resolved texture reference: the absolute
/// resolved path plus the explicit color space (and the recorded
/// checksum when present). Returns `None` when `reference` is `None`.
///
/// The report is known clean when this runs, so every referenced image
/// has a resolved entry; the error fallback is unreachable in practice
/// and only guards against future resolver drift.
fn resolved_texture_json(
    report: &ImageDependencyReport,
    reference: Option<&TextureReference>,
) -> Result<Option<Value>, ContractError> {
    let Some(reference) = reference else {
        return Ok(None);
    };
    let Some(resolved) = report
        .resolved
        .iter()
        .find(|image| &image.reference == reference)
        .map(|image| image.absolute_path.clone())
    else {
        return Err(ContractError::invalid_field(
            "intent images",
            format!(
                "'{}' was not resolved although the report was clean",
                reference.path
            ),
        ));
    };
    let mut value = json!({
        "path": resolved.to_string_lossy(),
        "color_space": reference.color_space.wire(),
    });
    if let Some(checksum) = &reference.sha256 {
        value["sha256"] = json!(checksum);
    }
    Ok(Some(value))
}

/// Builds a validated `material.assign` request (LM-019; DESIGN.md 9.1).
///
/// The intent is re-validated here even though [`MaterialIntent`] is
/// normally constructed through a validating API: its fields are public,
/// so a struct literal could carry out-of-range or non-finite components.
/// Every image reference is then resolved against `project_root` through
/// the core resolver *before* any job is spawned — the bridge only ever
/// receives absolute, safely-resolved paths (existence, canonical
/// containment and checksums are the resolver's job, tested in core).
/// When any reference cannot be resolved, the request is refused with an
/// exhaustive report of every problem; no job runs and the scene is never
/// touched.
///
/// `require_uvs` is caller policy (LM-020): when true and the intent
/// carries image references, the bridge fails the request *before any
/// mutation* if the target object has no UV layer (a requested texture
/// deliverable requires UV coordinates). The default (false) keeps the
/// LM-019 permissive behavior: the material is assigned and the
/// missing-UV gap is recorded in the result.
///
/// # Errors
///
/// [`ContractError::InvalidField`] for a non-absolute scene path, an
/// invalid intent or a dirty image dependency report (the reason lists
/// every missing/mismatched image together);
/// [`ContractError::NonFiniteNumber`] for non-finite intent components.
pub fn material_assign_request(
    scene_path: &Path,
    project_root: &Path,
    object_id: &ObjectId,
    material_id: &MaterialId,
    intent: &MaterialIntent,
    require_uvs: bool,
) -> Result<BridgeRequest, ContractError> {
    let scene = scene_path_string(scene_path)?;
    intent.validate()?;
    let report = resolve_intent_images(project_root, intent);
    if !report.is_clean() {
        return Err(ContractError::invalid_field(
            "intent images",
            report.describe_issues(),
        ));
    }
    let base_color_image = resolved_texture_json(&report, intent.base_color_image.as_ref())?;
    let roughness_image = resolved_texture_json(&report, intent.roughness_image.as_ref())?;
    let normal_image = resolved_texture_json(&report, intent.normal_image.as_ref())?;
    Ok(BridgeRequest::new(
        OP_MATERIAL_ASSIGN,
        Some(json!({
            "scene_path": scene,
            "object_id": object_id.as_str(),
            "material_id": material_id.as_str(),
            "intent": {
                "base_color": intent.base_color,
                "roughness": intent.roughness,
                "metallic": intent.metallic,
                "base_color_image": base_color_image,
                "roughness_image": roughness_image,
                "normal_image": normal_image,
            },
            "require_uvs": require_uvs,
        })),
    ))
}

// ---------------------------------------------------------------------------
// Staged native files (DESIGN.md 7.3)
// ---------------------------------------------------------------------------

/// One staged native scene file plus the job machinery to operate on it.
///
/// The scene starts unstaged (no file): the bridge then operates on a
/// cleared empty scene. The first successful mutation saves the accepted
/// revision to [`StagedScene::scene_path`]; later operations load that
/// file, mutate it and save the new accepted revision back. Each
/// [`StagedScene::run`] uses a fresh `job-NNNN` subdirectory, so per-job
/// diagnostics (request, response, Blender log) never overwrite each other.
#[derive(Debug)]
pub struct StagedScene {
    root: PathBuf,
    scene_path: PathBuf,
    config: BlenderConfig,
    job_count: AtomicU32,
    /// SHA-256 of the last revision promoted through the check gate
    /// (LM-008; DESIGN.md 7.3). `None` until a revision is promoted.
    promoted_revision: Option<String>,
}

impl StagedScene {
    /// Creates a handle for `<root>/<tag>.blend` driven by `config`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, tag: &str, config: BlenderConfig) -> Self {
        let root = root.into();
        let scene_path = root.join(format!("{tag}.blend"));
        Self {
            root,
            scene_path,
            config,
            job_count: AtomicU32::new(0),
            promoted_revision: None,
        }
    }

    /// The staged native `.blend` file (the accepted revision once saved).
    #[must_use]
    pub fn scene_path(&self) -> &Path {
        &self.scene_path
    }

    /// The staging root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// SHA-256 of the accepted revision file, or `None` while the scene
    /// is unstaged (no file yet).
    ///
    /// # Errors
    ///
    /// [`StorageError`] when the file exists but cannot be read.
    pub fn accepted_revision_hash(&self) -> Result<Option<String>, StorageError> {
        if self.scene_path.is_file() {
            Ok(Some(hash_file(&self.scene_path)?))
        } else {
            Ok(None)
        }
    }

    /// SHA-256 of the last revision promoted through [`Self::promote`],
    /// or `None` while no revision has been promoted (LM-008;
    /// DESIGN.md 7.3).
    #[must_use]
    pub fn promoted_revision(&self) -> Option<&str> {
        self.promoted_revision.as_deref()
    }

    /// Runs one bridge job against this staged scene in a fresh job
    /// directory.
    ///
    /// # Errors
    ///
    /// As [`run_job`]: invalid requests, missing executables, deadline
    /// expiry and backend failures propagate unchanged.
    pub fn run(&self, request: &BridgeRequest) -> Result<BridgeResponse, ContractError> {
        let index = self.job_count.fetch_add(1, Ordering::Relaxed);
        let workdir = self.root.join(format!("job-{index:04}"));
        run_job(&self.config, &workdir, request)
    }

    /// The promotion gate (LM-008; DESIGN.md 7.3 — "validate staged
    /// output before promoting it to the current revision ... mark the
    /// failed revision unusable").
    ///
    /// Promotes the staged revision only when no *required* check of
    /// `report` is `Fail` or `Inconclusive` (core
    /// [`decide_promotion`](libremodeler_core::checks::decide_promotion)).
    ///
    /// - **Promote**: requires the staged file to exist (a mutation must
    ///   have saved it); records its SHA-256 as the promoted revision
    ///   and returns [`PromotionOutcome::Promoted`].
    /// - **Reject**: the staged file is *not* promoted — it is marked
    ///   unusable as the current revision by withholding promotion;
    ///   [`Self::promoted_revision`] stays unchanged and the reasons
    ///   name each blocking check.
    ///
    /// # Errors
    ///
    /// [`ContractError::InvalidField`] on `scene_path` when the decision
    /// is Promote but no staged revision exists yet (nothing to promote);
    /// [`ContractError::InternalFault`] when the staged file exists but
    /// cannot be read or hashed.
    pub fn promote(&mut self, report: &CheckReport) -> Result<PromotionOutcome, ContractError> {
        match decide_promotion(report) {
            PromotionDecision::Promote => {
                let hash = match self.accepted_revision_hash() {
                    Ok(Some(hash)) => hash,
                    Ok(None) => {
                        return Err(ContractError::invalid_field(
                            "scene_path",
                            "no staged revision to promote; run a mutating \
                             operation first",
                        ));
                    }
                    Err(error) => {
                        return Err(ContractError::InternalFault {
                            detail: format!("staged revision could not be hashed: {error}"),
                        });
                    }
                };
                self.promoted_revision = Some(hash.clone());
                Ok(PromotionOutcome::Promoted {
                    revision_hash: hash,
                })
            }
            PromotionDecision::Reject { reasons } => Ok(PromotionOutcome::Rejected { reasons }),
        }
    }

    /// Renders one inspection view of the staged scene (LM-009;
    /// DESIGN.md 6.3 visual inspection).
    ///
    /// The scene must already be staged (a mutating operation must have
    /// saved it); render itself is **read-only** — the accepted revision
    /// file is never written, so [`StagedScene::accepted_revision_hash`]
    /// is unchanged across the job.
    ///
    /// The pipeline fails closed (LM-009 acceptance: "missing or failed
    /// renders cannot be reported as successful visual inspection"):
    ///
    /// 1. pre-spawn: the builder validates all arguments and the staged
    ///    file must exist;
    /// 2. the job runs through the normal bridge protocol;
    /// 3. post-job: [`view_render_result`] type-checks the bridge result,
    ///    the echo is cross-checked against the request (a lying backend
    ///    fails), and [`verify_render_output`] requires a non-empty,
    ///    valid PNG whose IHDR dimensions match the request before any
    ///    hash is recorded.
    ///
    /// # Errors
    ///
    /// - [`ContractError::InvalidField`] for invalid arguments or an
    ///   unstaged scene;
    /// - as [`StagedScene::run`] for job-level failures (missing
    ///   executable, deadline, bridge-reported errors);
    /// - [`ContractError::BackendFailure`] when the result or the output
    ///   file does not corroborate a successful render;
    /// - [`ContractError::InternalFault`] when the normalized image
    ///   cannot be written or the revision cannot be hashed.
    pub fn render_view(
        &self,
        view: RenderView,
        output_path: &Path,
        width_px: u32,
        height_px: u32,
        device: RenderDevice,
    ) -> Result<VerifiedRender, ContractError> {
        if !self.scene_path.is_file() {
            return Err(ContractError::invalid_field(
                "scene_path",
                format!(
                    "scene is not staged yet: '{}'; run a mutating operation \
                     first",
                    self.scene_path.display()
                ),
            ));
        }
        let request = render_request(
            &self.scene_path,
            view,
            output_path,
            width_px,
            height_px,
            device,
        )?;
        let response = self.run(&request)?;
        let result = view_render_result(&response)?;
        check_render_echo(
            &result,
            view,
            &self.scene_path,
            output_path,
            width_px,
            height_px,
            device,
        )?;
        let provenance = verify_render_output(output_path, &self.scene_path, width_px, height_px)?;
        Ok(VerifiedRender {
            result,
            view,
            image_sha256: provenance.image_sha256,
            revision_sha256: provenance.revision_sha256,
            output_path: output_path.to_path_buf(),
        })
    }
}

/// The outcome of [`StagedScene::promote`] (LM-008; DESIGN.md 7.3).
#[derive(Debug, Clone, PartialEq)]
pub enum PromotionOutcome {
    /// The staged revision passed its required checks and was promoted
    /// to the current revision.
    Promoted {
        /// SHA-256 of the promoted revision file.
        revision_hash: String,
    },
    /// The staged revision failed a required check (or its measurement
    /// was inconclusive) and was **not** promoted; it must not be
    /// treated as the accepted revision.
    Rejected {
        /// One reason per blocking (required fail/inconclusive) check.
        reasons: Vec<String>,
    },
}

// ---------------------------------------------------------------------------
// Typed results
// ---------------------------------------------------------------------------

/// A transform as reported by the bridge: meters, radians (XYZ Euler,
/// right-handed), uniform scale — the canonical frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeTransform {
    /// World translation in meters.
    pub translation_m: [f64; 3],
    /// World rotation in radians (X, then Y, then Z).
    pub rotation_radians: [f64; 3],
    /// Uniform world scale factor.
    pub scale: f64,
}

impl BridgeTransform {
    /// Converts to the canonical [`Transform`], re-validating the values.
    ///
    /// # Errors
    ///
    /// As [`Transform::try_new`]: non-finite components or non-positive
    /// scale (a bridge reporting such a transform is a backend failure
    /// upstream, but converting defensively never hurts).
    pub fn to_transform(&self) -> Result<Transform, ContractError> {
        let translation = Vector3::try_new(
            self.translation_m[0],
            self.translation_m[1],
            self.translation_m[2],
        )?;
        Transform::try_new(translation, self.rotation_radians, self.scale)
    }
}

/// One object entry of a `scene.describe` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectRecord {
    /// Stable object id (`lm_object_id`), or `None` for untracked objects.
    pub object_id: Option<String>,
    /// Blender display name (informational; never an identity).
    pub name: String,
    /// Blender object type (`MESH`, `CAMERA`, `LIGHT`, ...).
    #[serde(rename = "type")]
    pub object_type: String,
    /// Stable id of the parent object, if any.
    pub parent_id: Option<String>,
    /// World-space axis-aligned bounding box dimensions in meters.
    pub dimensions_m: [f64; 3],
    /// World transform in the canonical frame.
    pub transform: BridgeTransform,
    /// Mesh vertex count (0 for non-mesh objects).
    pub vertex_count: u64,
    /// Sorted names of every UV layer on the mesh (LM-020 tracking;
    /// empty for non-mesh objects and for meshes without UV layers).
    pub uv_layers: Vec<String>,
}

impl ObjectRecord {
    /// Finds this record by stable object id.
    #[must_use]
    pub fn has_id(&self, object_id: &ObjectId) -> bool {
        self.object_id.as_deref() == Some(object_id.as_str())
    }
}

/// Typed result of `scene.describe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DescribeResult {
    /// Operation echo.
    pub operation: String,
    /// The staged scene path that was described.
    pub scene_path: String,
    /// Whether an existing file was opened (false = cleared empty scene).
    pub scene_loaded: bool,
    /// Number of objects reported.
    pub object_count: usize,
    /// One record per object, sorted by display name.
    pub objects: Vec<ObjectRecord>,
    /// Always false: describe never writes the accepted revision.
    pub saved: bool,
}

/// Typed result of the primitive creation operations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateResult {
    /// Operation echo (`mesh.create_cylinder` etc.).
    pub operation: String,
    /// Stable id of the created object.
    pub object_id: String,
    /// Final display name assigned by Blender.
    pub name: String,
    /// Bounding box dimensions of the new object in meters.
    pub dimensions_m: [f64; 3],
    /// Mesh vertex count of the new object.
    pub vertex_count: u64,
    /// The staged scene path saved with the new revision.
    pub scene_path: String,
    /// Whether the accepted revision was saved.
    pub saved: bool,
}

/// Typed result of `object.transform`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransformResult {
    /// Operation echo.
    pub operation: String,
    /// Stable id of the transformed object.
    pub object_id: String,
    /// The transform that was applied.
    pub transform: BridgeTransform,
    /// The staged scene path saved with the new revision.
    pub scene_path: String,
    /// Whether the accepted revision was saved.
    pub saved: bool,
}

/// Typed result of `object.set_parent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParentResult {
    /// Operation echo.
    pub operation: String,
    /// Stable id of the child object.
    pub child_id: String,
    /// Stable id of the parent object.
    pub parent_id: String,
    /// Whether the child's world transform was preserved.
    pub keep_world_transform: bool,
    /// The staged scene path saved with the new revision.
    pub scene_path: String,
    /// Whether the accepted revision was saved.
    pub saved: bool,
}

/// Typed result of `object.join`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JoinResult {
    /// Operation echo.
    pub operation: String,
    /// Stable id of the surviving target object.
    pub target_id: String,
    /// Stable ids of the merged (now removed) source objects.
    pub joined_ids: Vec<String>,
    /// Vertex count of the target after the join.
    pub vertex_count: u64,
    /// The staged scene path saved with the new revision.
    pub scene_path: String,
    /// Whether the accepted revision was saved.
    pub saved: bool,
}

/// Topology-change record for LM-016 operations (requirement: record
/// modifier application and topology changes).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TopologyChange {
    /// Vertex count before the mutation.
    pub vertices_before: u64,
    /// Edge count before the mutation.
    pub edges_before: u64,
    /// Face count before the mutation.
    pub faces_before: u64,
    /// Vertex count after the mutation.
    pub vertices_after: u64,
    /// Edge count after the mutation.
    pub edges_after: u64,
    /// Face count after the mutation.
    pub faces_after: u64,
}

/// The applied boolean modifier record of a LM-016 boolean result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BooleanModifierRecord {
    /// Always `"BOOLEAN"`.
    pub r#type: String,
    /// `"UNION"`, `"DIFFERENCE"` or `"INTERSECT"` (Blender RNA form).
    pub boolean_operation: String,
    /// `"EXACT"` or `"FAST"` (Blender RNA form).
    pub solver: String,
}

/// Typed result of the LM-016 boolean operations.
///
/// The target object (and its stable id) survives; the operand objects
/// are removed from the scene. An empty result for DIFFERENCE or
/// INTERSECT is legitimate geometry, not a failure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BooleanResult {
    /// Operation echo (`mesh.boolean_union`, `mesh.boolean_difference`
    /// or `mesh.boolean_intersect`).
    pub operation: String,
    /// Stable id of the surviving target object.
    pub target_id: String,
    /// Stable ids of the removed operand objects.
    pub removed_operand_ids: Vec<String>,
    /// The applied boolean modifier.
    pub modifier: BooleanModifierRecord,
    /// Topology change of the target.
    pub topology: TopologyChange,
    /// The staged scene path saved with the new revision.
    pub scene_path: String,
    /// Whether the accepted revision was saved.
    pub saved: bool,
}

/// The applied bevel modifier record of a `mesh.bevel` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BevelModifierRecord {
    /// Always `"BEVEL"`.
    pub r#type: String,
    /// Bevel width in meters.
    pub width_m: f64,
    /// Number of bevel segments.
    pub segments: u32,
    /// `"none"`, `"angle"` or `"weight"` (bridge wire form).
    pub limit_method: String,
    /// Effective angle limit in radians (used when the method is
    /// `"angle"`).
    pub angle_radians: f64,
}

/// Typed result of `mesh.bevel`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BevelResult {
    /// Operation echo (`mesh.bevel`).
    pub operation: String,
    /// Stable id of the beveled object.
    pub object_id: String,
    /// The applied bevel modifier.
    pub modifier: BevelModifierRecord,
    /// Topology change of the object.
    pub topology: TopologyChange,
    /// The staged scene path saved with the new revision.
    pub scene_path: String,
    /// Whether the accepted revision was saved.
    pub saved: bool,
}

/// The applied array modifier record of a `mesh.array` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArrayModifierRecord {
    /// Always `"ARRAY"`.
    pub r#type: String,
    /// Number of pattern instances.
    pub count: u32,
    /// Constant object-space offset per instance (meters).
    pub offset_m: [f64; 3],
}

/// Typed result of `mesh.array`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArrayResult {
    /// Operation echo (`mesh.array`).
    pub operation: String,
    /// Stable id of the arrayed object.
    pub object_id: String,
    /// The applied array modifier.
    pub modifier: ArrayModifierRecord,
    /// Topology change of the object.
    pub topology: TopologyChange,
    /// The staged scene path saved with the new revision.
    pub scene_path: String,
    /// Whether the accepted revision was saved.
    pub saved: bool,
}

/// One applied modifier record of an `object.apply_modifiers` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppliedModifierRecord {
    /// Modifier name at application time.
    pub name: String,
    /// Modifier type in Blender RNA form (e.g. `"SOLIDIFY"`).
    pub r#type: String,
}

/// Typed result of `object.apply_modifiers` (LM-016).
///
/// `applied` lists every modifier applied from the object's stack, in
/// stack order; an empty stack produces a successful empty record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplyModifiersResult {
    /// Operation echo (`object.apply_modifiers`).
    pub operation: String,
    /// Stable id of the object whose stack was applied.
    pub object_id: String,
    /// The applied modifiers, in stack order.
    pub applied: Vec<AppliedModifierRecord>,
    /// Topology change of the object across the whole application.
    pub topology: TopologyChange,
    /// The staged scene path saved with the new revision.
    pub scene_path: String,
    /// Whether the accepted revision was saved.
    pub saved: bool,
}

/// Typed result of `mesh.create_fixture` (LM-008).
///
/// Deliberately carries no `dimensions_m`: a fixture's dimensions are
/// only meaningful once measured by `mesh.inspect` (a NaN coordinate
/// makes Blender's own bounding box undefined), so measurements come
/// from the inspect operation instead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixtureResult {
    /// Operation echo (`mesh.create_fixture`).
    pub operation: String,
    /// Stable id of the created fixture object.
    pub object_id: String,
    /// Final display name assigned by Blender.
    pub name: String,
    /// The fixture kind token (`open_plane` or `nonfinite_cube`).
    pub kind: String,
    /// Mesh vertex count of the new fixture.
    pub vertex_count: u64,
    /// The staged scene path saved with the new revision.
    pub scene_path: String,
    /// Whether the accepted revision was saved.
    pub saved: bool,
}

/// Typed result of `mesh.inspect` (LM-008): the geometry measurements
/// the core check evaluator consumes ([`GeometryMeasurements`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectResult {
    /// Operation echo (`mesh.inspect`).
    pub operation: String,
    /// The staged scene path that was measured.
    pub scene_path: String,
    /// Whether an existing file was opened (false = cleared empty scene;
    /// in that case the object cannot exist and the bridge errors).
    pub scene_loaded: bool,
    /// Stable id of the measured object.
    pub object_id: String,
    /// The geometry measurements (world-space meters; null bounds when
    /// non-finite coordinates are present — JSON cannot carry NaN).
    pub measurements: GeometryMeasurements,
    /// Always false: inspect is read-only and never writes the accepted
    /// revision (DESIGN.md 7.3 staged revisions).
    pub saved: bool,
}

/// One image realized into a Blender material (LM-019; DESIGN.md 9.1:
/// track texture paths and color space).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssignedImageRecord {
    /// The role the image plays (`base_color`, `roughness`, `normal`).
    pub role: String,
    /// Absolute path of the loaded image file.
    pub path: String,
    /// Blender color-space name applied to the image (`sRGB` /
    /// `Non-Color`) — the intent's explicit color space, realized
    /// verbatim with no implicit default.
    pub color_space: String,
    /// Image width in pixels as decoded by Blender.
    pub width_px: u32,
    /// Image height in pixels as decoded by Blender.
    pub height_px: u32,
}

/// Typed result of `material.assign` (LM-019).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialAssignResult {
    /// Operation echo (`material.assign`).
    pub operation: String,
    /// The staged scene path that was updated.
    pub scene_path: String,
    /// Whether an existing file was opened (false = cleared empty scene;
    /// the object cannot exist then and the operation errors before
    /// saving).
    pub scene_loaded: bool,
    /// Stable id of the object that received the material.
    pub object_id: String,
    /// Stable id of the material (tracked via `lm_material_id`).
    pub material_id: String,
    /// Final display name of the material datablock.
    pub material_name: String,
    /// Whether the object's mesh carries a UV map (image textures need
    /// one to be sampleable).
    pub has_uv_map: bool,
    /// Caller policy echoed back (LM-020): whether this request
    /// required UV coordinates for a texture deliverable.
    pub require_uvs: bool,
    /// Images linked into the material's shader graph.
    pub images: Vec<AssignedImageRecord>,
    /// Features of the intent this realization does not cover (LM-019
    /// records gaps instead of failing or silently changing them).
    pub unsupported_features: Vec<String>,
    /// Whether the accepted revision was saved (always true on success).
    pub saved: bool,
}

/// Extracts and validates the typed result document of an operation.
fn parse_result<T: DeserializeOwned>(
    response: &BridgeResponse,
    expected_operation: &str,
) -> Result<T, ContractError> {
    parse_result_any(response, &[expected_operation])
}

/// Like [`parse_result`], but accepts any of several expected operation
/// echoes (LM-016: the three boolean operations share one result schema).
fn parse_result_any<T: DeserializeOwned>(
    response: &BridgeResponse,
    expected_operations: &[&str],
) -> Result<T, ContractError> {
    let expected = expected_operations.join("` or `");
    let value = response.result.as_ref().ok_or_else(|| {
        ContractError::backend_failure("blender", format!("{expected} response without a result"))
    })?;
    let found = value.get("operation").and_then(Value::as_str);
    if found.is_none_or(|found| !expected_operations.contains(&found)) {
        let found = found
            .map(|found| found.to_string())
            .unwrap_or_else(|| "missing".to_owned());
        return Err(ContractError::backend_failure(
            "blender",
            format!("{expected} result has an unexpected operation field: {found}"),
        ));
    }
    serde_json::from_value::<T>(value.clone()).map_err(|error| {
        ContractError::backend_failure("blender", format!("malformed {expected} result: {error}"))
    })
}

/// Parses a `scene.describe` result.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response carries no result,
/// the operation echo does not match, or the document does not match the
/// typed schema.
pub fn describe_result(response: &BridgeResponse) -> Result<DescribeResult, ContractError> {
    parse_result(response, OP_SCENE_DESCRIBE)
}

/// Parses a primitive creation result (any of the `mesh.create_*`
/// operations). `mesh.create_fixture` is handled by
/// [`create_fixture_result`] instead: its result schema differs (no
/// `dimensions_m`).
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response does not match the
/// typed creation schema.
pub fn create_result(response: &BridgeResponse) -> Result<CreateResult, ContractError> {
    let value = response.result.as_ref().ok_or_else(|| {
        ContractError::backend_failure("blender", "create response without a result")
    })?;
    let operation = value
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    match operation.as_str() {
        OP_CREATE_CYLINDER | OP_CREATE_CUBE | OP_CREATE_SPHERE => {}
        other => {
            return Err(ContractError::backend_failure(
                "blender",
                format!("create result with unexpected operation '{other}'"),
            ));
        }
    }
    parse_result(response, &operation)
}

/// Parses an `object.transform` result.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response does not match the
/// typed transform schema.
pub fn transform_result(response: &BridgeResponse) -> Result<TransformResult, ContractError> {
    parse_result(response, OP_TRANSFORM)
}

/// Parses an `object.set_parent` result.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response does not match the
/// typed parent schema.
pub fn set_parent_result(response: &BridgeResponse) -> Result<ParentResult, ContractError> {
    parse_result(response, OP_SET_PARENT)
}

/// Parses an `object.join` result.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response does not match the
/// typed join schema.
pub fn join_result(response: &BridgeResponse) -> Result<JoinResult, ContractError> {
    parse_result(response, OP_JOIN)
}

/// Parses an LM-016 boolean result (any of the three boolean operations).
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response does not match the
/// typed boolean schema or its operation echo is not one of the boolean
/// operations.
pub fn boolean_result(response: &BridgeResponse) -> Result<BooleanResult, ContractError> {
    parse_result_any(
        response,
        &[
            OP_BOOLEAN_UNION,
            OP_BOOLEAN_DIFFERENCE,
            OP_BOOLEAN_INTERSECT,
        ],
    )
}

/// Parses a `mesh.bevel` result.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response does not match the
/// typed bevel schema.
pub fn bevel_result(response: &BridgeResponse) -> Result<BevelResult, ContractError> {
    parse_result(response, OP_BEVEL)
}

/// Parses a `mesh.array` result.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response does not match the
/// typed array schema.
pub fn array_result(response: &BridgeResponse) -> Result<ArrayResult, ContractError> {
    parse_result(response, OP_ARRAY)
}

/// Parses an `object.apply_modifiers` result.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response does not match the
/// typed apply-modifiers schema.
pub fn apply_modifiers_result(
    response: &BridgeResponse,
) -> Result<ApplyModifiersResult, ContractError> {
    parse_result(response, OP_APPLY_MODIFIERS)
}

/// Parses a `mesh.create_fixture` result.
///
/// Separate from [`create_result`]: the fixture result carries no
/// `dimensions_m` (a NaN coordinate makes Blender's bounding box
/// undefined), so it has its own typed schema.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response does not match the
/// typed fixture schema.
pub fn create_fixture_result(response: &BridgeResponse) -> Result<FixtureResult, ContractError> {
    parse_result(response, OP_CREATE_FIXTURE)
}

/// Parses a `mesh.inspect` result (LM-008).
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response does not match the
/// typed inspect schema.
pub fn inspect_result(response: &BridgeResponse) -> Result<InspectResult, ContractError> {
    parse_result(response, OP_MESH_INSPECT)
}

/// Parses a `material.assign` result (LM-019).
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response does not match the
/// typed material-assign schema.
pub fn material_assign_result(
    response: &BridgeResponse,
) -> Result<MaterialAssignResult, ContractError> {
    parse_result(response, OP_MATERIAL_ASSIGN)
}

// ---------------------------------------------------------------------------
// UV operations (LM-020; DESIGN.md 9.1; docs/uv.md)
// ---------------------------------------------------------------------------

/// One overlapping face pair reported by UV validation (LM-020).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UvOverlapExample {
    /// Index of the first face (polygon order).
    pub face_a: usize,
    /// Index of the second face (polygon order, always after `face_a`).
    pub face_b: usize,
    /// Area of the intersection of the two faces' UV bounding boxes.
    pub area: f64,
}

/// Coordinate bounds of the active UV layer (LM-020).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UvBounds {
    /// Minimum finite u coordinate.
    pub u_min: f64,
    /// Maximum finite u coordinate.
    pub u_max: f64,
    /// Minimum finite v coordinate.
    pub v_min: f64,
    /// Maximum finite v coordinate.
    pub v_max: f64,
}

/// Validation summary of a UV assignment (LM-020 requirement 2).
///
/// Overlap detection is conservative: it compares per-face UV bounding
/// boxes, so it can report overlap for faces whose triangles do not
/// actually overlap, never the reverse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UvValidationSummary {
    /// Whether every loop coordinate lies in `[0, 1]` (within the
    /// bridge's epsilon); `None` when the mesh has no active UV layer.
    pub in_range: Option<bool>,
    /// Loops outside `[0, 1]` beyond the epsilon, or non-finite.
    pub out_of_range_loops: usize,
    /// Total number of overlapping face pairs (exact).
    pub overlapping_face_pairs: usize,
    /// Up to 16 overlapping pairs with their face indices and overlap
    /// area (the total count above is always exact).
    pub overlap_examples: Vec<UvOverlapExample>,
    /// Bounds over the finite coordinates of the active layer, or
    /// `None` without one.
    pub bounds: Option<UvBounds>,
}

/// Typed result of `mesh.uv_unwrap` (LM-020).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UvUnwrapResult {
    /// Operation echo (`mesh.uv_unwrap`).
    pub operation: String,
    /// The staged scene path that was updated.
    pub scene_path: String,
    /// Whether an existing file was opened (false = cleared empty scene;
    /// the object cannot exist then and the operation errors before
    /// saving).
    pub scene_loaded: bool,
    /// Stable id of the unwrapped object.
    pub object_id: String,
    /// Sorted names of every UV layer after the unwrap (tracking).
    pub uv_layers: Vec<String>,
    /// Name of the active UV layer after the unwrap.
    pub active_uv_layer: Option<String>,
    /// Loops in the active UV layer.
    pub loop_count: usize,
    /// Deterministic SHA-256 digest of the loop coordinates: the same
    /// geometry unwrapped with the documented method reproduces the
    /// same digest across processes.
    pub coordinates_sha256: Option<String>,
    /// Post-unwrap validation summary (the generated UV set is checked
    /// at creation time).
    pub validation: UvValidationSummary,
    /// Whether the accepted revision was saved (always true on success).
    pub saved: bool,
}

/// Typed result of `mesh.uv_validate` (LM-020).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UvValidateResult {
    /// Operation echo (`mesh.uv_validate`).
    pub operation: String,
    /// The staged scene path that was validated (never written).
    pub scene_path: String,
    /// Whether an existing file was opened (false = cleared empty scene;
    /// the object cannot exist then and the operation errors).
    pub scene_loaded: bool,
    /// Stable id of the validated object.
    pub object_id: String,
    /// Whether the mesh carries any UV layer.
    pub has_uv_layer: bool,
    /// Sorted names of every UV layer (tracking).
    pub uv_layers: Vec<String>,
    /// Name of the active UV layer, or `None` without one.
    pub active_uv_layer: Option<String>,
    /// Loops in the active UV layer (0 without one).
    pub loop_count: usize,
    /// Deterministic SHA-256 digest of the loop coordinates, or `None`
    /// without an active layer.
    pub coordinates_sha256: Option<String>,
    /// Validation summary of the active layer.
    pub validation: UvValidationSummary,
    /// Always false: validate is read-only, like `mesh.inspect`.
    pub saved: bool,
}

/// Parses a `mesh.uv_unwrap` result.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response carries no result,
/// the operation echo does not match, or the document does not match the
/// typed schema.
pub fn uv_unwrap_result(response: &BridgeResponse) -> Result<UvUnwrapResult, ContractError> {
    parse_result(response, OP_UV_UNWRAP)
}

/// Parses a `mesh.uv_validate` result.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response carries no result,
/// the operation echo does not match, or the document does not match the
/// typed schema.
pub fn uv_validate_result(response: &BridgeResponse) -> Result<UvValidateResult, ContractError> {
    parse_result(response, OP_UV_VALIDATE)
}

// ---------------------------------------------------------------------------
// Asset delivery: GLB export + isolated re-import (LM-021)
// ---------------------------------------------------------------------------

/// Parsed result of an `asset.export` job (LM-021).
///
/// The per-object facts and container facts reuse the core evidence
/// types ([`ExportedObjectEvidence`], [`GltfContainerCounts`],
/// [`SceneUnitFacts`]) because the bridge emits exactly their wire
/// shapes; a caller assembles them into a core `DeliveryReport`
/// (report assembly lives in the caller, not in this crate).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetExportResult {
    /// Operation echo (`asset.export`).
    pub operation: String,
    /// The staged native scene path that was read (never written).
    pub scene_path: String,
    /// Whether an existing file was opened (false = cleared empty scene).
    pub scene_loaded: bool,
    /// Export format token (always in [`TESTED_EXPORT_FORMATS`]).
    pub format: String,
    /// Absolute path of the placed artifact.
    pub target_path: String,
    /// Artifact size in bytes.
    pub byte_size: u64,
    /// SHA-256 (64 lowercase hex) of the artifact bytes.
    pub sha256: String,
    /// glTF asset version reported by the container (e.g. `2.0`).
    pub gltf_version: String,
    /// glTF generator string reported by the container.
    pub gltf_generator: String,
    /// Mesh/material/image/node counts inside the glTF container.
    pub gltf_counts: GltfContainerCounts,
    /// Scene unit settings recorded at export time.
    pub scene_units: SceneUnitFacts,
    /// Per-object facts measured on the native scene at export time
    /// (pre-export; doubles as the native-source evidence).
    pub objects: Vec<ExportedObjectEvidence>,
    /// Warnings the bridge raised (non-empty entries).
    pub warnings: Vec<String>,
    /// Always false: export never saves the native scene (DESIGN.md
    /// 11.2 native preservation).
    pub saved: bool,
}

/// Parsed result of an `asset.reimport` job (LM-021).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetReimportResult {
    /// Operation echo (`asset.reimport`).
    pub operation: String,
    /// Absolute path of the artifact that was imported.
    pub glb_path: String,
    /// Datablock counts removed from the factory-startup scene before
    /// the import (isolation evidence), keyed `objects` / `meshes` /
    /// `materials` / `images`.
    pub cleared_datablocks: BTreeMap<String, u64>,
    /// Number of mesh objects the import produced.
    pub imported_object_count: usize,
    /// Per-object measurements of the isolated workspace.
    pub objects: Vec<ReimportedObjectEvidence>,
    /// Always false: re-import is read-only, like `mesh.uv_validate`.
    pub saved: bool,
}

/// Parses an `asset.export` result.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response carries no result,
/// the operation echo does not match, or the document does not match the
/// typed schema.
pub fn asset_export_result(response: &BridgeResponse) -> Result<AssetExportResult, ContractError> {
    parse_result(response, OP_ASSET_EXPORT)
}

/// Parses an `asset.reimport` result.
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response carries no result,
/// the operation echo does not match, or the document does not match the
/// typed schema.
pub fn asset_reimport_result(
    response: &BridgeResponse,
) -> Result<AssetReimportResult, ContractError> {
    parse_result(response, OP_ASSET_REIMPORT)
}

// ---------------------------------------------------------------------------
// View rendering (LM-009; DESIGN.md 6.3 visual inspection)
// ---------------------------------------------------------------------------

/// Camera metadata of a rendered view (LM-009: "record camera pose,
/// projection, ...").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewCameraInfo {
    /// Camera location in world space (meters, Blender Z-up frame).
    pub location_m: [f64; 3],
    /// Camera Euler rotation (XYZ, radians).
    pub rotation_radians: [f64; 3],
    /// `"orthographic"` or `"perspective"`.
    pub projection: String,
    /// Orthographic scale in meters (null for perspective views).
    pub ortho_scale_m: Option<f64>,
    /// Lens focal length in mm (null for orthographic views).
    pub lens_mm: Option<f64>,
    /// Sensor width in mm (Blender default 36.0).
    pub sensor_width_mm: f64,
    /// Near clip distance (meters).
    pub clip_start_m: f64,
    /// Far clip distance (meters).
    pub clip_end_m: f64,
}

/// Framing metadata of a rendered view (LM-009: deterministic framing
/// rules made explicit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewFraming {
    /// World-space AABB minimum (meters) of the finite geometry.
    pub bounds_min_m: [f64; 3],
    /// World-space AABB maximum (meters) of the finite geometry.
    pub bounds_max_m: [f64; 3],
    /// AABB center (meters) the camera targets.
    pub center_m: [f64; 3],
    /// Bounding-sphere radius (meters).
    pub bounding_radius_m: f64,
    /// Camera-to-center distance (meters).
    pub camera_distance_m: f64,
}

/// Render settings actually applied (LM-009: "record ... render
/// settings").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewRenderSettings {
    /// Render engine (`"CYCLES"`).
    pub engine: String,
    /// Actual compute device label (`"CPU"` / `"GPU"`).
    pub device: String,
    /// Sample count (fixed for determinism).
    pub samples: u32,
    /// Sampling seed (fixed for determinism).
    pub seed: u32,
    /// Whether denoising was enabled (false for determinism).
    pub denoising: bool,
    /// Resolution width (pixels).
    pub resolution_x: u32,
    /// Resolution height (pixels).
    pub resolution_y: u32,
    /// Resolution percentage (100).
    pub resolution_percentage: u32,
    /// Whether the film is transparent (true: PNG RGBA).
    pub film_transparent: bool,
    /// File format (`"PNG"`).
    pub file_format: String,
    /// Color mode (`"RGBA"`).
    pub color_mode: String,
    /// Color depth (`"8"`).
    pub color_depth: String,
}

/// Lighting metadata of a rendered view (deterministic sun rig).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewLighting {
    /// Sun light energy.
    pub sun_energy: f64,
    /// Sun rotation (XYZ, radians).
    pub sun_rotation_radians: [f64; 3],
}

/// Typed `view.render` result document (LM-009).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewRenderResult {
    /// Operation echo (`view.render`).
    pub operation: String,
    /// The staged scene path that was rendered.
    pub scene_path: String,
    /// Whether an existing file was opened.
    pub scene_loaded: bool,
    /// Output path the raw PNG was written to.
    pub output_path: String,
    /// View token (`front`/`back`/`left`/`right`/`top`/`bottom`/
    /// `perspective`).
    pub view: String,
    /// Requested width (pixels).
    pub width_px: u32,
    /// Requested height (pixels).
    pub height_px: u32,
    /// Requested device token (`cpu`/`gpu`).
    pub device: String,
    /// Camera pose and projection.
    pub camera: ViewCameraInfo,
    /// Framing geometry.
    pub framing: ViewFraming,
    /// Applied render settings.
    pub settings: ViewRenderSettings,
    /// Applied lighting.
    pub lighting: ViewLighting,
    /// Always false: render is read-only and never writes the accepted
    /// revision.
    pub saved: bool,
}

/// Parses a `view.render` result (LM-009).
///
/// # Errors
///
/// [`ContractError::BackendFailure`] when the response carries no result,
/// the operation echo does not match, or the document does not match the
/// typed schema.
pub fn view_render_result(response: &BridgeResponse) -> Result<ViewRenderResult, ContractError> {
    parse_result(response, OP_VIEW_RENDER)
}

/// Provenance hashes of a verified render output (LM-009: "record ...
/// revision and image hashes").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderProvenance {
    /// SHA-256 (hex) of the *normalized* image written to the output
    /// path: Blender's volatile timing `tEXt` chunks are stripped, so the
    /// digest is byte-reproducible across identical renders.
    pub image_sha256: String,
    /// SHA-256 (hex) of the scene revision file the render reflects.
    pub revision_sha256: String,
}

/// A verified render job outcome (LM-009).
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedRender {
    /// Typed bridge result (camera pose, framing, settings, lighting).
    pub result: ViewRenderResult,
    /// The view that was rendered.
    pub view: RenderView,
    /// Normalized image SHA-256 (hex).
    pub image_sha256: String,
    /// Scene revision SHA-256 (hex) the render reflects.
    pub revision_sha256: String,
    /// Path of the normalized image on disk.
    pub output_path: PathBuf,
}

/// Cross-checks a typed render result against the request.
///
/// A lying or confused backend must never pass as a successful
/// inspection (LM-009 acceptance): every echoed field must match what
/// was requested, and `saved` must be false (render is read-only).
fn check_render_echo(
    result: &ViewRenderResult,
    view: RenderView,
    scene_path: &Path,
    output_path: &Path,
    width_px: u32,
    height_px: u32,
    device: RenderDevice,
) -> Result<(), ContractError> {
    let mismatch = |field: &str, expected: String, found: String| {
        ContractError::backend_failure(
            "blender",
            format!("{field} mismatch: expected '{expected}', got '{found}'"),
        )
    };
    if result.view != render_view_token(view) {
        return Err(mismatch(
            "view",
            render_view_token(view).to_owned(),
            result.view.clone(),
        ));
    }
    if result.scene_path != scene_path.to_string_lossy() {
        return Err(mismatch(
            "scene_path",
            scene_path.to_string_lossy().into_owned(),
            result.scene_path.clone(),
        ));
    }
    if result.output_path != output_path.to_string_lossy() {
        return Err(mismatch(
            "output_path",
            output_path.to_string_lossy().into_owned(),
            result.output_path.clone(),
        ));
    }
    if result.width_px != width_px {
        return Err(mismatch(
            "width_px",
            width_px.to_string(),
            result.width_px.to_string(),
        ));
    }
    if result.height_px != height_px {
        return Err(mismatch(
            "height_px",
            height_px.to_string(),
            result.height_px.to_string(),
        ));
    }
    if result.device != device.as_str() {
        return Err(mismatch(
            "device",
            device.as_str().to_owned(),
            result.device.clone(),
        ));
    }
    if result.saved {
        return Err(ContractError::backend_failure(
            "blender",
            "view.render reported saved=true; render must be read-only",
        ));
    }
    Ok(())
}

/// The 8-byte PNG file signature.
const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Volatile PNG `tEXt` keywords Blender writes on every render.
///
/// Probe-verified (LM-009): these are the *only* chunks that differ
/// between two identical renders — the IDAT stream and all other chunks
/// are byte-identical. Stripping them makes the image hash
/// byte-reproducible.
const VOLATILE_PNG_TEXT_KEYS: [&str; 5] = [
    "Date",
    "RenderTime",
    "cycles.ViewLayer.render_time",
    "cycles.ViewLayer.synchronization_time",
    "cycles.ViewLayer.total_time",
];

/// One parsed PNG chunk (type + data; the CRC is not retained because
/// normalization recomputes every CRC).
struct PngChunk<'a> {
    kind: [u8; 4],
    data: &'a [u8],
}

/// Parses a PNG into (width, height, chunks).
///
/// Validates the 8-byte signature, chunk framing (every chunk must fit
/// in the remaining bytes) and a well-formed first `IHDR` (13 bytes,
/// big-endian dimensions). The trailing chunk is expected to be `IEND`,
/// but framing errors are what matter here.
///
/// # Errors
///
/// A human-readable reason when the blob is not a well-formed PNG.
fn parse_png(blob: &[u8]) -> Result<(u32, u32, Vec<PngChunk<'_>>), String> {
    if blob.len() < 8 || blob[..8] != PNG_MAGIC {
        return Err("missing PNG signature".to_owned());
    }
    let mut chunks = Vec::new();
    let mut pos = 8usize;
    let mut width = None;
    let mut height = None;
    while pos < blob.len() {
        if blob.len() - pos < 12 {
            return Err(format!("truncated chunk header at offset {pos}"));
        }
        let length = u32::from_be_bytes(blob[pos..pos + 4].try_into().expect("4 bytes")) as usize;
        let kind: [u8; 4] = blob[pos + 4..pos + 8].try_into().expect("4 bytes");
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(length)
            .ok_or_else(|| format!("chunk length overflow at offset {pos}"))?;
        // +4 for the chunk CRC.
        if blob.len() - data_start < length + 4 {
            return Err(format!(
                "truncated chunk data for {:?} at offset {pos} (length {length})",
                String::from_utf8_lossy(&kind)
            ));
        }
        let data = &blob[data_start..data_end];
        if chunks.is_empty() {
            if kind != *b"IHDR" {
                return Err(format!("first chunk is not IHDR (found {:?})", kind));
            }
            if length != 13 {
                return Err(format!("IHDR length is {length}, expected 13"));
            }
            width = Some(u32::from_be_bytes(data[0..4].try_into().expect("4 bytes")));
            height = Some(u32::from_be_bytes(data[4..8].try_into().expect("4 bytes")));
        }
        chunks.push(PngChunk { kind, data });
        pos = data_end + 4;
    }
    let (width, height) = match (width, height) {
        (Some(w), Some(h)) => (w, h),
        _ => return Err("no IHDR chunk".to_owned()),
    };
    Ok((width, height, chunks))
}

/// Standard PNG CRC32 (IEEE 802.3 reflected, polynomial `0xEDB88320`)
/// over chunk type + data, computed bitwise (no table needed at these
/// sizes; keeps the dependency surface unchanged).
fn png_crc32(kind: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in kind.iter().chain(data.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            if crc & 1 == 1 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Rebuilds the PNG with volatile `tEXt` chunks removed and all CRCs
/// recomputed.
///
/// PNG chunks are self-contained, so removing chunks preserves validity
/// without rewriting pixel data; the result is what gets hashed and
/// written back, making the image hash byte-reproducible (LM-009
/// determinism decision).
fn normalize_png(chunks: &[PngChunk<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&PNG_MAGIC);
    for chunk in chunks {
        if chunk.kind == *b"tEXt" {
            let keyword_end = chunk
                .data
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(chunk.data.len());
            let keyword = String::from_utf8_lossy(&chunk.data[..keyword_end]);
            if VOLATILE_PNG_TEXT_KEYS.contains(&keyword.as_ref()) {
                continue;
            }
        }
        let length = u32::try_from(chunk.data.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(&chunk.kind);
        out.extend_from_slice(chunk.data);
        out.extend_from_slice(&png_crc32(&chunk.kind, chunk.data).to_be_bytes());
    }
    out
}

/// Verifies a render job's output file and computes provenance hashes
/// (LM-009; fails closed).
///
/// The output must exist, be non-empty, be a well-formed PNG whose IHDR
/// dimensions match the request; the volatile Blender timing `tEXt`
/// chunks are then stripped and the normalized image is written back
/// atomically (temp file + rename) so the recorded image hash is
/// byte-reproducible and readers never observe a partial file.
///
/// # Errors
///
/// - [`ContractError::BackendFailure`] when the file is missing, empty,
///   not a well-formed PNG, or has unexpected IHDR dimensions — a bridge
///   "success" without a corroborating image never becomes a reported
///   inspection;
/// - [`ContractError::InternalFault`] when the normalized image cannot
///   be written or the scene revision cannot be hashed.
pub fn verify_render_output(
    output_path: &Path,
    scene_path: &Path,
    expected_width: u32,
    expected_height: u32,
) -> Result<RenderProvenance, ContractError> {
    let blob = std::fs::read(output_path).map_err(|error| {
        ContractError::backend_failure(
            "blender",
            format!(
                "render output missing or unreadable '{}': {error}",
                output_path.display()
            ),
        )
    })?;
    if blob.is_empty() {
        return Err(ContractError::backend_failure(
            "blender",
            format!("render output is empty: '{}'", output_path.display()),
        ));
    }
    let (width, height, chunks) = parse_png(&blob).map_err(|reason| {
        ContractError::backend_failure(
            "blender",
            format!(
                "render output is not a well-formed PNG ({reason}): '{}'",
                output_path.display()
            ),
        )
    })?;
    if width != expected_width || height != expected_height {
        return Err(ContractError::backend_failure(
            "blender",
            format!(
                "render output IHDR is {width}x{height}, expected \
                 {expected_width}x{expected_height}: '{}'",
                output_path.display()
            ),
        ));
    }
    let normalized = normalize_png(&chunks);
    let mut temp_path = output_path.as_os_str().to_os_string();
    temp_path.push(".tmp");
    let temp_path = PathBuf::from(temp_path);
    std::fs::write(&temp_path, &normalized).map_err(|error| {
        ContractError::internal_fault(format!(
            "cannot write normalized render output '{}': {error}",
            temp_path.display()
        ))
    })?;
    std::fs::rename(&temp_path, output_path).map_err(|error| {
        let _ = std::fs::remove_file(&temp_path);
        ContractError::internal_fault(format!(
            "cannot replace render output '{}': {error}",
            output_path.display()
        ))
    })?;
    let image_sha256 = sha256_hex(&normalized);
    let revision_sha256 = hash_file(scene_path).map_err(|error| {
        ContractError::internal_fault(format!("scene revision could not be hashed: {error}"))
    })?;
    Ok(RenderProvenance {
        image_sha256,
        revision_sha256,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use libremodeler_core::ErrorCategory;
    use libremodeler_core::id::ObjectId;

    fn scene() -> PathBuf {
        PathBuf::from("/tmp/lm007-unit/scene.blend")
    }

    fn object_id(value: &str) -> ObjectId {
        ObjectId::new(value).expect("test ids are valid tokens")
    }

    #[test]
    fn builders_reject_relative_scene_paths() {
        let relative = PathBuf::from("relative.blend");
        assert_eq!(
            describe_request(&relative).unwrap_err().category(),
            ErrorCategory::InvalidInput
        );
        let error = create_cube_request(&relative, 1.0, &object_id("a")).unwrap_err();
        assert!(error.to_string().contains("scene_path"));
    }

    #[test]
    fn cylinder_builder_validates_dimensions_and_segments() {
        let scene = scene();
        let id = object_id("cyl-1");

        let request = create_cylinder_request(&scene, 0.5, 2.0, 32, &id).expect("valid args");
        let payload = request.payload.expect("payload");
        assert_eq!(request.operation, OP_CREATE_CYLINDER);
        assert_eq!(payload["radius_m"], 0.5);
        assert_eq!(payload["height_m"], 2.0);
        assert_eq!(payload["segments"], 32);
        assert_eq!(payload["object_id"], "cyl-1");
        assert_eq!(payload["scene_path"], "/tmp/lm007-unit/scene.blend");

        for radius in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            // Non-finite inputs map to NonFiniteNumber, non-positive finite
            // inputs to InvalidField; both are InvalidInput category.
            let error = create_cylinder_request(&scene, radius, 2.0, 32, &id).unwrap_err();
            assert_eq!(error.category(), ErrorCategory::InvalidInput);
            assert!(error.to_string().contains("radius_m"));
        }
        assert!(create_cylinder_request(&scene, 0.5, 0.0, 32, &id).is_err());
        assert!(create_cylinder_request(&scene, 0.5, -2.0, 32, &id).is_err());
        assert!(create_cylinder_request(&scene, 0.5, f64::NAN, 32, &id).is_err());
        assert!(create_cylinder_request(&scene, 0.5, 2.0, 2, &id).is_err());
        assert!(create_cylinder_request(&scene, 0.5, 2.0, 3, &id).is_ok());
    }

    #[test]
    fn cube_and_sphere_builders_validate() {
        let scene = scene();
        let id = object_id("obj");
        assert!(create_cube_request(&scene, 0.0, &id).is_err());
        assert!(create_cube_request(&scene, -1.0, &id).is_err());
        assert!(create_cube_request(&scene, 1.0, &id).is_ok());

        assert!(create_sphere_request(&scene, 0.5, 3, 2, &id).is_ok());
        assert!(create_sphere_request(&scene, 0.5, 2, 2, &id).is_err());
        assert!(create_sphere_request(&scene, 0.5, 3, 1, &id).is_err());
        let payload = create_sphere_request(&scene, 0.25, 16, 8, &id)
            .unwrap()
            .payload
            .unwrap();
        assert_eq!(payload["rings"], 8);
        assert_eq!(payload["segments"], 16);
    }

    #[test]
    fn transform_builder_revalidates_and_serializes_canonical_frame() {
        let scene = scene();
        let id = object_id("cyl-1");
        let transform = Transform::try_new(
            Vector3::try_new(1.0, 2.0, 3.0).unwrap(),
            [0.0, std::f64::consts::FRAC_PI_2, 0.0],
            2.0,
        )
        .unwrap();
        let request = transform_request(&scene, &id, &transform).unwrap();
        let payload = request.payload.unwrap();
        assert_eq!(payload["translation_m"], json!([1.0, 2.0, 3.0]));
        assert_eq!(payload["rotation_radians"][1], std::f64::consts::FRAC_PI_2);
        assert_eq!(payload["scale"], 2.0);

        // A struct literal with a non-finite component must be rejected
        // even though Transform's fields are public.
        let broken = Transform {
            scale: f64::NAN,
            ..transform
        };
        assert!(transform_request(&scene, &id, &broken).is_err());
        let zero_scale = Transform {
            scale: 0.0,
            ..transform
        };
        assert!(transform_request(&scene, &id, &zero_scale).is_err());
    }

    #[test]
    fn parent_and_join_builders_validate_locally() {
        let scene = scene();
        let a = object_id("a");
        let b = object_id("b");

        // child == parent is rejected before any job is spawned.
        let error = set_parent_request(&scene, &a, &a, true).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(set_parent_request(&scene, &a, &b, true).is_ok());
        let payload = set_parent_request(&scene, &a, &b, false)
            .unwrap()
            .payload
            .unwrap();
        assert_eq!(payload["keep_world_transform"], false);

        assert!(join_request(&scene, &a, &[]).is_err());
        let duplicates = vec![b.clone(), b.clone()];
        assert!(join_request(&scene, &a, &duplicates).is_err());
        let self_join = vec![a.clone()];
        assert!(join_request(&scene, &a, &self_join).is_err());
        let sources = vec![b.clone()];
        let request = join_request(&scene, &a, &sources).unwrap();
        assert_eq!(request.payload.unwrap()["source_ids"], json!(["b"]));
    }

    #[test]
    fn staged_scene_hash_tracks_the_revision_file() {
        let root = std::env::temp_dir().join(format!("lm007-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let staged = StagedScene::new(&root, "scene", BlenderConfig::new());
        assert_eq!(staged.scene_path(), root.join("scene.blend"));
        assert_eq!(staged.accepted_revision_hash().unwrap(), None);

        std::fs::write(staged.scene_path(), b"revision one").unwrap();
        let first = staged.accepted_revision_hash().unwrap().expect("staged");
        // SHA-256 of "revision one".
        assert_eq!(
            first,
            "aae2c213d37be884cb0d3a3fe22085a508f831b8fb344068458297cf24f752e4"
        );

        std::fs::write(staged.scene_path(), b"revision two").unwrap();
        let second = staged.accepted_revision_hash().unwrap().expect("staged");
        assert_ne!(first, second);

        let _ = std::fs::remove_dir_all(&root);
    }

    fn describe_document() -> Value {
        json!({
            "operation": "scene.describe",
            "scene_path": "/tmp/lm007-unit/scene.blend",
            "scene_loaded": true,
            "object_count": 1,
            "objects": [{
                "object_id": "cyl-1",
                "name": "cyl-1",
                "type": "MESH",
                "parent_id": null,
                "dimensions_m": [1.0, 1.0, 2.0],
                "transform": {
                    "translation_m": [1.0, 2.0, 3.0],
                    "rotation_radians": [0.0, std::f64::consts::FRAC_PI_2, 0.0],
                    "scale": 2.0
                },
                "vertex_count": 64,
                "uv_layers": ["UVMap"]
            }],
            "saved": false
        })
    }

    fn response_with(document: Value) -> BridgeResponse {
        BridgeResponse {
            protocol_version: 1,
            request_id: "req-1".to_string(),
            status: "ok".to_string(),
            result: Some(document),
            error: None,
        }
    }

    #[test]
    fn describe_result_parses_typed_records() {
        let response = response_with(describe_document());
        let parsed = describe_result(&response).unwrap();
        assert_eq!(parsed.operation, OP_SCENE_DESCRIBE);
        assert_eq!(parsed.object_count, 1);
        assert!(parsed.scene_loaded);
        assert!(!parsed.saved);
        let record = &parsed.objects[0];
        assert!(record.has_id(&object_id("cyl-1")));
        assert!(!record.has_id(&object_id("other")));
        assert_eq!(record.object_type, "MESH");
        assert_eq!(record.vertex_count, 64);
        // LM-020: UV layer assignment tracking on the describe record.
        assert_eq!(record.uv_layers, vec!["UVMap".to_owned()]);
        let transform = record.transform.to_transform().unwrap();
        assert_eq!(
            transform.translation,
            Vector3::try_new(1.0, 2.0, 3.0).unwrap()
        );
        assert_eq!(transform.scale, 2.0);
        assert!((transform.rotation_radians[1] - std::f64::consts::FRAC_PI_2).abs() < 1e-12);
    }

    #[test]
    fn result_parsers_reject_malformed_documents() {
        // Missing result entirely.
        let empty = BridgeResponse {
            result: None,
            ..response_with(json!({}))
        };
        assert_eq!(
            describe_result(&empty).unwrap_err().category(),
            ErrorCategory::BackendFailure
        );

        // Wrong operation echo.
        let wrong_operation = response_with(json!({
            "operation": "object.join", "scene_path": "/x", "scene_loaded": false,
            "object_count": 0, "objects": [], "saved": false
        }));
        assert_eq!(
            describe_result(&wrong_operation).unwrap_err().category(),
            ErrorCategory::BackendFailure
        );

        // Right echo, malformed body.
        let malformed = response_with(json!({
            "operation": "scene.describe", "scene_path": "/x",
            "scene_loaded": "yes", "object_count": 0, "objects": [], "saved": false
        }));
        assert!(describe_result(&malformed).is_err());

        // Create results accept the three creation operations only.
        let create = response_with(json!({
            "operation": "mesh.create_cylinder", "object_id": "cyl-1",
            "name": "cyl-1", "dimensions_m": [1.0, 1.0, 2.0], "vertex_count": 64,
            "scene_path": "/x", "saved": true
        }));
        let parsed = create_result(&create).unwrap();
        assert_eq!(parsed.object_id, "cyl-1");
        assert_eq!(parsed.vertex_count, 64);
        assert!(parsed.saved);

        let wrong_create = response_with(json!({
            "operation": "scene.describe", "object_id": "cyl-1", "name": "cyl-1",
            "dimensions_m": [1.0, 1.0, 2.0], "vertex_count": 64,
            "scene_path": "/x", "saved": true
        }));
        assert_eq!(
            create_result(&wrong_create).unwrap_err().category(),
            ErrorCategory::BackendFailure
        );
    }

    #[test]
    fn remaining_result_parsers_round_trip() {
        let transform = response_with(json!({
            "operation": "object.transform", "object_id": "cyl-1",
            "transform": {
                "translation_m": [0.0, 0.0, 0.0],
                "rotation_radians": [0.0, 0.0, 0.0],
                "scale": 1.0
            },
            "scene_path": "/x", "saved": true
        }));
        let parsed = transform_result(&transform).unwrap();
        assert_eq!(parsed.object_id, "cyl-1");
        assert_eq!(parsed.transform.scale, 1.0);

        let parent = response_with(json!({
            "operation": "object.set_parent", "child_id": "b", "parent_id": "a",
            "keep_world_transform": true, "scene_path": "/x", "saved": true
        }));
        let parsed = set_parent_result(&parent).unwrap();
        assert_eq!(parsed.child_id, "b");
        assert!(parsed.keep_world_transform);

        let join = response_with(json!({
            "operation": "object.join", "target_id": "c", "joined_ids": ["b"],
            "vertex_count": 16, "scene_path": "/x", "saved": true
        }));
        let parsed = join_result(&join).unwrap();
        assert_eq!(parsed.target_id, "c");
        assert_eq!(parsed.joined_ids, vec!["b".to_string()]);
        assert_eq!(parsed.vertex_count, 16);
    }

    // -- LM-008: fixtures, inspect and the promotion gate ---------------------

    #[test]
    fn fixture_kind_tokens_round_trip() {
        assert_eq!(FixtureKind::OpenPlane.as_str(), "open_plane");
        assert_eq!(FixtureKind::NonfiniteCube.as_str(), "nonfinite_cube");
        assert_eq!(
            "open_plane".parse::<FixtureKind>().unwrap(),
            FixtureKind::OpenPlane
        );
        assert_eq!(
            "nonfinite_cube".parse::<FixtureKind>().unwrap(),
            FixtureKind::NonfiniteCube
        );
        assert_eq!(
            "torus".parse::<FixtureKind>().unwrap_err().category(),
            ErrorCategory::InvalidInput
        );
    }

    #[test]
    fn fixture_and_inspect_builders_validate_locally() {
        let relative = PathBuf::from("relative.blend");
        let id = object_id("plane");
        assert_eq!(
            create_fixture_request(&relative, FixtureKind::OpenPlane, 1.0, &id)
                .unwrap_err()
                .category(),
            ErrorCategory::InvalidInput
        );
        assert_eq!(
            inspect_request(&relative, &id).unwrap_err().category(),
            ErrorCategory::InvalidInput
        );

        let scene = scene();
        for size in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(create_fixture_request(&scene, FixtureKind::OpenPlane, size, &id).is_err());
        }
        let request = create_fixture_request(&scene, FixtureKind::NonfiniteCube, 1.0, &id).unwrap();
        assert_eq!(request.operation, OP_CREATE_FIXTURE);
        let payload = request.payload.unwrap();
        assert_eq!(payload["kind"], "nonfinite_cube");
        assert_eq!(payload["object_id"], "plane");
        assert_eq!(payload["size_m"], 1.0);
        assert_eq!(payload["scene_path"], "/tmp/lm007-unit/scene.blend");

        let request = inspect_request(&scene, &id).unwrap();
        assert_eq!(request.operation, OP_MESH_INSPECT);
        let payload = request.payload.unwrap();
        assert_eq!(payload["object_id"], "plane");
        assert_eq!(payload["scene_path"], "/tmp/lm007-unit/scene.blend");
    }

    #[test]
    fn inspect_and_fixture_results_parse_typed_documents() {
        // The invalid fixture: null bounds (JSON cannot carry NaN), one
        // non-finite component, topology still classified.
        let invalid = response_with(json!({
            "operation": "mesh.inspect",
            "scene_path": "/tmp/lm008-unit/scene.blend",
            "scene_loaded": true,
            "object_id": "nancube",
            "measurements": {
                "bounds_min_m": null,
                "bounds_max_m": null,
                "vertex_count": 8,
                "edge_count": 12,
                "face_count": 6,
                "nonfinite_coordinate_count": 1,
                "boundary_edge_count": 0,
                "nonmanifold_edge_count": 0,
                "loose_edge_count": 0,
                "loose_vertex_count": 0,
                "connected_component_count": 1
            },
            "saved": false
        }));
        let parsed = inspect_result(&invalid).unwrap();
        assert_eq!(parsed.operation, OP_MESH_INSPECT);
        assert_eq!(parsed.object_id, "nancube");
        assert!(parsed.scene_loaded);
        assert!(!parsed.saved, "inspect must never save");
        assert!(parsed.measurements.bounds_min_m.is_none());
        assert!(parsed.measurements.bounds_max_m.is_none());
        assert_eq!(parsed.measurements.nonfinite_coordinate_count, 1);
        assert_eq!(
            (
                parsed.measurements.vertex_count,
                parsed.measurements.edge_count,
                parsed.measurements.face_count
            ),
            (8, 12, 6)
        );

        // The closed fixture: bounds parse; derived helpers agree.
        let closed = response_with(json!({
            "operation": "mesh.inspect",
            "scene_path": "/tmp/lm008-unit/scene.blend",
            "scene_loaded": true,
            "object_id": "cube",
            "measurements": {
                "bounds_min_m": [-0.5, -0.5, -0.5],
                "bounds_max_m": [0.5, 0.5, 0.5],
                "vertex_count": 8,
                "edge_count": 12,
                "face_count": 6,
                "nonfinite_coordinate_count": 0,
                "boundary_edge_count": 0,
                "nonmanifold_edge_count": 0,
                "loose_edge_count": 0,
                "loose_vertex_count": 0,
                "connected_component_count": 1
            },
            "saved": false
        }));
        let parsed = inspect_result(&closed).unwrap();
        assert_eq!(parsed.measurements.bounds_min_m, Some([-0.5, -0.5, -0.5]));
        assert!(parsed.measurements.is_closed());
        assert_eq!(parsed.measurements.dimensions_m(), Some([1.0, 1.0, 1.0]));

        let fixture = response_with(json!({
            "operation": "mesh.create_fixture",
            "object_id": "plane", "name": "plane", "kind": "open_plane",
            "vertex_count": 4, "scene_path": "/x", "saved": true
        }));
        let parsed = create_fixture_result(&fixture).unwrap();
        assert_eq!(parsed.operation, OP_CREATE_FIXTURE);
        assert_eq!(parsed.kind, "open_plane");
        assert_eq!(parsed.vertex_count, 4);
        assert!(parsed.saved);

        // Wrong operation echo is rejected by both parsers.
        let wrong = response_with(json!({
            "operation": "object.join", "target_id": "c", "joined_ids": [],
            "vertex_count": 0, "scene_path": "/x", "saved": true
        }));
        assert_eq!(
            inspect_result(&wrong).unwrap_err().category(),
            ErrorCategory::BackendFailure
        );
        assert_eq!(
            create_fixture_result(&wrong).unwrap_err().category(),
            ErrorCategory::BackendFailure
        );
        // The primitive create parser must not swallow fixture results.
        assert!(create_result(&fixture).is_err());
    }

    #[test]
    fn uv_request_builders_validate_before_spawning() {
        let id = object_id("plane");
        let scene = scene();

        let request = uv_unwrap_request(&scene, &id).unwrap();
        assert_eq!(request.operation, OP_UV_UNWRAP);
        let payload = request.payload.unwrap();
        assert_eq!(payload["object_id"], "plane");
        assert_eq!(payload["scene_path"], "/tmp/lm007-unit/scene.blend");

        let request = uv_validate_request(&scene, &id).unwrap();
        assert_eq!(request.operation, OP_UV_VALIDATE);
        let payload = request.payload.unwrap();
        assert_eq!(payload["object_id"], "plane");
        assert_eq!(payload["scene_path"], "/tmp/lm007-unit/scene.blend");

        // Non-absolute scene paths are refused before any job spawns.
        let relative = PathBuf::from("relative.blend");
        assert_eq!(
            uv_unwrap_request(&relative, &id).unwrap_err().category(),
            ErrorCategory::InvalidInput
        );
        assert_eq!(
            uv_validate_request(&relative, &id).unwrap_err().category(),
            ErrorCategory::InvalidInput
        );
    }

    #[test]
    fn uv_results_parse_typed_documents() {
        // A successful unwrap: layer tracking, digest, clean validation.
        let unwrap = response_with(json!({
            "operation": "mesh.uv_unwrap",
            "scene_path": "/tmp/lm020-unit/scene.blend",
            "scene_loaded": true,
            "object_id": "cube-1",
            "uv_layers": ["UVMap"],
            "active_uv_layer": "UVMap",
            "loop_count": 24,
            "coordinates_sha256": "abc123",
            "validation": {
                "in_range": true,
                "out_of_range_loops": 0,
                "overlapping_face_pairs": 0,
                "overlap_examples": [],
                "bounds": {"u_min": 0.0, "u_max": 1.0, "v_min": 0.0, "v_max": 1.0}
            },
            "saved": true
        }));
        let parsed = uv_unwrap_result(&unwrap).unwrap();
        assert_eq!(parsed.operation, OP_UV_UNWRAP);
        assert_eq!(parsed.uv_layers, vec!["UVMap".to_owned()]);
        assert_eq!(parsed.active_uv_layer.as_deref(), Some("UVMap"));
        assert_eq!(parsed.loop_count, 24);
        assert_eq!(parsed.coordinates_sha256.as_deref(), Some("abc123"));
        assert_eq!(parsed.validation.in_range, Some(true));
        assert_eq!(parsed.validation.out_of_range_loops, 0);
        assert_eq!(parsed.validation.overlapping_face_pairs, 0);
        assert!(parsed.validation.bounds.is_some());
        assert!(parsed.saved, "a successful unwrap saves the revision");

        // A validate result on a UV-less mesh: null layer fields, saved
        // always false (read-only).
        let validate = response_with(json!({
            "operation": "mesh.uv_validate",
            "scene_path": "/tmp/lm020-unit/scene.blend",
            "scene_loaded": true,
            "object_id": "plane-1",
            "has_uv_layer": false,
            "uv_layers": [],
            "active_uv_layer": null,
            "loop_count": 0,
            "coordinates_sha256": null,
            "validation": {
                "in_range": null,
                "out_of_range_loops": 0,
                "overlapping_face_pairs": 0,
                "overlap_examples": [],
                "bounds": null
            },
            "saved": false
        }));
        let parsed = uv_validate_result(&validate).unwrap();
        assert_eq!(parsed.operation, OP_UV_VALIDATE);
        assert!(!parsed.has_uv_layer);
        assert!(parsed.uv_layers.is_empty());
        assert!(parsed.active_uv_layer.is_none());
        assert!(parsed.coordinates_sha256.is_none());
        assert_eq!(parsed.validation.in_range, None);
        assert!(parsed.validation.bounds.is_none());
        assert!(!parsed.saved, "validate must never save");

        // An overlapping/unwrapped result: overlap examples parse.
        let overlap = response_with(json!({
            "operation": "mesh.uv_validate",
            "scene_path": "/tmp/lm020-unit/scene.blend",
            "scene_loaded": true,
            "object_id": "plane-1",
            "has_uv_layer": true,
            "uv_layers": ["UVMap"],
            "active_uv_layer": "UVMap",
            "loop_count": 4,
            "coordinates_sha256": "def456",
            "validation": {
                "in_range": false,
                "out_of_range_loops": 1,
                "overlapping_face_pairs": 1,
                "overlap_examples": [{"face_a": 0, "face_b": 1, "area": 0.25}],
                "bounds": {"u_min": -0.5, "u_max": 1.5, "v_min": 0.0, "v_max": 1.0}
            },
            "saved": false
        }));
        let parsed = uv_validate_result(&overlap).unwrap();
        assert_eq!(parsed.validation.in_range, Some(false));
        assert_eq!(parsed.validation.out_of_range_loops, 1);
        assert_eq!(parsed.validation.overlapping_face_pairs, 1);
        assert_eq!(parsed.validation.overlap_examples.len(), 1);
        assert_eq!(parsed.validation.overlap_examples[0].face_a, 0);
        assert_eq!(parsed.validation.overlap_examples[0].face_b, 1);
        assert!((parsed.validation.overlap_examples[0].area - 0.25).abs() < 1e-12);

        // Wrong operation echoes are rejected by both parsers.
        let wrong = response_with(json!({
            "operation": "mesh.inspect", "scene_path": "/x", "object_id": "c",
            "measurements": {}, "saved": false
        }));
        assert_eq!(
            uv_unwrap_result(&wrong).unwrap_err().category(),
            ErrorCategory::BackendFailure
        );
        assert_eq!(
            uv_validate_result(&wrong).unwrap_err().category(),
            ErrorCategory::BackendFailure
        );
    }

    fn closed_cube_measurements() -> GeometryMeasurements {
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

    fn invalid_cube_measurements() -> GeometryMeasurements {
        GeometryMeasurements {
            bounds_min_m: None,
            bounds_max_m: None,
            ..closed_cube_measurements()
        }
    }

    #[test]
    fn promotion_gate_requires_a_staged_revision_and_tracks_promotion() {
        use libremodeler_core::checks::{
            CheckKind, CheckPlan, CheckSpec, MeasurementOutcome, evaluate_plan,
        };

        let root = std::env::temp_dir().join(format!("lm008-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut staged = StagedScene::new(&root, "scene", BlenderConfig::new());

        let bounds_plan =
            CheckPlan::try_new(vec![CheckSpec::simple(CheckKind::Bounds, true)]).unwrap();
        let finite_plan =
            CheckPlan::try_new(vec![CheckSpec::simple(CheckKind::FiniteCoordinates, true)])
                .unwrap();
        let passing = evaluate_plan(
            &bounds_plan,
            &object_id("cube"),
            &MeasurementOutcome::Measured(closed_cube_measurements()),
        );
        let failing = evaluate_plan(
            &finite_plan,
            &object_id("nancube"),
            &MeasurementOutcome::Measured(invalid_cube_measurements()),
        );

        // Nothing staged yet: even a passing report has nothing to promote.
        let error = staged.promote(&passing).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("scene_path"));
        assert_eq!(staged.promoted_revision(), None);

        // Stage a revision file; the passing report promotes and records
        // its hash.
        std::fs::write(staged.scene_path(), b"revision one").unwrap();
        let outcome = staged.promote(&passing).expect("passing report promotes");
        let PromotionOutcome::Promoted { revision_hash } = &outcome else {
            panic!("passing report must promote: {outcome:?}");
        };
        assert_eq!(
            *revision_hash,
            staged.accepted_revision_hash().unwrap().expect("staged")
        );
        assert_eq!(staged.promoted_revision(), Some(revision_hash.as_str()));

        // A failing report is rejected and leaves the promoted state
        // unchanged (the failed revision is marked unusable by
        // withholding promotion).
        let outcome = staged
            .promote(&failing)
            .expect("decision is reported, not an error");
        let PromotionOutcome::Rejected { reasons } = &outcome else {
            panic!("failing report must reject: {outcome:?}");
        };
        assert_eq!(reasons.len(), 1, "one blocking check: {reasons:?}");
        assert!(reasons[0].contains("finite_coordinates"));
        assert_eq!(staged.promoted_revision(), Some(revision_hash.as_str()));

        let _ = std::fs::remove_dir_all(&root);
    }

    // -----------------------------------------------------------------------
    // LM-009: view rendering (builder validation, PNG normalization, output
    // verification)
    // -----------------------------------------------------------------------

    /// A unique per-test scratch directory under the system temp dir.
    fn unit_temp_dir(tag: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "lm009-unit-{}-{}-{}",
            tag,
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create unit test dir");
        dir
    }

    /// One PNG chunk with a correctly computed CRC.
    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&png_crc32(kind, data).to_be_bytes());
        out
    }

    /// A `tEXt` chunk with the given keyword/value.
    fn png_text_chunk(keyword: &str, value: &str) -> Vec<u8> {
        let mut data = keyword.as_bytes().to_vec();
        data.push(0);
        data.extend_from_slice(value.as_bytes());
        png_chunk(b"tEXt", &data)
    }

    /// A minimal well-formed RGBA PNG of the given dimensions. With
    /// `volatile` true it carries Blender's five volatile timing `tEXt`
    /// chunks plus one non-volatile `tEXt` chunk that must survive
    /// normalization. IDAT content is irrelevant to the chunk walker.
    fn test_png(width: u32, height: u32, volatile: bool) -> Vec<u8> {
        let mut out = PNG_MAGIC.to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        // 8-bit depth, color type 6 (RGBA), compression/filter/interlace 0.
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        out.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        if volatile {
            for (keyword, value) in [
                ("Date", "2026-12-28T00:00:00+00:00"),
                ("RenderTime", "00:00:01.000"),
                ("cycles.ViewLayer.render_time", "1.0"),
                ("cycles.ViewLayer.synchronization_time", "0.0"),
                ("cycles.ViewLayer.total_time", "1.0"),
            ] {
                out.extend_from_slice(&png_text_chunk(keyword, value));
            }
        }
        out.extend_from_slice(&png_text_chunk("Comment", "keep me"));
        out.extend_from_slice(&png_chunk(b"IDAT", &[0x78, 0x9C, 0x03, 0x00]));
        out.extend_from_slice(&png_chunk(b"IEND", &[]));
        out
    }

    #[test]
    fn render_device_parses_wire_tokens() {
        assert_eq!("cpu".parse::<RenderDevice>().unwrap(), RenderDevice::Cpu);
        assert_eq!("gpu".parse::<RenderDevice>().unwrap(), RenderDevice::Gpu);
        assert_eq!(RenderDevice::Cpu.as_str(), "cpu");
        assert_eq!(RenderDevice::Gpu.as_str(), "gpu");
        let error = "CUDA".parse::<RenderDevice>().unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("device"));
    }

    #[test]
    fn render_request_builds_valid_payload() {
        let scene = PathBuf::from("/tmp/lm009-unit/scene.blend");
        let output = PathBuf::from("/tmp/lm009-unit/views/front.png");
        let request = render_request(
            &scene,
            RenderView::Front,
            &output,
            640,
            480,
            RenderDevice::Cpu,
        )
        .expect("valid args");
        assert_eq!(request.operation, OP_VIEW_RENDER);
        let payload = request.payload.expect("payload");
        assert_eq!(payload["scene_path"], "/tmp/lm009-unit/scene.blend");
        assert_eq!(payload["view"], "front");
        assert_eq!(payload["output_path"], "/tmp/lm009-unit/views/front.png");
        assert_eq!(payload["width_px"], 640);
        assert_eq!(payload["height_px"], 480);
        assert_eq!(payload["device"], "cpu");
        // Boundary dimensions are accepted (1 and the documented maximum).
        assert!(
            render_request(
                &scene,
                RenderView::Perspective,
                &output,
                1,
                MAX_DIMENSION_PX,
                RenderDevice::Gpu
            )
            .is_ok()
        );
    }

    #[test]
    fn render_request_rejects_invalid_arguments() {
        let scene = PathBuf::from("/tmp/lm009-unit/scene.blend");
        let output = PathBuf::from("/tmp/lm009-unit/views/front.png");
        // Relative scene path.
        let error = render_request(
            PathBuf::from("scene.blend").as_path(),
            RenderView::Front,
            &output,
            8,
            8,
            RenderDevice::Cpu,
        )
        .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("scene_path"));
        // Relative output path.
        let error = render_request(
            &scene,
            RenderView::Front,
            PathBuf::from("front.png").as_path(),
            8,
            8,
            RenderDevice::Cpu,
        )
        .unwrap_err();
        assert!(error.to_string().contains("output_path"));
        // Output with a parent-dir component.
        let error = render_request(
            &scene,
            RenderView::Front,
            PathBuf::from("/tmp/lm009-unit/../escape/front.png").as_path(),
            8,
            8,
            RenderDevice::Cpu,
        )
        .unwrap_err();
        assert!(error.to_string().contains("output_path"));
        // Non-PNG output.
        let error = render_request(
            &scene,
            RenderView::Front,
            PathBuf::from("/tmp/lm009-unit/front.jpg").as_path(),
            8,
            8,
            RenderDevice::Cpu,
        )
        .unwrap_err();
        assert!(error.to_string().contains(".png"));
        // Output identical to the scene path. Reached with a .png-suffixed
        // scene path (a scene path itself is only required to be absolute;
        // the equality check is defense-in-depth against clobbering the
        // revision file).
        let png_scene = PathBuf::from("/tmp/lm009-unit/scene.png");
        let error = render_request(
            &png_scene,
            RenderView::Front,
            &png_scene,
            8,
            8,
            RenderDevice::Cpu,
        )
        .unwrap_err();
        assert!(error.to_string().contains("scene_path"), "{error}");
        // Dimensions outside 1..=MAX_DIMENSION_PX.
        for (width, height) in [
            (0, 8),
            (8, 0),
            (MAX_DIMENSION_PX + 1, 8),
            (8, MAX_DIMENSION_PX + 1),
        ] {
            let error = render_request(
                &scene,
                RenderView::Top,
                &output,
                width,
                height,
                RenderDevice::Cpu,
            )
            .unwrap_err();
            assert_eq!(error.category(), ErrorCategory::InvalidInput);
            assert!(error.to_string().contains("px"), "{error}");
        }
    }

    #[test]
    fn png_crc32_matches_known_vector() {
        // The IEND chunk of every PNG carries this CRC (verified against
        // a real Blender-rendered PNG: its trailing bytes are
        // 00 00 00 00 49 45 4E 44 AE 42 60 82).
        assert_eq!(png_crc32(b"IEND", b""), 0xAE42_6082);
    }

    #[test]
    fn parse_png_rejects_malformed_blobs() {
        // Not a PNG at all.
        assert!(parse_png(b"definitely not a png").is_err());
        // Signature only: no IHDR means no dimensions -> malformed.
        assert!(parse_png(&PNG_MAGIC).is_err());
        // Truncated chunk header.
        let mut blob = PNG_MAGIC.to_vec();
        blob.extend_from_slice(&[0x00, 0x00, 0x00, 0x0D, b'I', b'H']);
        assert!(parse_png(&blob).is_err());
        // First chunk is not IHDR.
        let mut blob = PNG_MAGIC.to_vec();
        blob.extend_from_slice(&png_chunk(b"tEXt", b"x\0y"));
        assert!(parse_png(&blob).is_err());
        // IHDR with the wrong length.
        let mut blob = PNG_MAGIC.to_vec();
        blob.extend_from_slice(&png_chunk(b"IHDR", &[0u8; 12]));
        assert!(parse_png(&blob).is_err());
        // Truncated chunk data.
        let mut blob = test_png(4, 4, false);
        blob.truncate(blob.len() - 3);
        assert!(parse_png(&blob).is_err());
    }

    #[test]
    fn normalize_png_strips_volatile_text_and_preserves_the_rest() {
        let original = test_png(8, 6, true);
        let (width, height, chunks) = parse_png(&original).expect("well-formed");
        assert_eq!((width, height), (8, 6));
        let normalized = normalize_png(&chunks);

        // The normalized blob re-parses with identical dimensions.
        let (width2, height2, chunks2) = parse_png(&normalized).expect("normalized is well-formed");
        assert_eq!((width2, height2), (8, 6));

        // No volatile keyword survives; the non-volatile tEXt chunk does.
        let mut text_keywords = Vec::new();
        for chunk in &chunks2 {
            if chunk.kind == *b"tEXt" {
                let end = chunk
                    .data
                    .iter()
                    .position(|b| *b == 0)
                    .unwrap_or(chunk.data.len());
                text_keywords.push(String::from_utf8_lossy(&chunk.data[..end]).into_owned());
            }
        }
        for keyword in VOLATILE_PNG_TEXT_KEYS {
            assert!(
                !text_keywords.iter().any(|k| k == keyword),
                "{keyword} survived"
            );
        }
        assert!(
            text_keywords.iter().any(|k| k == "Comment"),
            "Comment tEXt must survive"
        );

        // Every CRC in the normalized output is recomputed correctly: the
        // trailing IEND chunk carries the canonical PNG CRC.
        assert!(normalized.ends_with(&png_chunk(b"IEND", &[])));

        // Normalization is idempotent and deterministic.
        let (_, _, chunks3) = parse_png(&normalized).expect("re-parse");
        assert_eq!(normalize_png(&chunks3), normalized);
    }

    #[test]
    fn verify_render_output_normalizes_and_hashes() {
        let root = unit_temp_dir("verify-ok");
        let scene = root.join("scene.blend");
        let output = root.join("front.png");
        std::fs::write(&scene, b"revision bytes").unwrap();
        std::fs::write(&output, test_png(8, 8, true)).unwrap();

        let provenance = verify_render_output(&output, &scene, 8, 8).expect("valid output");

        // The image hash is the digest of the normalized file on disk.
        let on_disk = std::fs::read(&output).unwrap();
        assert_eq!(provenance.image_sha256, sha256_hex(&on_disk));
        assert!(
            !on_disk.windows(4).any(|w| w == b"Date"),
            "volatile chunk on disk"
        );
        assert!(
            on_disk.windows(7).any(|w| w == b"Comment"),
            "Comment chunk on disk"
        );
        // The revision hash is the digest of the scene file (revision
        // association, LM-009 acceptance).
        assert_eq!(provenance.revision_sha256, sha256_hex(b"revision bytes"));

        // Re-running over the normalized file is stable (idempotent hash).
        let again = verify_render_output(&output, &scene, 8, 8).expect("idempotent");
        assert_eq!(again.image_sha256, provenance.image_sha256);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_render_output_fails_closed() {
        let root = unit_temp_dir("verify-fail");
        let scene = root.join("scene.blend");
        std::fs::write(&scene, b"revision bytes").unwrap();

        // Missing output file.
        let error = verify_render_output(&root.join("nope.png"), &scene, 8, 8).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::BackendFailure);
        assert!(error.to_string().contains("missing or unreadable"));

        // Empty output file.
        let empty = root.join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        let error = verify_render_output(&empty, &scene, 8, 8).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::BackendFailure);
        assert!(error.to_string().contains("empty"));

        // Garbage bytes with a PNG-like prefix.
        let garbage = root.join("garbage.png");
        std::fs::write(&garbage, b"\x89PNG\r\n\x1a\nnot chunks").unwrap();
        let error = verify_render_output(&garbage, &scene, 8, 8).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::BackendFailure);
        assert!(error.to_string().contains("well-formed PNG"));

        // Valid PNG but wrong IHDR dimensions.
        let wrong = root.join("wrong.png");
        std::fs::write(&wrong, test_png(7, 7, false)).unwrap();
        let error = verify_render_output(&wrong, &scene, 8, 8).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::BackendFailure);
        assert!(error.to_string().contains("7x7"), "{error}");

        let _ = std::fs::remove_dir_all(&root);
    }

    // -------------------------------------------------------------------------
    // LM-016 hard-surface operation builders and result parsers
    // -------------------------------------------------------------------------

    #[test]
    fn boolean_builder_validates_operands_and_solver() {
        let scene = scene();
        let target = object_id("housing");
        let operands = [object_id("b1"), object_id("b2")];

        // Default payload carries no solver key; the bridge defaults to exact.
        let request = boolean_request(BooleanOperation::Union, &scene, &target, &operands, None)
            .expect("valid args");
        assert_eq!(request.operation, OP_BOOLEAN_UNION);
        let payload = request.payload.expect("payload");
        assert_eq!(payload["target_id"], "housing");
        assert_eq!(payload["operand_ids"], json!(["b1", "b2"]));
        assert!(payload.get("solver").is_none());

        let request = boolean_request(
            BooleanOperation::Difference,
            &scene,
            &target,
            &operands,
            Some(BooleanSolver::Fast),
        )
        .expect("valid args");
        assert_eq!(request.operation, OP_BOOLEAN_DIFFERENCE);
        assert_eq!(request.payload.expect("payload")["solver"], "fast");

        let request = boolean_request(
            BooleanOperation::Intersect,
            &scene,
            &target,
            &operands,
            Some(BooleanSolver::Exact),
        )
        .expect("valid args");
        assert_eq!(request.operation, OP_BOOLEAN_INTERSECT);
        assert_eq!(request.payload.expect("payload")["solver"], "exact");

        // Empty operand list.
        let error =
            boolean_request(BooleanOperation::Union, &scene, &target, &[], None).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("operand_ids"));

        // Duplicate operands.
        let error = boolean_request(
            BooleanOperation::Union,
            &scene,
            &target,
            &[object_id("b1"), object_id("b1")],
            None,
        )
        .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("duplicate"));

        // Target among operands.
        let error = boolean_request(
            BooleanOperation::Union,
            &scene,
            &target,
            &[object_id("housing")],
            None,
        )
        .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("target_id"));

        // Relative scene path.
        let error = boolean_request(
            BooleanOperation::Union,
            Path::new("relative.blend"),
            &target,
            &operands,
            None,
        )
        .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
    }

    #[test]
    fn bevel_builder_validates_parameters() {
        let scene = scene();
        let id = object_id("housing");

        let request =
            bevel_request(&scene, &id, 0.002, 2, BevelLimitMethod::Angle, None).expect("valid");
        let payload = request.payload.expect("payload");
        assert_eq!(request.operation, OP_BEVEL);
        assert_eq!(payload["width_m"], 0.002);
        assert_eq!(payload["segments"], 2);
        assert_eq!(payload["limit_method"], "angle");
        assert!(payload.get("angle_radians").is_none());

        let request = bevel_request(
            &scene,
            &id,
            0.005,
            1,
            BevelLimitMethod::None,
            Some(std::f64::consts::FRAC_PI_4),
        )
        .expect("valid");
        let payload = request.payload.expect("payload");
        assert_eq!(request.operation, OP_BEVEL);
        assert_eq!(payload["limit_method"], "none");
        assert!(payload["angle_radians"].is_f64());

        for width in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let error =
                bevel_request(&scene, &id, width, 2, BevelLimitMethod::Angle, None).unwrap_err();
            assert_eq!(error.category(), ErrorCategory::InvalidInput);
            assert!(error.to_string().contains("width_m"));
        }
        let error =
            bevel_request(&scene, &id, 0.002, 0, BevelLimitMethod::Angle, None).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("segments"));
        let error =
            bevel_request(&scene, &id, 0.002, 2, BevelLimitMethod::Angle, Some(-0.1)).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("angle_radians"));
        let error = bevel_request(
            &scene,
            &id,
            0.002,
            2,
            BevelLimitMethod::Angle,
            Some(f64::NAN),
        )
        .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
    }

    #[test]
    fn array_builder_validates_count_and_offset() {
        let scene = scene();
        let id = object_id("pin");
        let offset = Vector3::try_new(0.01, 0.0, 0.0).unwrap();

        let request = array_request(&scene, &id, 4, offset).expect("valid");
        let payload = request.payload.expect("payload");
        assert_eq!(request.operation, OP_ARRAY);
        assert_eq!(payload["count"], 4);
        assert_eq!(payload["offset_m"], json!([0.01, 0.0, 0.0]));

        // count 1 is the identity pattern and stays valid.
        assert!(array_request(&scene, &id, 1, offset).is_ok());

        let error = array_request(&scene, &id, 0, offset).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("count"));

        let bad = Vector3 {
            x: f64::NAN,
            ..offset
        };
        let error = array_request(&scene, &id, 2, bad).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("offset_m"));
    }

    #[test]
    fn apply_modifiers_builder_builds_minimal_payload() {
        let scene = scene();
        let id = object_id("housing");
        let request = apply_modifiers_request(&scene, &id).expect("valid");
        assert_eq!(request.operation, OP_APPLY_MODIFIERS);
        let payload = request.payload.expect("payload");
        assert_eq!(payload["object_id"], "housing");
        assert_eq!(payload["scene_path"], "/tmp/lm007-unit/scene.blend");

        let error = apply_modifiers_request(Path::new("relative.blend"), &id).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
    }

    fn material_id(value: &str) -> MaterialId {
        MaterialId::new(value).expect("test ids are valid tokens")
    }

    fn temp_project_root(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "lm019-ops-{}-{tag}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).expect("create temp project root");
        path
    }

    #[test]
    fn material_builder_builds_resolved_payload() {
        use libremodeler_core::material::{ColorSpace, MaterialIntent, TextureReference};

        let root = temp_project_root("resolved");
        std::fs::create_dir_all(root.join("textures")).expect("texture dir");
        std::fs::write(root.join("textures").join("albedo.png"), b"albedo bytes")
            .expect("write texture");
        std::fs::write(root.join("normal.png"), b"normal bytes").expect("write texture");
        let checksum = sha256_hex(b"albedo bytes");

        let intent = MaterialIntent::try_new([0.8, 0.2, 0.1, 1.0], 0.4, 0.0)
            .expect("valid intent")
            .with_base_color_image(
                TextureReference::try_new(
                    "textures/albedo.png",
                    ColorSpace::Srgb,
                    Some(checksum.clone()),
                )
                .expect("valid reference"),
            )
            .with_normal_image(
                TextureReference::try_new("normal.png", ColorSpace::NonColor, None)
                    .expect("valid reference"),
            );

        let request = material_assign_request(
            Path::new("/tmp/lm007-unit/scene.blend"),
            &root,
            &object_id("cube-1"),
            &material_id("steel"),
            &intent,
            false,
        )
        .expect("clean report builds");
        assert_eq!(request.operation, OP_MATERIAL_ASSIGN);
        let payload = request.payload.expect("payload");
        assert_eq!(payload["scene_path"], "/tmp/lm007-unit/scene.blend");
        assert_eq!(payload["object_id"], "cube-1");
        assert_eq!(payload["material_id"], "steel");
        assert_eq!(payload["require_uvs"], json!(false));

        let intent_payload = &payload["intent"];
        assert_eq!(intent_payload["base_color"], json!([0.8, 0.2, 0.1, 1.0]));
        assert_eq!(intent_payload["roughness"], 0.4);
        assert_eq!(intent_payload["metallic"], 0.0);

        // Image references travel as absolute resolved paths with their
        // explicit color spaces; the checksum is carried when present.
        let base_image = &intent_payload["base_color_image"];
        assert_eq!(
            base_image["path"],
            root.join("textures")
                .join("albedo.png")
                .to_string_lossy()
                .as_ref()
        );
        assert_eq!(base_image["color_space"], "srgb");
        assert_eq!(base_image["sha256"], checksum);
        let normal_image = &intent_payload["normal_image"];
        assert_eq!(
            normal_image["path"],
            root.join("normal.png").to_string_lossy().as_ref()
        );
        assert_eq!(normal_image["color_space"], "non_color");
        // An absent checksum is omitted, not sent as null.
        assert!(normal_image.get("sha256").is_none());
        // No image roles: null placeholders keep the wire shape stable.
        assert!(intent_payload["roughness_image"].is_null());

        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn material_builder_reports_missing_images_exhaustively() {
        use libremodeler_core::material::{ColorSpace, MaterialIntent, TextureReference};

        let root = temp_project_root("missing");
        let intent = MaterialIntent::try_new([0.5; 4], 0.5, 0.5)
            .expect("valid intent")
            .with_base_color_image(
                TextureReference::try_new("textures/gone.png", ColorSpace::Srgb, None)
                    .expect("valid reference"),
            )
            .with_normal_image(
                TextureReference::try_new("also-gone.png", ColorSpace::NonColor, None)
                    .expect("valid reference"),
            );

        let error = material_assign_request(
            Path::new("/tmp/lm007-unit/scene.blend"),
            &root,
            &object_id("cube-1"),
            &material_id("steel"),
            &intent,
            false,
        )
        .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        // Every problem is reported together, not just the first.
        let message = error.to_string();
        assert!(message.contains("textures/gone.png"), "{message}");
        assert!(message.contains("also-gone.png"), "{message}");

        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn material_builder_revalidates_intent_and_scene_path() {
        use libremodeler_core::material::{ColorSpace, MaterialIntent, TextureReference};

        let root = temp_project_root("revalidate");
        let object = object_id("cube-1");
        let material = material_id("steel");

        // A struct literal bypasses try_new; the builder re-validates.
        let broken = MaterialIntent {
            base_color: [1.5, 0.0, 0.0, 1.0],
            ..MaterialIntent::try_new([0.5; 4], 0.5, 0.5).expect("valid intent")
        };
        let error = material_assign_request(
            Path::new("/tmp/lm007-unit/scene.blend"),
            &root,
            &object,
            &material,
            &broken,
            false,
        )
        .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("base_color"), "{error}");

        let nonfinite = MaterialIntent {
            roughness: f64::NAN,
            ..MaterialIntent::try_new([0.5; 4], 0.5, 0.5).expect("valid intent")
        };
        assert!(
            material_assign_request(
                Path::new("/tmp/lm007-unit/scene.blend"),
                &root,
                &object,
                &material,
                &nonfinite,
                false,
            )
            .is_err()
        );

        // Unsafe image references are refused before any job is spawned,
        // even though the scene path is valid.
        let unsafe_intent = MaterialIntent::try_new([0.5; 4], 0.5, 0.5)
            .expect("valid intent")
            .with_base_color_image(TextureReference {
                path: "../escape.png".to_owned(),
                color_space: ColorSpace::Srgb,
                sha256: None,
            });
        let error = material_assign_request(
            Path::new("/tmp/lm007-unit/scene.blend"),
            &root,
            &object,
            &material,
            &unsafe_intent,
            false,
        )
        .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        // The lexical '..' violation is refused before any job is spawned.
        assert!(error.to_string().contains(".."), "{error}");

        let error = material_assign_request(
            Path::new("relative.blend"),
            &root,
            &object,
            &material,
            &MaterialIntent::try_new([0.5; 4], 0.5, 0.5).expect("valid intent"),
            false,
        )
        .unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("scene_path"));

        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    fn boolean_document(operation: &str) -> Value {
        json!({
            "operation": operation,
            "target_id": "housing",
            "removed_operand_ids": ["b1"],
            "modifier": {
                "type": "BOOLEAN",
                "boolean_operation": if operation == "mesh.boolean_union" { "UNION" } else { "DIFFERENCE" },
                "solver": "EXACT",
            },
            "topology": {
                "vertices_before": 8, "edges_before": 12, "faces_before": 6,
                "vertices_after": 16, "edges_after": 28, "faces_after": 14,
            },
            "scene_path": "/tmp/lm007-unit/scene.blend",
            "saved": true,
        })
    }

    #[test]
    fn boolean_result_parses_all_three_operations() {
        for (operation, modifier_operation) in [
            (OP_BOOLEAN_UNION, "UNION"),
            (OP_BOOLEAN_DIFFERENCE, "DIFFERENCE"),
            (OP_BOOLEAN_INTERSECT, "INTERSECT"),
        ] {
            let mut document = boolean_document(operation);
            document["modifier"]["boolean_operation"] = json!(modifier_operation);
            let parsed = boolean_result(&response_with(document)).expect("parses");
            assert_eq!(parsed.operation, operation);
            assert_eq!(parsed.target_id, "housing");
            assert_eq!(parsed.removed_operand_ids, vec!["b1".to_string()]);
            assert_eq!(parsed.modifier.r#type, "BOOLEAN");
            assert_eq!(parsed.modifier.boolean_operation, modifier_operation);
            assert_eq!(parsed.modifier.solver, "EXACT");
            assert_eq!(parsed.topology.vertices_before, 8);
            assert_eq!(parsed.topology.faces_after, 14);
            assert!(parsed.saved);
        }

        // A non-boolean echo is rejected.
        let wrong = response_with(json!({
            "operation": "object.join", "target_id": "housing",
            "removed_operand_ids": [], "saved": true
        }));
        assert_eq!(
            boolean_result(&wrong).unwrap_err().category(),
            ErrorCategory::BackendFailure
        );
    }

    #[test]
    fn bevel_and_array_results_parse_typed_records() {
        let bevel = response_with(json!({
            "operation": "mesh.bevel",
            "object_id": "housing",
            "modifier": {
                "type": "BEVEL", "width_m": 0.002, "segments": 2,
                "limit_method": "angle", "angle_radians": 0.5235987755982988,
            },
            "topology": {
                "vertices_before": 8, "edges_before": 12, "faces_before": 6,
                "vertices_after": 24, "edges_after": 36, "faces_after": 14,
            },
            "scene_path": "/tmp/lm007-unit/scene.blend",
            "saved": true,
        }));
        let parsed = bevel_result(&bevel).expect("parses");
        assert_eq!(parsed.modifier.width_m, 0.002);
        assert_eq!(parsed.modifier.segments, 2);
        assert_eq!(parsed.modifier.limit_method, "angle");
        assert_eq!(parsed.topology.vertices_after, 24);

        let array = response_with(json!({
            "operation": "mesh.array",
            "object_id": "pin",
            "modifier": {"type": "ARRAY", "count": 4, "offset_m": [0.01, 0.0, 0.0]},
            "topology": {
                "vertices_before": 64, "edges_before": 128, "faces_before": 66,
                "vertices_after": 256, "edges_after": 512, "faces_after": 264,
            },
            "scene_path": "/tmp/lm007-unit/scene.blend",
            "saved": true,
        }));
        let parsed = array_result(&array).expect("parses");
        assert_eq!(parsed.modifier.count, 4);
        assert_eq!(parsed.modifier.offset_m, [0.01, 0.0, 0.0]);
        assert_eq!(parsed.topology.faces_after, 264);

        // Malformed bodies are rejected.
        let malformed = response_with(json!({
            "operation": "mesh.bevel", "object_id": "housing",
            "modifier": {"type": "BEVEL"}, "saved": true
        }));
        assert!(bevel_result(&malformed).is_err());
    }

    #[test]
    fn apply_modifiers_result_parses_stack_records() {
        let document = response_with(json!({
            "operation": "object.apply_modifiers",
            "object_id": "housing",
            "applied": [
                {"name": "lm_array", "type": "ARRAY"},
                {"name": "Solidify", "type": "SOLIDIFY"},
            ],
            "topology": {
                "vertices_before": 8, "edges_before": 12, "faces_before": 6,
                "vertices_after": 16, "edges_after": 24, "faces_after": 12,
            },
            "scene_path": "/tmp/lm007-unit/scene.blend",
            "saved": true,
        }));
        let parsed = apply_modifiers_result(&document).expect("parses");
        assert_eq!(parsed.applied.len(), 2);
        assert_eq!(parsed.applied[0].name, "lm_array");
        assert_eq!(parsed.applied[1].r#type, "SOLIDIFY");
        assert_eq!(parsed.topology.faces_before, 6);

        // An empty stack is a valid empty record.
        let empty = response_with(json!({
            "operation": "object.apply_modifiers",
            "object_id": "housing",
            "applied": [],
            "topology": {
                "vertices_before": 8, "edges_before": 12, "faces_before": 6,
                "vertices_after": 8, "edges_after": 12, "faces_after": 6,
            },
            "scene_path": "/tmp/lm007-unit/scene.blend",
            "saved": true,
        }));
        let parsed = apply_modifiers_result(&empty).expect("parses");
        assert!(parsed.applied.is_empty());
        assert_eq!(parsed.topology.vertices_after, 8);
    }
    #[test]
    fn asset_export_request_validates_before_spawning() {
        let scene = scene();
        let target = PathBuf::from("/tmp/lm021-unit/out/scene.glb");

        // The fully valid request: every relevant field present, object_ids
        // omitted when empty (export every tracked mesh object).
        let request =
            asset_export_request(&scene, &[], "glb", &target, false).expect("valid request");
        assert_eq!(request.operation, OP_ASSET_EXPORT);
        let payload = request.payload.expect("payload");
        assert_eq!(payload["scene_path"], "/tmp/lm007-unit/scene.blend");
        assert_eq!(payload["format"], "glb");
        assert_eq!(payload["target_path"], "/tmp/lm021-unit/out/scene.glb");
        assert_eq!(payload["overwrite"], false);
        assert!(payload.get("object_ids").is_none());

        // Untested formats are a typed missing capability, never a silent
        // write (LM-021: advertise formats only when tested).
        let error = asset_export_request(&scene, &[], "stl", &target, false).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::MissingCapability);
        assert!(error.to_string().contains("stl"));
        let error = asset_export_request(&scene, &[], "FBX", &target, false).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::MissingCapability);

        // Malformed targets are refused before any job spawns.
        let relative = PathBuf::from("out/scene.glb");
        assert_eq!(
            asset_export_request(&scene, &[], "glb", &relative, false)
                .unwrap_err()
                .category(),
            ErrorCategory::InvalidInput
        );
        let wrong_extension = PathBuf::from("/tmp/lm021-unit/out/scene.stl");
        assert!(asset_export_request(&scene, &[], "glb", &wrong_extension, false).is_err());
        // The artifact may never replace the native scene (DESIGN.md 11.2).
        let same = PathBuf::from("/tmp/lm007-unit/scene.blend");
        assert!(asset_export_request(&scene, &[], "glb", &same, false).is_err());

        // Duplicate object ids are refused; a valid selection serializes.
        let ids = [object_id("cube-1"), object_id("cube-1")];
        assert!(asset_export_request(&scene, &ids, "glb", &target, false).is_err());
        let ids = [object_id("cube-1"), object_id("plane-1")];
        let request = asset_export_request(&scene, &ids, "glb", &target, true).expect("valid");
        let payload = request.payload.expect("payload");
        assert_eq!(payload["object_ids"], json!(["cube-1", "plane-1"]));
        assert_eq!(payload["overwrite"], true);
    }

    #[test]
    fn asset_reimport_request_validates_before_spawning() {
        // The payload carries no scene path: re-import is isolated.
        let root = unit_temp_dir("asset-reimport");
        let artifact = root.join("scene.glb");
        std::fs::write(&artifact, b"glTF").expect("write placeholder artifact");

        let request = asset_reimport_request(&artifact).expect("valid request");
        assert_eq!(request.operation, OP_ASSET_REIMPORT);
        let payload = request.payload.expect("payload");
        assert_eq!(payload["glb_path"], artifact.to_string_lossy().as_ref());
        assert!(payload.get("scene_path").is_none());

        let relative = PathBuf::from("scene.glb");
        assert_eq!(
            asset_reimport_request(&relative).unwrap_err().category(),
            ErrorCategory::InvalidInput
        );
        let wrong_extension = root.join("scene.stl");
        std::fs::write(&wrong_extension, b"stub").expect("write stub");
        assert!(asset_reimport_request(&wrong_extension).is_err());
        // Missing artifacts fail fast, before the job spawns.
        let missing = root.join("missing.glb");
        let error = asset_reimport_request(&missing).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("missing.glb"));
    }

    #[test]
    fn asset_results_parse_typed_documents() {
        // A successful export: container facts, units, per-object evidence.
        let response = response_with(json!({
            "operation": "asset.export",
            "scene_path": "/tmp/lm021-unit/scene.blend",
            "scene_loaded": true,
            "format": "glb",
            "target_path": "/tmp/lm021-unit/out/scene.glb",
            "byte_size": 1948,
            "sha256": "ab".repeat(32),
            "gltf_version": "2.0",
            "gltf_generator": "Khronos glTF Blender I/O v5.3.43",
            "gltf_counts": {
                "meshes": 1, "materials": 1, "images": 1, "nodes": 1,
            },
            "scene_units": {
                "system": "METRIC", "scale_length": 1.0, "length_unit": "METERS",
            },
            "objects": [{
                "object_id": "cube-1",
                "name": "Cube",
                "vertex_count": 24,
                "face_count": 6,
                "loop_count": 24,
                "triangle_count": 12,
                "dimensions_m": [2.0, 2.0, 2.0],
                "uv_layers": ["UVMap"],
                "modifier_count": 0,
                "materials": [{
                    "name": "painted",
                    "base_color": [0.9, 0.2, 0.1, 1.0],
                    "roughness": 0.5,
                    "metallic": 0.0,
                    "images": [{
                        "name": "albedo",
                        "source_path": "/tmp/lm021-unit/textures/albedo.png",
                        "colorspace": "sRGB",
                        "width_px": 4,
                        "height_px": 4,
                    }],
                }],
            }],
            "warnings": [],
            "saved": false,
        }));
        let parsed = asset_export_result(&response).expect("parses");
        assert_eq!(parsed.operation, OP_ASSET_EXPORT);
        assert!(parsed.scene_loaded);
        assert_eq!(parsed.format, "glb");
        assert_eq!(parsed.byte_size, 1948);
        assert_eq!(parsed.gltf_counts.images, 1);
        assert_eq!(parsed.scene_units.scale_length, 1.0);
        assert_eq!(parsed.objects.len(), 1);
        assert_eq!(parsed.objects[0].triangle_count, 12);
        assert_eq!(parsed.objects[0].materials[0].images[0].colorspace, "sRGB");
        assert!(!parsed.saved);

        // A successful re-import: isolation evidence plus measurements.
        let response = response_with(json!({
            "operation": "asset.reimport",
            "glb_path": "/tmp/lm021-unit/out/scene.glb",
            "cleared_datablocks": {
                "objects": 3, "meshes": 1, "materials": 2, "images": 2,
            },
            "imported_object_count": 1,
            "objects": [{
                "name": "Cube",
                "vertex_count": 24,
                "edge_count": 36,
                "face_count": 12,
                "loop_count": 36,
                "triangle_count": 12,
                "dimensions_m": [2.0, 2.0, 2.0],
                "bounds_min_m": [-1.0, -1.0, -1.0],
                "bounds_max_m": [1.0, 1.0, 1.0],
                "uv_layers": ["UVMap"],
                "materials": [{
                    "name": "painted",
                    "base_color": [0.9, 0.2, 0.1, 1.0],
                    "roughness": 0.5,
                    "metallic": 0.0,
                    "images": [{
                        "name": "albedo",
                        "colorspace": "sRGB",
                        "width_px": 4,
                        "height_px": 4,
                        "packed": true,
                    }],
                }],
            }],
            "saved": false,
        }));
        let parsed = asset_reimport_result(&response).expect("parses");
        assert_eq!(parsed.operation, OP_ASSET_REIMPORT);
        assert_eq!(parsed.cleared_datablocks.get("objects"), Some(&3));
        assert_eq!(parsed.imported_object_count, 1);
        assert_eq!(parsed.objects[0].face_count, 12);
        assert!(parsed.objects[0].materials[0].images[0].packed);
        assert!(!parsed.saved);

        // The parsers must not swallow the other operation's document.
        let export_doc = json!({
            "operation": "asset.export",
            "scene_path": "/tmp/x.blend", "scene_loaded": false, "format": "glb",
            "target_path": "/tmp/x.glb", "byte_size": 1, "sha256": "ab".repeat(32),
            "gltf_version": "2.0", "gltf_generator": "g",
            "gltf_counts": {"meshes": 0, "materials": 0, "images": 0, "nodes": 0},
            "scene_units": {"system": "METRIC", "scale_length": 1.0,
                            "length_unit": "METERS"},
            "objects": [], "warnings": [], "saved": false,
        });
        assert_eq!(
            asset_reimport_result(&response_with(export_doc.clone()))
                .unwrap_err()
                .category(),
            ErrorCategory::BackendFailure
        );
        assert_eq!(
            asset_export_result(&response_with(json!({
                "operation": "asset.reimport",
            })))
            .unwrap_err()
            .category(),
            ErrorCategory::BackendFailure
        );
    }
}
