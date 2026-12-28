//! LM-007 real-Blender acceptance tests (DESIGN.md 8.2: bridge tests must
//! exercise the actual Blender runtime, not a simulation).
//!
//! Acceptance criteria covered here:
//!
//! - real Blender tests create a dimensioned cylinder and transformed
//!   objects, save and reopen;
//! - object IDs, transforms and dimensions are verified within the
//!   declared test tolerance ([`TOLERANCE`]);
//! - invalid operations leave the accepted revision hash unchanged.
//!
//! Like the LM-006 real tests, these skip loudly when no Blender
//! executable is available; a skip counts as *not run* for assignment
//! evidence purposes.

use std::time::Instant;

use libremodeler_backends::{
    BlenderConfig, BridgeRequest, DescribeResult, ObjectRecord, StagedScene, create_cube_request,
    create_cylinder_request, create_result, describe_request, describe_result, join_request,
    join_result, set_parent_request, set_parent_result, transform_request, transform_result,
};
use libremodeler_core::ErrorCategory;
use libremodeler_core::id::ObjectId;
use libremodeler_core::units::{Transform, Vector3};

/// Declared test tolerance. Blender reports geometry derived from
/// float32 meshes and quaternion decompositions, so dimensions,
/// translations and rotations are compared within 1e-6 metres/radians.
const TOLERANCE: f64 = 1e-6;

/// A uniquely named temporary directory removed on drop.
struct TestDir(std::path::PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lm007-real-{}-{tag}", std::process::id()));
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
                "LM-007 SKIP: no Blender executable available on this machine \
                 ({error}); the real-Blender mesh operation checks did NOT run."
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

/// Finds one described object record by stable id or panics.
fn record<'a>(described: &'a DescribeResult, id: &str) -> &'a ObjectRecord {
    described
        .objects
        .iter()
        .find(|object| object.object_id.as_deref() == Some(id))
        .unwrap_or_else(|| panic!("object '{id}' missing from the describe result"))
}

#[test]
fn real_blender_mesh_operations_lifecycle() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("lifecycle");
    let config = BlenderConfig::new().with_executable(&executable);
    let staged = StagedScene::new(test.path(), "scene", config);

    let started = Instant::now();

    // 1. Create a dimensioned cylinder: radius 0.5 m, height 2.0 m,
    //    32 segments. The reported dimensions must be [1, 1, 2] m.
    let request = create_cylinder_request(staged.scene_path(), 0.5, 2.0, 32, &object_id("cyl-1"))
        .expect("valid cylinder args");
    let response = staged.run(&request).expect("create_cylinder job");
    let created = create_result(&response).expect("typed create result");
    assert_eq!(created.operation, "mesh.create_cylinder");
    assert_eq!(created.object_id, "cyl-1");
    assert_vector_close(
        created.dimensions_m,
        [1.0, 1.0, 2.0],
        "cylinder dimensions_m",
    );
    assert!(
        created.saved,
        "a successful create saves the accepted revision"
    );
    let revision_1 = staged
        .accepted_revision_hash()
        .expect("hash the staged scene")
        .expect("the scene file exists");

    // 2. Transform the cylinder: translate 1/2/3 m, rotate 90 degrees
    //    about Y, uniform scale 2.
    let transform = Transform::try_new(
        Vector3::try_new(1.0, 2.0, 3.0).expect("finite vector"),
        [0.0, std::f64::consts::FRAC_PI_2, 0.0],
        2.0,
    )
    .expect("valid transform");
    let request = transform_request(staged.scene_path(), &object_id("cyl-1"), &transform)
        .expect("valid transform args");
    let response = staged.run(&request).expect("transform job");
    let applied = transform_result(&response).expect("typed transform result");
    assert_eq!(applied.object_id, "cyl-1");
    assert!(applied.saved);
    let revision_2 = staged
        .accepted_revision_hash()
        .expect("hash the staged scene")
        .expect("the scene file exists");
    assert_ne!(
        revision_1, revision_2,
        "a successful transform must produce a new accepted revision"
    );

    // 3. Reopen and verify identity and persisted transform. Every job is
    //    a fresh Blender process, so this describe reopens the saved file.
    let request = describe_request(staged.scene_path()).expect("valid describe args");
    let response = staged.run(&request).expect("describe job");
    let described = describe_result(&response).expect("typed describe result");
    assert!(
        described.scene_loaded,
        "describe must reopen the staged file"
    );
    assert!(!described.saved, "describe must not write the revision");
    assert_eq!(described.object_count, 1);
    let cylinder = record(&described, "cyl-1");
    assert_vector_close(
        cylinder.transform.translation_m,
        [1.0, 2.0, 3.0],
        "cylinder translation_m",
    );
    assert_vector_close(
        cylinder.transform.rotation_radians,
        [0.0, std::f64::consts::FRAC_PI_2, 0.0],
        "cylinder rotation_radians",
    );
    assert_close(cylinder.transform.scale, 2.0, "cylinder scale");
    // Object.dimensions is the local bounding box times scale, so the
    // 1x1x2 m cylinder at scale 2 reports [2, 2, 4] m.
    assert_vector_close(
        cylinder.dimensions_m,
        [2.0, 2.0, 4.0],
        "cylinder dimensions_m after transform",
    );
    assert_eq!(cylinder.vertex_count, 64);
    // describe is read-only: the accepted revision hash is unchanged.
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged"),
        revision_2,
        "describe must not modify the accepted revision"
    );

    // 4. Composition: two cubes, one transformed away from the origin,
    //    parented with the child's world transform preserved, then joined
    //    into the parent.
    for id in ["cube-a", "cube-b"] {
        let request =
            create_cube_request(staged.scene_path(), 1.0, &object_id(id)).expect("valid cube args");
        let response = staged.run(&request).expect("create_cube job");
        let created = create_result(&response).expect("typed create result");
        assert_vector_close(
            created.dimensions_m,
            [1.0, 1.0, 1.0],
            &format!("{id} dimensions_m"),
        );
    }
    let cube_transform = Transform::try_new(
        Vector3::try_new(3.0, 0.0, 0.0).expect("finite vector"),
        [0.0; 3],
        1.0,
    )
    .expect("valid transform");
    let request = transform_request(staged.scene_path(), &object_id("cube-b"), &cube_transform)
        .expect("valid transform args");
    staged.run(&request).expect("transform cube-b job");

    let request = set_parent_request(
        staged.scene_path(),
        &object_id("cube-b"),
        &object_id("cube-a"),
        true,
    )
    .expect("valid parent args");
    let response = staged.run(&request).expect("set_parent job");
    let parented = set_parent_result(&response).expect("typed parent result");
    assert_eq!(
        (parented.child_id.as_str(), parented.parent_id.as_str()),
        ("cube-b", "cube-a")
    );
    assert!(parented.keep_world_transform);
    assert!(parented.saved);

    let request = describe_request(staged.scene_path()).expect("valid describe args");
    let response = staged.run(&request).expect("describe job");
    let described = describe_result(&response).expect("typed describe result");
    let child = record(&described, "cube-b");
    assert_eq!(
        child.parent_id.as_deref(),
        Some("cube-a"),
        "the parent relationship must survive save and reopen"
    );
    // keep-world parenting preserved cube-b's world translation.
    assert_vector_close(
        child.transform.translation_m,
        [3.0, 0.0, 0.0],
        "cube-b world translation after parenting",
    );

    let sources = vec![object_id("cube-b")];
    let request =
        join_request(staged.scene_path(), &object_id("cube-a"), &sources).expect("valid join args");
    let response = staged.run(&request).expect("join job");
    let joined = join_result(&response).expect("typed join result");
    assert_eq!(joined.target_id, "cube-a");
    assert_eq!(joined.joined_ids, vec!["cube-b".to_string()]);
    assert_eq!(
        joined.vertex_count, 16,
        "two 8-vertex cubes joined into one mesh"
    );
    assert!(joined.saved);

    let request = describe_request(staged.scene_path()).expect("valid describe args");
    let response = staged.run(&request).expect("describe job");
    let described = describe_result(&response).expect("typed describe result");
    assert_eq!(
        described.object_count, 2,
        "cube-b must be gone after the join"
    );
    assert_eq!(record(&described, "cube-a").vertex_count, 16);
    assert!(
        described
            .objects
            .iter()
            .all(|object| object.object_id.as_deref() != Some("cube-b")),
        "the joined source object must no longer exist"
    );

    // 5. Invalid operations leave the accepted revision unchanged.
    let revision = staged
        .accepted_revision_hash()
        .expect("hash")
        .expect("staged");

    // Duplicate object id: the builder args are valid, the scene state is
    // not; the bridge rejects it naming the affected id.
    let request = create_cylinder_request(staged.scene_path(), 0.5, 2.0, 32, &object_id("cyl-1"))
        .expect("builder args are valid; the scene state makes it invalid");
    let error = staged
        .run(&request)
        .expect_err("a duplicate object_id must be rejected");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    assert!(
        error.to_string().contains("cyl-1"),
        "the error must name the affected id: {error}"
    );
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged"),
        revision,
        "a rejected create must not touch the accepted revision"
    );

    // Unknown object id.
    let request = transform_request(
        staged.scene_path(),
        &object_id("ghost"),
        &Transform::IDENTITY,
    )
    .expect("builder args are valid");
    let error = staged
        .run(&request)
        .expect_err("an unknown object_id must be rejected");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    assert!(
        error.to_string().contains("ghost"),
        "the error must name the affected id: {error}"
    );
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged"),
        revision,
        "a rejected transform must not touch the accepted revision"
    );

    // Join with an unknown source id.
    let sources = vec![object_id("ghost")];
    let request = join_request(staged.scene_path(), &object_id("cube-a"), &sources)
        .expect("builder args are valid");
    let error = staged
        .run(&request)
        .expect_err("an unknown join source must be rejected");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    assert!(
        error.to_string().contains("ghost"),
        "the error must name the affected id: {error}"
    );
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged"),
        revision,
        "a rejected join must not touch the accepted revision"
    );

    // Unknown payload field: rejected per the versioned schema
    // (schemas/blender-bridge-v1.schema.json mirrors the bridge's
    // additionalProperties: false payload definitions).
    let request = BridgeRequest::new(
        "mesh.create_cube",
        Some(serde_json::json!({
            "scene_path": staged.scene_path().to_string_lossy(),
            "size_m": 1.0,
            "object_id": "cube-x",
            "surprise": true,
        })),
    );
    let error = staged
        .run(&request)
        .expect_err("an unknown payload field must be rejected");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    assert!(
        error.to_string().contains("surprise"),
        "the error must name the unknown field: {error}"
    );
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged"),
        revision,
        "a rejected request must not touch the accepted revision"
    );

    eprintln!(
        "LM-007 REAL: full mesh lifecycle (create/transform/describe/parent/join \
         plus 3 rejected operations) completed in {:.1}s against {}",
        started.elapsed().as_secs_f64(),
        executable.display(),
    );
}
