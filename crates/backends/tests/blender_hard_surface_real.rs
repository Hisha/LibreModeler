//! LM-016 real-Blender acceptance tests (DESIGN.md 7, 8.2, 10: bridge
//! tests must exercise the actual Blender runtime, not a simulation).
//!
//! Acceptance criteria covered here:
//!
//! - (A) a stepped housing with an offset opening and a mounting pattern
//!   is composed from the hard-surface operations (booleans, bevel,
//!   array, modifier application);
//! - (B) dimensions, openings and pattern positions are verified within
//!   the declared test tolerance ([`TOLERANCE`]), and the housing's
//!   stable object id survives the whole composition;
//! - (C) invalid inputs are rejected with structured errors and leave
//!   the accepted revision hash unchanged.
//!
//! Geometry notes (uniform-scale transforms only, Z-up meters):
//!
//! - lower block: 0.24 m cube centered at (0, 0, 0.12) — bounds
//!   x,y ∈ [−0.12, 0.12], z ∈ [0, 0.24];
//! - upper step: 0.12 m cube centered at (0.06, 0, 0.29) — bounds
//!   x ∈ [0, 0.12], y ∈ [−0.06, 0.06], z ∈ [0.23, 0.35]; it overlaps
//!   the lower block by 1 cm so the union never relies on coplanar
//!   face handling;
//! - offset opening: r 0.03 m cylinder (32 segments, 0.4 m tall) at
//!   (−0.06, 0, 0.12), cut through the lower block by a difference;
//! - mounting pattern: r 0.015 m cylinder at (−0.09, −0.09, 0.12)
//!   arrayed twice (constant object-space offsets of 0.18 m along x
//!   and y) into a 2×2 grid at (±0.09, ±0.09), cut by a difference.
//!
//! Like the LM-007 real tests, these skip loudly when no Blender
//! executable is available; a skip counts as *not run* for assignment
//! evidence purposes.

use std::time::Instant;

use libremodeler_backends::{
    BevelLimitMethod, BlenderConfig, BooleanOperation, BooleanSolver, StagedScene,
    apply_modifiers_request, apply_modifiers_result, array_request, array_result, bevel_request,
    bevel_result, boolean_request, boolean_result, create_cube_request, create_cylinder_request,
    create_result, describe_request, describe_result, inspect_request, inspect_result,
    transform_request,
};
use libremodeler_core::ErrorCategory;
use libremodeler_core::checks::GeometryMeasurements;
use libremodeler_core::id::ObjectId;
use libremodeler_core::units::{Transform, Vector3};

/// Declared test tolerance (same rationale as the LM-007 real tests:
/// Blender reports geometry derived from float32 meshes, so dimensions
/// and positions are compared within 1e-6 m).
const TOLERANCE: f64 = 1e-6;

/// A uniquely named temporary directory removed on drop.
struct TestDir(std::path::PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lm016-real-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create test directory");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Resolves the real Blender executable or skips the test loudly.
fn resolve_or_skip() -> Option<std::path::PathBuf> {
    match BlenderConfig::new().resolve_executable() {
        Ok(executable) => Some(executable),
        Err(error) => {
            eprintln!(
                "LM-016 SKIP: no Blender executable available on this machine \
                 ({error}); the real-Blender hard-surface checks did NOT run."
            );
            None
        }
    }
}

fn object_id(value: &str) -> ObjectId {
    ObjectId::new(value).expect("test ids are valid tokens")
}

fn assert_close(actual: f64, expected: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= TOLERANCE,
        "{what}: expected {expected}, got {actual} (tolerance {TOLERANCE})"
    );
}

fn assert_vector_close(actual: [f64; 3], expected: [f64; 3], what: &str) {
    for (index, (got, want)) in actual.iter().zip(expected).enumerate() {
        assert_close(*got, want, &format!("{what}[{index}]"));
    }
}

/// Runs one bridge job and panics with the request context on failure.
macro_rules! run {
    ($staged:expr, $request:expr, $context:expr) => {
        $staged
            .run(&$request)
            .unwrap_or_else(|error| panic!("{}: {error}", $context))
    };
}

#[test]
fn real_blender_hard_surface_stepped_housing() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("housing");
    let config = BlenderConfig::new().with_executable(&executable);
    let staged = StagedScene::new(test.path(), "scene", config);
    let scene = staged.scene_path();

    let started = Instant::now();

    // --- 1. Compose the stepped housing from two cubes (union). --------
    // Lower block: 0.24 m cube, base on z=0.
    let request = create_cube_request(scene, 0.24, &object_id("housing")).expect("valid cube args");
    let response = run!(staged, request, "create lower block");
    let created = create_result(&response).expect("typed create result");
    assert_eq!(created.object_id, "housing");
    assert_vector_close(created.dimensions_m, [0.24; 3], "lower block dimensions_m");
    assert!(created.saved);
    // Seat the block on z=0: bounds x,y ∈ [−0.12, 0.12], z ∈ [0, 0.24].
    let housing_transform = Transform::try_new(
        Vector3::try_new(0.0, 0.0, 0.12).expect("finite vector"),
        [0.0; 3],
        1.0,
    )
    .expect("valid transform");
    let request = transform_request(scene, &object_id("housing"), &housing_transform)
        .expect("valid transform");
    run!(staged, request, "seat lower block");

    // Upper step: 0.12 m cube overlapping the lower block by 1 cm.
    let request = create_cube_request(scene, 0.12, &object_id("step")).expect("valid cube args");
    let response = run!(staged, request, "create upper step");
    let created = create_result(&response).expect("typed create result");
    assert_vector_close(created.dimensions_m, [0.12; 3], "upper step dimensions_m");
    let step_transform = Transform::try_new(
        Vector3::try_new(0.06, 0.0, 0.29).expect("finite vector"),
        [0.0; 3],
        1.0,
    )
    .expect("valid transform");
    let request =
        transform_request(scene, &object_id("step"), &step_transform).expect("valid transform");
    run!(staged, request, "position upper step");

    // Union: the housing keeps its id, the step is consumed.
    let request = boolean_request(
        BooleanOperation::Union,
        scene,
        &object_id("housing"),
        &[object_id("step")],
        None,
    )
    .expect("valid boolean args");
    let response = run!(staged, request, "union step into housing");
    let unioned = boolean_result(&response).expect("typed boolean result");
    assert_eq!(unioned.operation, "mesh.boolean_union");
    assert_eq!(unioned.target_id, "housing");
    assert_eq!(unioned.removed_operand_ids, vec!["step".to_string()]);
    assert_eq!(unioned.modifier.r#type, "BOOLEAN");
    assert_eq!(unioned.modifier.boolean_operation, "UNION");
    assert_eq!(unioned.topology.faces_before, 6, "a cube has 6 faces");
    assert!(
        unioned.topology.faces_after > 6,
        "the union of two overlapping cubes must add geometry: {:?}",
        unioned.topology
    );
    assert!(unioned.saved);

    // The union's bounds are the design bounds of the stepped housing.
    let request = inspect_request(scene, &object_id("housing")).expect("valid inspect args");
    let response = run!(staged, request, "inspect union");
    let inspected = inspect_result(&response).expect("typed inspect result");
    assert_housing_bounds(&inspected.measurements, "after union");
    assert_closed_solid(&inspected.measurements, "after union");

    // --- 2. Offset opening: a through hole at (−0.06, 0). --------------
    let request = create_cylinder_request(scene, 0.03, 0.4, 32, &object_id("opening"))
        .expect("valid cylinder args");
    let response = run!(staged, request, "create opening cutter");
    let created = create_result(&response).expect("typed create result");
    assert_vector_close(
        created.dimensions_m,
        [0.06, 0.06, 0.4],
        "opening cutter dimensions_m",
    );
    let opening_transform = Transform::try_new(
        Vector3::try_new(-0.06, 0.0, 0.12).expect("finite vector"),
        [0.0; 3],
        1.0,
    )
    .expect("valid transform");
    let request = transform_request(scene, &object_id("opening"), &opening_transform)
        .expect("valid transform");
    run!(staged, request, "position opening cutter");

    // Verify the cutter sits at the designed offset before cutting.
    let request = inspect_request(scene, &object_id("opening")).expect("valid inspect args");
    let response = run!(staged, request, "inspect opening cutter");
    let cutter = inspect_result(&response).expect("typed inspect result");
    assert_vector_close(
        cutter.measurements.bounds_min_m.expect("finite bounds"),
        [-0.09, -0.03, -0.08],
        "opening cutter bounds_min_m",
    );
    assert_vector_close(
        cutter.measurements.bounds_max_m.expect("finite bounds"),
        [-0.03, 0.03, 0.32],
        "opening cutter bounds_max_m",
    );

    let bounds_before_opening = housing_bounds(&inspected.measurements);
    let request = boolean_request(
        BooleanOperation::Difference,
        scene,
        &object_id("housing"),
        &[object_id("opening")],
        Some(BooleanSolver::Exact),
    )
    .expect("valid boolean args");
    let response = run!(staged, request, "cut opening");
    let cut = boolean_result(&response).expect("typed boolean result");
    assert_eq!(cut.operation, "mesh.boolean_difference");
    assert_eq!(cut.removed_operand_ids, vec!["opening".to_string()]);
    assert_eq!(cut.modifier.boolean_operation, "DIFFERENCE");
    assert_eq!(cut.modifier.solver, "EXACT");
    assert!(
        cut.topology.faces_after > cut.topology.faces_before,
        "a through hole must add wall geometry: {:?}",
        cut.topology
    );
    assert!(cut.saved);

    let request = inspect_request(scene, &object_id("housing")).expect("valid inspect args");
    let response = run!(staged, request, "inspect after opening");
    let inspected = inspect_result(&response).expect("typed inspect result");
    // A through hole does not change the outer bounds.
    assert_eq!(
        housing_bounds(&inspected.measurements),
        bounds_before_opening,
        "the opening cut must not change the outer bounds"
    );
    assert_closed_solid(&inspected.measurements, "after opening");

    // --- 3. Mounting pattern: 2×2 grid of r 0.015 holes. ---------------
    let request = create_cylinder_request(scene, 0.015, 0.4, 32, &object_id("pin"))
        .expect("valid cylinder args");
    let response = run!(staged, request, "create pattern pin");
    let created = create_result(&response).expect("typed create result");
    assert_vector_close(created.dimensions_m, [0.03, 0.03, 0.4], "pin dimensions_m");
    let pin_transform = Transform::try_new(
        Vector3::try_new(-0.09, -0.09, 0.12).expect("finite vector"),
        [0.0; 3],
        1.0,
    )
    .expect("valid transform");
    let request =
        transform_request(scene, &object_id("pin"), &pin_transform).expect("valid transform");
    run!(staged, request, "position pin");

    // Two array passes build the 2×2 grid: constant object-space
    // offsets of 0.18 m along x and y from the corner pin.
    let x_offset = Vector3::try_new(0.18, 0.0, 0.0).expect("finite vector");
    let request = array_request(scene, &object_id("pin"), 2, x_offset).expect("valid args");
    let response = run!(staged, request, "array pin along x");
    let arrayed = array_result(&response).expect("typed array result");
    assert_eq!(arrayed.operation, "mesh.array");
    assert_eq!(arrayed.modifier.count, 2);
    assert_eq!(arrayed.modifier.offset_m, [0.18, 0.0, 0.0]);
    assert_eq!(
        arrayed.topology.vertices_after,
        2 * arrayed.topology.vertices_before,
        "an array of 2 duplicates the geometry exactly"
    );
    assert!(arrayed.saved);

    let y_offset = Vector3::try_new(0.0, 0.18, 0.0).expect("finite vector");
    let request = array_request(scene, &object_id("pin"), 2, y_offset).expect("valid args");
    let response = run!(staged, request, "array pin along y");
    let arrayed = array_result(&response).expect("typed array result");
    assert_eq!(arrayed.modifier.offset_m, [0.0, 0.18, 0.0]);
    assert_eq!(
        arrayed.topology.vertices_after,
        2 * arrayed.topology.vertices_before
    );
    assert!(arrayed.saved);

    // Verify the pattern geometry before cutting: the 2×2 grid spans
    // [−0.105, 0.105] in x and y (pin radius 0.015 around centers at
    // ±0.09) and forms exactly 4 disconnected components.
    let request = inspect_request(scene, &object_id("pin")).expect("valid inspect args");
    let response = run!(staged, request, "inspect arrayed pin");
    let pattern = inspect_result(&response).expect("typed inspect result");
    assert_vector_close(
        pattern.measurements.bounds_min_m.expect("finite bounds"),
        [-0.105, -0.105, -0.08],
        "pattern bounds_min_m",
    );
    assert_vector_close(
        pattern.measurements.bounds_max_m.expect("finite bounds"),
        [0.105, 0.105, 0.32],
        "pattern bounds_max_m",
    );
    assert_eq!(
        pattern.measurements.connected_component_count, 4,
        "the 2×2 grid must form 4 separate pins"
    );

    let bounds_before_pattern = housing_bounds(&inspected.measurements);
    let request = boolean_request(
        BooleanOperation::Difference,
        scene,
        &object_id("housing"),
        &[object_id("pin")],
        None,
    )
    .expect("valid boolean args");
    let response = run!(staged, request, "cut mounting pattern");
    let cut = boolean_result(&response).expect("typed boolean result");
    assert_eq!(cut.removed_operand_ids, vec!["pin".to_string()]);
    assert!(cut.topology.faces_after > cut.topology.faces_before);
    assert!(cut.saved);

    let request = inspect_request(scene, &object_id("housing")).expect("valid inspect args");
    let response = run!(staged, request, "inspect after pattern");
    let inspected = inspect_result(&response).expect("typed inspect result");
    assert_eq!(
        housing_bounds(&inspected.measurements),
        bounds_before_pattern,
        "the pattern cut must not change the outer bounds"
    );
    assert_closed_solid(&inspected.measurements, "after pattern");

    // --- 4. Opening positions proven by void probes. --------------------
    // A probe cube strictly inside the opening hole proves the void: a
    // difference whose operand sits inside solid material would carve a
    // cavity, adding wall faces and vertices; a difference whose operand
    // sits in the void adds none. (The exact solver may still weld
    // pre-existing duplicate vertices left by the multi-cutter pattern
    // cut, which only *removes* geometry — observed on Blender 5.3.0 —
    // so the sound invariant is "no faces added", not exact equality.)
    let request =
        create_cube_request(scene, 0.04, &object_id("probe-opening")).expect("valid cube args");
    let response = run!(staged, request, "create opening probe");
    create_result(&response).expect("typed create result");
    let probe_transform = Transform::try_new(
        Vector3::try_new(-0.06, 0.0, 0.12).expect("finite vector"),
        [0.0; 3],
        1.0,
    )
    .expect("valid transform");
    let request = transform_request(scene, &object_id("probe-opening"), &probe_transform)
        .expect("valid transform");
    run!(staged, request, "position opening probe");
    let request = boolean_request(
        BooleanOperation::Difference,
        scene,
        &object_id("housing"),
        &[object_id("probe-opening")],
        None,
    )
    .expect("valid boolean args");
    let response = run!(staged, request, "probe opening void");
    let probe = boolean_result(&response).expect("typed boolean result");
    assert_eq!(
        probe.topology.faces_after, probe.topology.faces_before,
        "the opening hole must be void at (−0.06, 0): a probe inside solid \
         material would carve wall faces, got {:?}",
        probe.topology
    );
    assert!(
        probe.topology.vertices_after <= probe.topology.vertices_before,
        "the opening probe must not add vertices at (−0.06, 0): {:?}",
        probe.topology
    );

    // The probe pass must leave the solid closed and the bounds intact.
    let request = inspect_request(scene, &object_id("housing")).expect("valid inspect args");
    let response = run!(staged, request, "inspect after opening probe");
    let inspected = inspect_result(&response).expect("typed inspect result");
    assert_eq!(
        housing_bounds(&inspected.measurements),
        bounds_before_pattern,
        "the opening probe must not change the outer bounds"
    );
    assert_closed_solid(&inspected.measurements, "after opening probe");

    // The same probe technique for one mounting hole of the 2×2 grid
    // (probe cube 0.02 m; its corner distance 0.0141 m < 0.015 m hole
    // radius), with the same "no faces added" invariant.
    let request =
        create_cube_request(scene, 0.02, &object_id("probe-mount")).expect("valid cube args");
    let response = run!(staged, request, "create mounting probe");
    create_result(&response).expect("typed create result");
    let probe_transform = Transform::try_new(
        Vector3::try_new(0.09, -0.09, 0.12).expect("finite vector"),
        [0.0; 3],
        1.0,
    )
    .expect("valid transform");
    let request = transform_request(scene, &object_id("probe-mount"), &probe_transform)
        .expect("valid transform");
    run!(staged, request, "position mounting probe");
    let request = boolean_request(
        BooleanOperation::Difference,
        scene,
        &object_id("housing"),
        &[object_id("probe-mount")],
        None,
    )
    .expect("valid boolean args");
    let response = run!(staged, request, "probe mounting void");
    let probe = boolean_result(&response).expect("typed boolean result");
    assert_eq!(
        probe.topology.faces_after, probe.topology.faces_before,
        "the mounting hole must be void at (0.09, −0.09): a probe inside \
         solid material would carve wall faces, got {:?}",
        probe.topology
    );
    assert!(
        probe.topology.vertices_after <= probe.topology.vertices_before,
        "the mounting probe must not add vertices at (0.09, −0.09): {:?}",
        probe.topology
    );

    // --- 5. Identity survives the whole composition. --------------------
    let request = describe_request(scene).expect("valid describe args");
    let response = run!(staged, request, "final describe");
    let described = describe_result(&response).expect("typed describe result");
    assert_eq!(
        described.object_count, 1,
        "only the housing must remain (all operands consumed)"
    );
    let housing = described
        .objects
        .iter()
        .find(|object| object.object_id.as_deref() == Some("housing"))
        .expect("the housing object id must survive composition");
    assert_eq!(housing.object_type, "MESH");

    eprintln!(
        "LM-016 housing composition verified in {:.1}s",
        started.elapsed().as_secs_f64()
    );
}

/// Extracts the world-space extents of a measured object for comparison.
fn housing_bounds(measurements: &GeometryMeasurements) -> [f64; 3] {
    // Only the extents matter for the bounds-unchanged checks.
    let min = measurements.bounds_min_m.expect("finite bounds");
    let max = measurements.bounds_max_m.expect("finite bounds");
    [max[0] - min[0], max[1] - min[1], max[2] - min[2]]
}

/// Checks the stepped-housing extents against the design within
/// [`TOLERANCE`]: 0.24 × 0.24 footprint, 0.35 m tall (lower block to
/// the step top), centered on x and y with the base at z = 0.
fn assert_housing_bounds(measurements: &GeometryMeasurements, context: &str) {
    assert_vector_close(
        measurements.bounds_min_m.expect("finite bounds"),
        [-0.12, -0.12, 0.0],
        &format!("housing bounds_min_m {context}"),
    );
    assert_vector_close(
        measurements.bounds_max_m.expect("finite bounds"),
        [0.12, 0.12, 0.35],
        &format!("housing bounds_max_m {context}"),
    );
}

/// Asserts the measurement describes a closed, single-component solid
/// with finite coordinates (the post-cut watertightness checks).
fn assert_closed_solid(measurements: &GeometryMeasurements, context: &str) {
    assert_eq!(
        measurements.nonfinite_coordinate_count, 0,
        "no non-finite coordinates {context}"
    );
    assert_eq!(
        measurements.boundary_edge_count, 0,
        "no open boundary edges {context}"
    );
    assert_eq!(
        measurements.nonmanifold_edge_count, 0,
        "no non-manifold edges {context}"
    );
    assert_eq!(measurements.loose_edge_count, 0, "no loose edges {context}");
    assert_eq!(
        measurements.connected_component_count, 1,
        "exactly one connected component {context}"
    );
}

#[test]
fn real_blender_boolean_fast_solver_and_empty_intersect() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("solver");
    let config = BlenderConfig::new().with_executable(&executable);
    let staged = StagedScene::new(test.path(), "scene", config);
    let scene = staged.scene_path();

    // The "fast" wire solver resolves against the running build:
    // FLOAT on Blender 5.x (the identifier was FAST through 4.x).
    let request = create_cube_request(scene, 0.2, &object_id("base")).expect("valid args");
    let response = run!(staged, request, "create base");
    create_result(&response).expect("typed create result");
    let request = create_cube_request(scene, 0.3, &object_id("other")).expect("valid args");
    let response = run!(staged, request, "create operand");
    create_result(&response).expect("typed create result");

    let request = boolean_request(
        BooleanOperation::Union,
        scene,
        &object_id("base"),
        &[object_id("other")],
        Some(BooleanSolver::Fast),
    )
    .expect("valid args");
    let response = run!(staged, request, "fast union");
    let unioned = boolean_result(&response).expect("typed boolean result");
    assert!(
        matches!(unioned.modifier.solver.as_str(), "FLOAT" | "FAST"),
        "the fast wire solver must resolve to the build's float solver, got {:?}",
        unioned.modifier.solver
    );
    assert_eq!(unioned.modifier.boolean_operation, "UNION");
    assert!(unioned.saved);

    // A disjoint INTERSECT is legitimate empty geometry, not a failure:
    // the accepted revision is saved with an empty target mesh.
    let request = create_cube_request(scene, 0.1, &object_id("far")).expect("valid args");
    let response = run!(staged, request, "create disjoint cube");
    create_result(&response).expect("typed create result");
    let far_transform = Transform::try_new(
        Vector3::try_new(1.0, 0.0, 0.0).expect("finite vector"),
        [0.0; 3],
        1.0,
    )
    .expect("valid transform");
    let request =
        transform_request(scene, &object_id("far"), &far_transform).expect("valid transform");
    run!(staged, request, "position disjoint cube");
    let request = boolean_request(
        BooleanOperation::Intersect,
        scene,
        &object_id("far"),
        &[object_id("base")],
        None,
    )
    .expect("valid args");
    let response = run!(staged, request, "disjoint intersect");
    let intersected = boolean_result(&response).expect("typed boolean result");
    assert_eq!(intersected.topology.vertices_after, 0);
    assert_eq!(intersected.topology.faces_after, 0);
    assert!(intersected.saved);
}

#[test]
fn real_blender_hard_surface_invalid_inputs_unchanged_revision() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("invalid");
    let config = BlenderConfig::new().with_executable(&executable);
    let staged = StagedScene::new(test.path(), "scene", config);
    let scene = staged.scene_path();

    let request = create_cube_request(scene, 0.2, &object_id("solid")).expect("valid args");
    let response = run!(staged, request, "create solid");
    create_result(&response).expect("typed create result");
    let revision = staged
        .accepted_revision_hash()
        .expect("hash the staged scene")
        .expect("the scene file exists");

    // Boolean with an unknown operand id.
    let request = boolean_request(
        BooleanOperation::Difference,
        scene,
        &object_id("solid"),
        &[object_id("ghost")],
        None,
    )
    .expect("builder args are valid; the scene state makes it invalid");
    let error = staged
        .run(&request)
        .expect_err("an unknown operand must be rejected");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    assert!(
        error.to_string().contains("ghost"),
        "error must name the id: {error}"
    );
    assert_revision_unchanged(&staged, &revision, "rejected boolean");

    // Bevel with an unknown object id.
    let request = bevel_request(
        scene,
        &object_id("ghost"),
        0.01,
        2,
        BevelLimitMethod::Angle,
        None,
    )
    .expect("builder args are valid");
    let error = staged
        .run(&request)
        .expect_err("an unknown bevel target must be rejected");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    assert!(error.to_string().contains("ghost"));
    assert_revision_unchanged(&staged, &revision, "rejected bevel");

    // Array with an unknown object id.
    let offset = Vector3::try_new(0.1, 0.0, 0.0).expect("finite vector");
    let request =
        array_request(scene, &object_id("ghost"), 2, offset).expect("builder args are valid");
    let error = staged
        .run(&request)
        .expect_err("an unknown array target must be rejected");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    assert!(error.to_string().contains("ghost"));
    assert_revision_unchanged(&staged, &revision, "rejected array");

    // Apply-modifiers with an unknown object id.
    let request =
        apply_modifiers_request(scene, &object_id("ghost")).expect("builder args are valid");
    let error = staged
        .run(&request)
        .expect_err("an unknown apply-modifiers target must be rejected");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    assert!(error.to_string().contains("ghost"));
    assert_revision_unchanged(&staged, &revision, "rejected apply_modifiers");
}

fn assert_revision_unchanged(staged: &StagedScene, revision: &str, context: &str) {
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged"),
        revision,
        "a rejected {context} must not touch the accepted revision"
    );
}

#[test]
fn real_blender_bevel_and_apply_modifiers() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("bevel");
    let config = BlenderConfig::new().with_executable(&executable);
    let staged = StagedScene::new(test.path(), "scene", config);
    let scene = staged.scene_path();

    let request = create_cube_request(scene, 0.2, &object_id("block")).expect("valid args");
    let response = run!(staged, request, "create block");
    let created = create_result(&response).expect("typed create result");
    let bounds_before = [
        created.dimensions_m[0],
        created.dimensions_m[1],
        created.dimensions_m[2],
    ];

    // Bevel every edge (all 90-degree cube edges exceed the default
    // 30-degree angle limit): topology grows, the object's id survives,
    // and the outer bounds are unchanged (the bevel cuts inward).
    let request = bevel_request(
        scene,
        &object_id("block"),
        0.01,
        2,
        BevelLimitMethod::Angle,
        None,
    )
    .expect("valid args");
    let response = run!(staged, request, "bevel block");
    let beveled = bevel_result(&response).expect("typed bevel result");
    assert_eq!(beveled.operation, "mesh.bevel");
    assert_eq!(beveled.object_id, "block");
    assert_eq!(beveled.modifier.r#type, "BEVEL");
    assert_close(beveled.modifier.width_m, 0.01, "bevel width_m");
    assert_eq!(beveled.modifier.segments, 2);
    assert_eq!(beveled.modifier.limit_method, "angle");
    assert_close(
        beveled.modifier.angle_radians,
        std::f64::consts::FRAC_PI_6,
        "default bevel angle limit",
    );
    assert!(
        beveled.topology.vertices_after > 8,
        "a beveled cube has more than 8 vertices: {:?}",
        beveled.topology
    );
    assert!(beveled.topology.faces_after > 6);
    assert!(beveled.saved);

    let request = inspect_request(scene, &object_id("block")).expect("valid inspect args");
    let response = run!(staged, request, "inspect beveled block");
    let inspected = inspect_result(&response).expect("typed inspect result");
    assert_vector_close(
        inspected
            .measurements
            .dimensions_m()
            .expect("finite bounds"),
        bounds_before,
        "beveled block dimensions_m",
    );
    assert_closed_solid(&inspected.measurements, "after bevel");

    // The dedicated operations bake their modifiers, so the object's
    // stack is empty: apply_modifiers is a successful no-op that keeps
    // the topology identical.
    let before = inspected.measurements;
    let request = apply_modifiers_request(scene, &object_id("block")).expect("valid args");
    let response = run!(staged, request, "apply modifiers");
    let applied = apply_modifiers_result(&response).expect("typed apply-modifiers result");
    assert_eq!(applied.operation, "object.apply_modifiers");
    assert!(
        applied.applied.is_empty(),
        "the bridge bakes its modifiers; the stack must be empty: {:?}",
        applied.applied
    );
    assert_eq!(
        (before.vertex_count, before.edge_count, before.face_count),
        (
            applied.topology.vertices_after as usize,
            applied.topology.edges_after as usize,
            applied.topology.faces_after as usize
        ),
        "a no-op application must not change the topology"
    );
    assert!(applied.saved);
}
