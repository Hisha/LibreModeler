//! LM-008 real-Blender acceptance tests (DESIGN.md 8.2: bridge tests must
//! exercise the actual Blender runtime, not a simulation).
//!
//! Acceptance criteria covered here:
//!
//! - known closed, open and invalid mesh fixtures are created through the
//!   bridge (`mesh.create_cube`, `mesh.create_fixture`) and measured with
//!   `mesh.inspect`;
//! - dimension tests use explicit units (meters) and the declared test
//!   tolerance ([`TOLERANCE`]); a dimensions spec without them is
//!   rejected at plan validation;
//! - required inconclusive checks prevent automatic acceptance: the
//!   invalid (NaN) fixture fails/blocks the promotion gate while the
//!   closed and open fixtures promote;
//! - the applicability-gated manifold check skips open meshes with a
//!   recorded reason (skips never block); the self-intersection check is
//!   the declared capability gap and is always skipped;
//! - inspect is read-only: the accepted revision hash is unchanged.
//!
//! Like the LM-006/LM-007 real tests, these skip loudly when no Blender
//! executable is available; a skip counts as *not run* for assignment
//! evidence purposes.

use std::time::Instant;

use libremodeler_backends::{
    BlenderConfig, FixtureKind, PromotionOutcome, StagedScene, create_cube_request,
    create_fixture_request, create_fixture_result, create_result, inspect_request, inspect_result,
};
use libremodeler_core::checks::{
    CheckKind, CheckPlan, CheckSpec, CheckStatus, GeometryMeasurements, MeasurementOutcome,
    evaluate_plan,
};
use libremodeler_core::id::ObjectId;

/// Declared test tolerance (same contract as the LM-007 real tests):
/// Blender reports geometry derived from float32 meshes, so world-space
/// bounds and extents are compared within 1e-6 metres.
const TOLERANCE: f64 = 1e-6;

/// A uniquely named temporary directory removed on drop.
struct TestDir(std::path::PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lm008-real-{}-{tag}", std::process::id()));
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
                "LM-008 SKIP: no Blender executable available on this machine \
                 ({error}); the real-Blender geometry check tests did NOT run."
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

/// Runs one `mesh.inspect` job and returns the typed measurements.
fn inspect_measurements(staged: &StagedScene, id: &str) -> GeometryMeasurements {
    let request = inspect_request(staged.scene_path(), &object_id(id)).expect("valid inspect args");
    let response = staged.run(&request).expect("inspect job");
    let result = inspect_result(&response).expect("typed inspect result");
    assert_eq!(result.operation, "mesh.inspect");
    assert_eq!(result.object_id, id);
    assert!(!result.saved, "inspect is read-only and must never save");
    result.measurements
}

/// A plan with explicit dimension units (meters) and the declared
/// tolerance — the acceptance criterion "dimension tests use explicit
/// units and tolerances".
fn plan_with_dimensions(expected: [f64; 3]) -> CheckPlan {
    CheckPlan::try_new(vec![
        CheckSpec::simple(CheckKind::Bounds, true),
        CheckSpec::try_new(CheckKind::Dimensions, true, Some(expected), Some(TOLERANCE))
            .expect("dimensions spec carries explicit units and tolerance"),
        CheckSpec::simple(CheckKind::FiniteCoordinates, true),
        CheckSpec::simple(CheckKind::Manifold, true),
        CheckSpec::simple(CheckKind::SelfIntersection, true),
    ])
    .expect("valid check plan")
}

#[test]
fn real_blender_geometry_checks_and_promotion_gate() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("checks");
    let config = BlenderConfig::new().with_executable(&executable);
    let mut staged = StagedScene::new(test.path(), "scene", config);

    let started = Instant::now();

    // Dimension checks must declare explicit units and tolerance: a
    // spec missing either is rejected before evaluation.
    assert!(
        CheckSpec::try_new(CheckKind::Dimensions, true, None, Some(TOLERANCE)).is_err(),
        "dimensions check without expected extents must be rejected"
    );
    assert!(
        CheckSpec::try_new(CheckKind::Dimensions, true, Some([1.0; 3]), None).is_err(),
        "dimensions check without tolerance must be rejected"
    );

    // -- 1. Known closed fixture: the cube primitive ------------------------
    let request =
        create_cube_request(staged.scene_path(), 1.0, &object_id("cube-1")).expect("valid cube");
    let response = staged.run(&request).expect("create_cube job");
    let created = create_result(&response).expect("typed create result");
    assert_eq!(created.object_id, "cube-1");
    assert!(created.saved);
    let cube_revision = staged
        .accepted_revision_hash()
        .expect("hash")
        .expect("the scene file exists");

    let cube = inspect_measurements(&staged, "cube-1");
    assert_eq!(
        (cube.vertex_count, cube.edge_count, cube.face_count),
        (8, 12, 6),
        "a unit cube has 8 vertices, 12 edges, 6 faces"
    );
    assert_eq!(cube.nonfinite_coordinate_count, 0);
    assert_eq!(cube.boundary_edge_count, 0);
    assert_eq!(cube.nonmanifold_edge_count, 0);
    assert_eq!(cube.loose_edge_count, 0);
    assert_eq!(cube.connected_component_count, 1);
    assert!(cube.is_closed(), "the cube bounds a closed volume");
    let (min, max) = (
        cube.bounds_min_m.expect("bounds"),
        cube.bounds_max_m.expect("bounds"),
    );
    assert_vector_close(min, [-0.5, -0.5, -0.5], "cube bounds_min_m");
    assert_vector_close(max, [0.5, 0.5, 0.5], "cube bounds_max_m");
    assert_vector_close(
        cube.dimensions_m().expect("dimensions"),
        [1.0, 1.0, 1.0],
        "cube extents",
    );

    let cube_report = evaluate_plan(
        &plan_with_dimensions([1.0, 1.0, 1.0]),
        &object_id("cube-1"),
        &MeasurementOutcome::Measured(cube.clone()),
    );
    assert_eq!(
        cube_report
            .result(CheckKind::Bounds)
            .expect("bounds")
            .status,
        CheckStatus::Pass
    );
    let dimensions = cube_report
        .result(CheckKind::Dimensions)
        .expect("dimensions");
    assert_eq!(dimensions.status, CheckStatus::Pass);
    assert_eq!(dimensions.tolerance_m, Some(TOLERANCE));
    assert_eq!(
        cube_report
            .result(CheckKind::FiniteCoordinates)
            .expect("finite")
            .status,
        CheckStatus::Pass
    );
    assert_eq!(
        cube_report
            .result(CheckKind::Manifold)
            .expect("manifold")
            .status,
        CheckStatus::Pass,
        "a closed cube is a closed 2-manifold"
    );
    let self_intersection = cube_report
        .result(CheckKind::SelfIntersection)
        .expect("self-intersection");
    assert_eq!(self_intersection.status, CheckStatus::Skipped);
    assert!(
        self_intersection
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("capability gap")),
        "the skip must name the declared capability gap"
    );
    assert!(cube_report.topology.is_some());

    // The closed fixture passes its required checks: promote.
    let outcome = staged.promote(&cube_report).expect("promotion decision");
    let PromotionOutcome::Promoted { revision_hash } = &outcome else {
        panic!("the closed fixture must promote: {outcome:?}");
    };
    assert_eq!(revision_hash, &cube_revision);
    assert_eq!(staged.promoted_revision(), Some(cube_revision.as_str()));
    // Inspect is read-only: the accepted revision is unchanged.
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged"),
        cube_revision,
        "inspect must not modify the accepted revision"
    );

    // -- 2. Known open fixture: a single quad -------------------------------
    let request = create_fixture_request(
        staged.scene_path(),
        FixtureKind::OpenPlane,
        2.0,
        &object_id("plane-1"),
    )
    .expect("valid fixture args");
    let response = staged.run(&request).expect("create_fixture job");
    let fixture = create_fixture_result(&response).expect("typed fixture result");
    assert_eq!(fixture.operation, "mesh.create_fixture");
    assert_eq!(fixture.kind, "open_plane");
    assert_eq!(fixture.object_id, "plane-1");
    assert_eq!(fixture.vertex_count, 4);
    assert!(fixture.saved);
    let plane_revision = staged
        .accepted_revision_hash()
        .expect("hash")
        .expect("the scene file exists");
    assert_ne!(plane_revision, cube_revision, "a new revision was saved");

    let plane = inspect_measurements(&staged, "plane-1");
    assert_eq!(
        (plane.vertex_count, plane.edge_count, plane.face_count),
        (4, 4, 1),
        "a single quad has 4 vertices, 4 edges, 1 face"
    );
    assert_eq!(
        plane.boundary_edge_count, 4,
        "the quad has an open boundary"
    );
    assert_eq!(plane.nonfinite_coordinate_count, 0);
    assert!(!plane.is_closed());
    let (min, max) = (
        plane.bounds_min_m.expect("bounds"),
        plane.bounds_max_m.expect("bounds"),
    );
    assert_vector_close(min, [-1.0, -1.0, 0.0], "plane bounds_min_m");
    assert_vector_close(max, [1.0, 1.0, 0.0], "plane bounds_max_m");
    assert_vector_close(
        plane.dimensions_m().expect("dimensions"),
        [2.0, 2.0, 0.0],
        "plane extents",
    );

    let plane_report = evaluate_plan(
        &plan_with_dimensions([2.0, 2.0, 0.0]),
        &object_id("plane-1"),
        &MeasurementOutcome::Measured(plane.clone()),
    );
    assert_eq!(
        plane_report
            .result(CheckKind::Bounds)
            .expect("bounds")
            .status,
        CheckStatus::Pass
    );
    assert_eq!(
        plane_report
            .result(CheckKind::Dimensions)
            .expect("dimensions")
            .status,
        CheckStatus::Pass
    );
    assert_eq!(
        plane_report
            .result(CheckKind::FiniteCoordinates)
            .expect("finite")
            .status,
        CheckStatus::Pass
    );
    // Applicability gate: the manifold check does not apply to an open
    // surface — skipped with a recorded reason, never silently passed.
    let manifold = plane_report.result(CheckKind::Manifold).expect("manifold");
    assert_eq!(manifold.status, CheckStatus::Skipped);
    assert!(
        manifold
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("open")),
        "the skip reason must record that the mesh is open"
    );
    // A skipped required check does not block: open meshes remain
    // acceptable, so the open fixture promotes.
    let outcome = staged.promote(&plane_report).expect("promotion decision");
    assert!(
        matches!(outcome, PromotionOutcome::Promoted { .. }),
        "an open mesh with skipped manifold must promote: {outcome:?}"
    );
    assert_eq!(
        staged.promoted_revision(),
        Some(plane_revision.as_str()),
        "promotion advances to the open fixture's revision"
    );

    // -- 3. Known invalid fixture: a cube with one NaN coordinate -----------
    let request = create_fixture_request(
        staged.scene_path(),
        FixtureKind::NonfiniteCube,
        1.0,
        &object_id("nan-1"),
    )
    .expect("valid fixture args");
    let response = staged.run(&request).expect("create_fixture job");
    let fixture = create_fixture_result(&response).expect("typed fixture result");
    assert_eq!(fixture.kind, "nonfinite_cube");
    assert_eq!(fixture.vertex_count, 8);
    assert!(fixture.saved);

    let invalid = inspect_measurements(&staged, "nan-1");
    // JSON cannot carry NaN: the wire form reports null bounds and the
    // count documents the defect.
    assert!(invalid.bounds_min_m.is_none());
    assert!(invalid.bounds_max_m.is_none());
    assert_eq!(invalid.nonfinite_coordinate_count, 1);
    assert_eq!(
        (invalid.vertex_count, invalid.edge_count, invalid.face_count),
        (8, 12, 6),
        "topology still classifies around the invalid coordinate"
    );

    let invalid_report = evaluate_plan(
        &plan_with_dimensions([1.0, 1.0, 1.0]),
        &object_id("nan-1"),
        &MeasurementOutcome::Measured(invalid.clone()),
    );
    assert_eq!(
        invalid_report
            .result(CheckKind::Bounds)
            .expect("bounds")
            .status,
        CheckStatus::Fail,
        "non-finite bounds are a genuine geometry defect"
    );
    assert_eq!(
        invalid_report
            .result(CheckKind::Dimensions)
            .expect("dimensions")
            .status,
        CheckStatus::Inconclusive,
        "dimensions cannot be measured without finite bounds"
    );
    assert_eq!(
        invalid_report
            .result(CheckKind::FiniteCoordinates)
            .expect("finite")
            .status,
        CheckStatus::Fail
    );
    assert_eq!(
        invalid_report
            .result(CheckKind::Manifold)
            .expect("manifold")
            .status,
        CheckStatus::Inconclusive,
        "topology measurement is unreliable for non-finite meshes"
    );
    assert_eq!(
        invalid_report
            .result(CheckKind::SelfIntersection)
            .expect("self-intersection")
            .status,
        CheckStatus::Skipped
    );

    // The promotion gate: required fails and required inconclusives
    // block acceptance (acceptance criterion: "required inconclusive
    // checks prevent automatic acceptance").
    let outcome = staged.promote(&invalid_report).expect("promotion decision");
    let PromotionOutcome::Rejected { reasons } = &outcome else {
        panic!("the invalid fixture must not promote: {outcome:?}");
    };
    // Four blocking checks: bounds (fail), dimensions (inconclusive),
    // finite coordinates (fail), manifold (inconclusive). The skipped
    // self-intersection never blocks.
    assert_eq!(reasons.len(), 4, "blocking reasons: {reasons:?}");
    for kind in [
        CheckKind::Bounds,
        CheckKind::Dimensions,
        CheckKind::FiniteCoordinates,
        CheckKind::Manifold,
    ] {
        assert!(
            reasons.iter().any(|reason| reason.contains(kind.as_str())),
            "reasons must name {}: {reasons:?}",
            kind
        );
    }
    // The failed revision is marked unusable by withholding promotion:
    // the promoted revision stays at the open fixture.
    assert_eq!(
        staged.promoted_revision(),
        Some(plane_revision.as_str()),
        "a rejected revision must not advance the promoted revision"
    );

    eprintln!(
        "LM-008 real-Blender checks finished in {:.1}s",
        started.elapsed().as_secs_f64()
    );
}
