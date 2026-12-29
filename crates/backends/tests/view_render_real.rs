//! LM-009 real-Blender acceptance tests (DESIGN.md 8.2: bridge tests must
//! exercise the actual Blender runtime, not a simulation).
//!
//! Acceptance criteria covered here:
//!
//! - a real Blender fixture (a 2 m cube staged as an accepted revision)
//!   produces every requested inspection view — the assignment's
//!   front/side/top/perspective plus the remaining core `RenderView`
//!   variants — each as a verified, normalized PNG;
//! - image dimensions (IHDR) match the request;
//! - camera metadata is recorded and matches the documented framing
//!   contract (Euler table, projection, ortho scale / distance rules);
//! - renders are associated with the accepted revision (the recorded
//!   revision hash equals the staged revision and renders never mutate
//!   it — the operation is read-only);
//! - a failed render (unreadable scene file) surfaces as a structured
//!   error and can never be reported as a successful visual inspection;
//! - the requested `gpu` device succeeds without a GPU being available
//!   (Blender falls back gracefully), so no GPU is ever required.
//!
//! Like the LM-006/LM-007/LM-008 real tests, these skip loudly when no
//! Blender executable is available; a skip counts as *not run* for
//! assignment evidence purposes.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use libremodeler_backends::{
    BlenderConfig, RenderDevice, StagedScene, VerifiedRender, create_cube_request, create_result,
};
use libremodeler_core::ErrorCategory;
use libremodeler_core::RenderView;
use libremodeler_core::id::ObjectId;

/// Declared test tolerance. Framing metadata derives from float32 mesh
/// data and Euler decompositions, so poses and distances are compared
/// within 1e-6 metres/radians.
const TOLERANCE: f64 = 1e-6;

/// Framing margin baked into the deterministic framing rule (mirrors
/// FRAMING_MARGIN in adapters/blender/lm_bridge.py). The rule is the
/// assignment's deliverable, so the real test pins it.
const FRAMING_MARGIN: f64 = 1.25;

/// Fixed sun energy used by the ephemeral render rig.
const SUN_ENERGY: f64 = 3.0;

/// Perspective lens focal length in mm (mirrors PERSPECTIVE_LENS_MM).
const LENS_MM: f64 = 50.0;

/// Fixed render samples and seed (determinism knobs, LM-009).
const SAMPLES: u32 = 64;

/// Render dimensions used by every test below: small (fast) but with an
/// aspect ratio (4:3) that exercises the width/height-dependent framing
/// terms.
const WIDTH_PX: u32 = 96;
const HEIGHT_PX: u32 = 72;

/// A uniquely named temporary directory removed on drop.
struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lm009-real-{}-{tag}", std::process::id()));
        fs::create_dir_all(&path).expect("create test directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Resolves the real Blender executable or skips the test loudly.
fn resolve_or_skip() -> Option<PathBuf> {
    match BlenderConfig::new().resolve_executable() {
        Ok(executable) => Some(executable),
        Err(error) => {
            eprintln!(
                "LM-009 SKIP: no Blender executable available on this machine \
                 ({error}); the real-Blender view render checks did NOT run."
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

/// The documented framing contract: view token -> (camera Euler XYZ,
/// world-space view direction — where the camera looks). The camera
/// looks down its local -Z axis; the Euler table was verified against
/// real Blender output during LM-009 development (all seven views match
/// to 1e-9 radians).
const VIEW_CONTRACT: [(&str, [f64; 3], [f64; 3]); 7] = [
    (
        "front",
        [std::f64::consts::FRAC_PI_2, 0.0, 0.0],
        [0.0, 1.0, 0.0],
    ),
    (
        "back",
        [std::f64::consts::FRAC_PI_2, 0.0, std::f64::consts::PI],
        [0.0, -1.0, 0.0],
    ),
    (
        "left",
        [
            std::f64::consts::FRAC_PI_2,
            0.0,
            -std::f64::consts::FRAC_PI_2,
        ],
        [1.0, 0.0, 0.0],
    ),
    (
        "right",
        [
            std::f64::consts::FRAC_PI_2,
            0.0,
            std::f64::consts::FRAC_PI_2,
        ],
        [-1.0, 0.0, 0.0],
    ),
    ("top", [0.0, 0.0, 0.0], [0.0, 0.0, -1.0]),
    ("bottom", [std::f64::consts::PI, 0.0, 0.0], [0.0, 0.0, 1.0]),
    (
        "perspective",
        [
            std::f64::consts::FRAC_PI_3,
            0.0,
            std::f64::consts::FRAC_PI_4,
        ],
        // Rz(45 deg) * Rx(60 deg) * (0, 0, -1) = (-sqrt(6)/4, sqrt(6)/4, -1/2)
        // sqrt(6)/4 = 0.6123724356957945...
        [-0.6123724356957945, 0.6123724356957945, -0.5],
    ),
];

/// IHDR width/height of a PNG on disk (bytes 16..24, big-endian).
fn png_ihdr(path: &Path) -> (u32, u32) {
    let blob = fs::read(path).expect("read png");
    assert_eq!(&blob[..8], b"\x89PNG\r\n\x1a\n", "png signature");
    let width = u32::from_be_bytes(blob[16..20].try_into().expect("4 bytes"));
    let height = u32::from_be_bytes(blob[20..24].try_into().expect("4 bytes"));
    (width, height)
}

/// Stages a scene containing one 2 m cube centred at the origin and
/// returns the staged scene plus the accepted revision hash. Per-test
/// isolation comes from the TestDir root.
fn stage_cube(test: &TestDir, executable: &Path) -> (StagedScene, String) {
    let config = BlenderConfig::new().with_executable(executable);
    let staged = StagedScene::new(test.path(), "scene", config);
    let request =
        create_cube_request(staged.scene_path(), 2.0, &object_id("cube-1")).expect("valid cube");
    let response = staged.run(&request).expect("create_cube job");
    let created = create_result(&response).expect("typed create result");
    assert!(created.saved, "create must save the accepted revision");
    let revision = staged
        .accepted_revision_hash()
        .expect("hash the staged scene")
        .expect("the scene file exists");
    (staged, revision)
}

/// Asserts the shared metadata contract of one verified render of the
/// 2 m cube: dimensions, camera pose/projection per the framing
/// contract, framing geometry, settings and read-only behaviour.
fn assert_view_contract(verified: &VerifiedRender, view: RenderView, token: &str) {
    let result = &verified.result;

    // Echo and request consistency.
    assert_eq!(result.operation, "view.render");
    assert_eq!(result.view, token, "view echo");
    assert_eq!(verified.view, view);
    assert_eq!(result.width_px, WIDTH_PX);
    assert_eq!(result.height_px, HEIGHT_PX);
    assert_eq!(result.device, "cpu");
    assert!(result.scene_loaded, "the staged revision was opened");
    assert!(!result.saved, "render is read-only");

    // Image dimensions on disk (IHDR) match the request.
    assert_eq!(png_ihdr(&verified.output_path), (WIDTH_PX, HEIGHT_PX));

    // Framing geometry of the 2 m cube at the origin.
    assert_vector_close(
        result.framing.bounds_min_m,
        [-1.0, -1.0, -1.0],
        "framing bounds_min_m",
    );
    assert_vector_close(
        result.framing.bounds_max_m,
        [1.0, 1.0, 1.0],
        "framing bounds_max_m",
    );
    assert_vector_close(result.framing.center_m, [0.0; 3], "framing center_m");
    let radius = 3.0f64.sqrt();
    assert_close(
        result.framing.bounding_radius_m,
        radius,
        "framing bounding_radius_m",
    );

    // Camera pose follows the documented framing contract.
    let (expected_euler, direction) = VIEW_CONTRACT
        .iter()
        .find(|(name, _, _)| *name == token)
        .map(|(_, euler, direction)| (*euler, *direction))
        .expect("token is in the contract table");
    assert_vector_close(
        result.camera.rotation_radians,
        expected_euler,
        "camera rotation_radians",
    );

    let distance = result.framing.camera_distance_m;
    let location: [f64; 3] = result.camera.location_m;
    let expected_location: [f64; 3] = [
        -direction[0] * distance,
        -direction[1] * distance,
        -direction[2] * distance,
    ];
    assert_vector_close(
        location,
        expected_location,
        "camera location_m = center - direction * distance",
    );
    assert!(
        distance > radius,
        "camera must sit outside the bounding sphere: {distance} <= {radius}"
    );

    // Projection-specific deterministic framing rules.
    if token == "perspective" {
        assert_eq!(result.camera.projection, "perspective");
        assert_eq!(result.camera.ortho_scale_m, None);
        assert_eq!(result.camera.lens_mm, Some(LENS_MM));
        assert_close(result.camera.sensor_width_mm, 36.0, "sensor_width_mm");
        // Exact bounding-sphere tangent cone: sensor_fit AUTO applies
        // the sensor width to the larger resolution dimension, so the
        // binding half-FOV runs along the smaller dimension.
        let larger = WIDTH_PX.max(HEIGHT_PX) as f64;
        let smaller = WIDTH_PX.min(HEIGHT_PX) as f64;
        let half_fov = (0.5 * 36.0 * (smaller / larger) / LENS_MM).atan();
        let expected_distance = radius / half_fov.sin() * FRAMING_MARGIN;
        assert_close(
            distance,
            expected_distance,
            "perspective camera_distance_m = r / sin(half_fov) * margin",
        );
    } else {
        assert_eq!(result.camera.projection, "orthographic");
        assert_eq!(result.camera.lens_mm, None);
        // The cube's extents are 2 m on every axis, so the ortho-scale
        // rule max(extent_u, extent_v * W/H) * margin is axis-independent
        // here (front/back use the x-z plane, left/right the y-z plane,
        // top/bottom the x-y plane — all 2 m x 2 m).
        let extent_u = 2.0f64;
        let extent_v = 2.0f64;
        let expected_scale =
            extent_u.max(extent_v * WIDTH_PX as f64 / HEIGHT_PX as f64) * FRAMING_MARGIN;
        assert_close(
            result.camera.ortho_scale_m.expect("ortho scale present"),
            expected_scale,
            "ortho_scale_m = max(extent_u, extent_v * W/H) * margin",
        );
        // Orthographic distance keeps the whole bounding sphere inside
        // the clip range: d = 2r + 1.
        assert_close(distance, 2.0 * radius + 1.0, "ortho camera_distance_m");
    }

    // Clip planes adapt to the scene scale and contain the object.
    assert!(
        result.camera.clip_start_m > 0.0 && result.camera.clip_start_m < distance - radius,
        "clip_start_m {0} must sit in front of the object (distance {distance})",
        result.camera.clip_start_m
    );
    assert!(
        result.camera.clip_end_m > distance + radius,
        "clip_end_m {0} must extend past the object",
        result.camera.clip_end_m
    );

    // Render settings: the deterministic CPU configuration.
    assert_eq!(result.settings.engine, "CYCLES");
    assert_eq!(result.settings.device, "CPU");
    assert_eq!(result.settings.samples, SAMPLES);
    assert_eq!(result.settings.seed, 0);
    assert!(!result.settings.denoising, "denoising off for determinism");
    assert_eq!(result.settings.resolution_x, WIDTH_PX);
    assert_eq!(result.settings.resolution_y, HEIGHT_PX);
    assert_eq!(result.settings.resolution_percentage, 100);
    assert!(result.settings.film_transparent);
    assert_eq!(result.settings.file_format, "PNG");
    assert_eq!(result.settings.color_mode, "RGBA");
    assert_eq!(result.settings.color_depth, "8");

    // Ephemeral lighting is recorded.
    assert_close(result.lighting.sun_energy, SUN_ENERGY, "sun_energy");

    // Normalization on disk: volatile timing chunks stripped, IHDR kept.
    let on_disk = fs::read(&verified.output_path).expect("read normalized png");
    for volatile in [
        b"Date".as_slice(),
        b"RenderTime",
        b"cycles.ViewLayer.render_time",
        b"cycles.ViewLayer.synchronization_time",
        b"cycles.ViewLayer.total_time",
    ] {
        assert!(
            !on_disk.windows(volatile.len()).any(|w| w == volatile),
            "volatile tEXt chunk {:#?} survived normalization",
            std::str::from_utf8(volatile).unwrap_or("?")
        );
    }
}

#[test]
fn real_blender_renders_all_inspection_views_with_metadata() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("views");
    let (staged, revision) = stage_cube(&test, &executable);
    let started = Instant::now();

    let views = [
        (RenderView::Front, "front"),
        (RenderView::Back, "back"),
        (RenderView::Left, "left"),
        (RenderView::Right, "right"),
        (RenderView::Top, "top"),
        (RenderView::Bottom, "bottom"),
        (RenderView::Perspective, "perspective"),
    ];
    let mut hashes: Vec<String> = Vec::new();
    for (view, token) in views {
        let output = test.path().join("views").join(format!("{token}.png"));
        let verified = staged
            .render_view(view, &output, WIDTH_PX, HEIGHT_PX, RenderDevice::Cpu)
            .unwrap_or_else(|error| panic!("real Blender must render '{token}': {error}"));
        assert_eq!(
            verified.result.scene_path,
            staged.scene_path().display().to_string()
        );
        assert_eq!(verified.output_path, output);
        // Revision association: the render reflects the accepted
        // revision and records its hash.
        assert_eq!(
            verified.revision_sha256, revision,
            "'{token}' render must record the accepted revision hash"
        );
        assert_view_contract(&verified, view, token);
        hashes.push(verified.image_sha256);
    }

    // Camera poses demonstrably drive the images: the front view sees
    // the strongly sun-lit -Y face, the right view the +X face, the
    // bottom view an ambient-only face. (Global uniqueness across all
    // seven views is *not* asserted: on a perfectly symmetric cube the
    // fixed single-sun rig leaves the back/left/bottom faces unlit, so
    // their ambient-only shadings coincide pixel-for-pixel. The
    // per-view camera metadata checked above is what proves the poses
    // differ.)
    let hash_of = |token: &str| {
        hashes[views
            .iter()
            .position(|(_, name)| *name == token)
            .expect("view is in the table")]
        .clone()
    };
    assert_ne!(hash_of("front"), hash_of("right"), "front vs right");
    assert_ne!(hash_of("front"), hash_of("bottom"), "front vs bottom");
    assert_ne!(hash_of("top"), hash_of("bottom"), "top vs bottom");
    assert!(
        started.elapsed().as_secs() < 600,
        "render batch exceeded the 600 s budget"
    );

    // Read-only: renders never mutated the accepted revision.
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged"),
        revision,
        "renders must not mutate the accepted revision"
    );
}

#[test]
fn real_blender_renders_are_deterministic() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("determinism");
    let (staged, revision) = stage_cube(&test, &executable);

    // Two identical front renders of the same revision.
    let first = staged
        .render_view(
            RenderView::Front,
            &test.path().join("views").join("front-a.png"),
            WIDTH_PX,
            HEIGHT_PX,
            RenderDevice::Cpu,
        )
        .expect("first render");
    let second = staged
        .render_view(
            RenderView::Front,
            &test.path().join("views").join("front-b.png"),
            WIDTH_PX,
            HEIGHT_PX,
            RenderDevice::Cpu,
        )
        .expect("second render");

    assert_eq!(first.revision_sha256, revision);
    assert_eq!(second.revision_sha256, revision);
    assert_eq!(
        first.image_sha256, second.image_sha256,
        "identical renders of one revision must normalize to one image hash"
    );
    let bytes_a = fs::read(&first.output_path).expect("read a");
    let bytes_b = fs::read(&second.output_path).expect("read b");
    assert_eq!(
        bytes_a, bytes_b,
        "normalized PNG bytes must be identical across renders"
    );
}

#[test]
fn real_blender_gpu_device_works_without_a_gpu() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("gpu");
    let (staged, _revision) = stage_cube(&test, &executable);

    // The gpu token is accepted and the render completes even when the
    // machine has no GPU compute device (Blender falls back gracefully);
    // a GPU is never required (LM-009).
    let verified = staged
        .render_view(
            RenderView::Front,
            &test.path().join("views").join("gpu.png"),
            WIDTH_PX,
            HEIGHT_PX,
            RenderDevice::Gpu,
        )
        .expect("gpu-device render must succeed without a GPU");
    assert_eq!(verified.result.device, "gpu");
    assert_eq!(png_ihdr(&verified.output_path), (WIDTH_PX, HEIGHT_PX));
    assert!(!verified.image_sha256.is_empty());
}

#[test]
fn real_blender_failed_render_cannot_pass_as_inspection() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("fail-closed");
    let (staged, _revision) = stage_cube(&test, &executable);

    // Corrupt the accepted revision file: the scene cannot be opened, so
    // the render must fail with a structured error and never produce an
    // inspection artifact.
    fs::write(staged.scene_path(), b"definitely not a blend file").expect("corrupt scene");
    let output = test.path().join("views").join("front.png");
    let error = staged
        .render_view(
            RenderView::Front,
            &output,
            WIDTH_PX,
            HEIGHT_PX,
            RenderDevice::Cpu,
        )
        .expect_err("a corrupt scene must fail the render");
    assert_eq!(
        error.category(),
        ErrorCategory::InvalidInput,
        "the bridge reports unreadable scenes as structured invalid_input: {error}"
    );
    assert!(
        error.to_string().contains("scene"),
        "the error must name the unreadable scene: {error}"
    );
    assert!(
        !output.exists(),
        "a failed render must not leave an artifact behind"
    );
}
