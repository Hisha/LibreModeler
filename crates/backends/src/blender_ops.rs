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

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use libremodeler_core::ContractError;
use libremodeler_core::id::ObjectId;
use libremodeler_core::storage::{StorageError, hash_file};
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

/// Extracts and validates the typed result document of an operation.
fn parse_result<T: DeserializeOwned>(
    response: &BridgeResponse,
    expected_operation: &str,
) -> Result<T, ContractError> {
    let value = response.result.as_ref().ok_or_else(|| {
        ContractError::backend_failure(
            "blender",
            format!("{expected_operation} response without a result"),
        )
    })?;
    if value.get("operation").and_then(Value::as_str) != Some(expected_operation) {
        let found = value
            .get("operation")
            .map(Value::to_string)
            .unwrap_or_else(|| "missing".to_owned());
        return Err(ContractError::backend_failure(
            "blender",
            format!("{expected_operation} result has an unexpected operation field: {found}"),
        ));
    }
    serde_json::from_value::<T>(value.clone()).map_err(|error| {
        ContractError::backend_failure(
            "blender",
            format!("malformed {expected_operation} result: {error}"),
        )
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
/// operations).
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
                "vertex_count": 64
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
}
