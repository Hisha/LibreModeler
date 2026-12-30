//! LM-020 real-Blender acceptance tests (DESIGN.md 8.2: bridge tests must
//! exercise the actual Blender runtime, not a simulation; LM-020
//! acceptance criteria).
//!
//! Acceptance criteria covered here:
//!
//! - **A1** — the documented initial UV method (`mesh.uv_unwrap`) runs on
//!   the original simple fixtures (cube primitive, `open_plane`), saves
//!   the staged scene, and a **fresh Blender process** reopening the
//!   native file finds the UV layers, loop counts and the coordinate
//!   digest persisted; unwrapping the same geometry twice reproduces the
//!   same digest (determinism), and `scene.describe` tracks the layer
//!   assignments;
//! - **A2** — a texture deliverable that requires UVs fails with a
//!   structured `invalid_input` error on a UV-less object *before any
//!   mutation* (the staged revision hash is unchanged); the default
//!   permissive policy keeps the LM-019 gap recording; after the
//!   documented unwrap the same deliverable succeeds;
//! - requirement 2 — `mesh.uv_validate` reports exactly the out-of-range
//!   loops and overlapping face pairs injected into a fixture scene by a
//!   separate Blender process, and never writes the scene.
//!
//! The known-bad UV scene is generated in-test by a small Blender script
//! (fixture generation for tests — the unwrap method itself is never
//! involved there); the test texture is a small *original* PNG produced
//! by the hand-rolled encoder below (same provenance note as LM-019).
//!
//! Like the LM-006/007/008/009/016/019 real tests, these skip loudly
//! when no Blender executable is available; a skip counts as *not run*
//! for assignment evidence purposes.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use libremodeler_backends::{
    BlenderConfig, DescribeResult, FixtureKind, MaterialAssignResult, StagedScene, UvUnwrapResult,
    UvValidateResult, create_cube_request, create_fixture_request, create_fixture_result,
    create_result, describe_request, describe_result, material_assign_request,
    material_assign_result, uv_unwrap_request, uv_unwrap_result, uv_validate_request,
    uv_validate_result,
};
use libremodeler_core::ErrorCategory;
use libremodeler_core::id::{MaterialId, ObjectId};
use libremodeler_core::material::{ColorSpace, MaterialIntent, TextureReference};
use libremodeler_core::storage::sha256_hex;
use serde_json::Value;

/// Inspector job wall-clock budget (Blender startup dominates; generous).
const INSPECTOR_TIMEOUT: Duration = Duration::from_secs(120);

/// A uniquely named temporary directory removed on drop.
struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lm020-real-{}-{tag}", std::process::id()));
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
                "LM-020 SKIP: no Blender executable available on this machine \
                 ({error}); the real-Blender UV checks did NOT run."
            );
            None
        }
    }
}

fn object_id(value: &str) -> ObjectId {
    ObjectId::new(value).expect("test ids are valid tokens")
}

fn material_id(value: &str) -> MaterialId {
    MaterialId::new(value).expect("test ids are valid tokens")
}

fn assert_close(actual: f64, expected: f64, what: &str) {
    // Exact coordinates here: the injected fixture UVs and the
    // digest recipe use the same float bits end to end.
    assert!(
        (actual - expected).abs() <= 1e-12,
        "{what}: expected {expected}, got {actual}"
    );
}

// ---------------------------------------------------------------------------
// Hand-rolled PNG encoder (original test texture)
// ---------------------------------------------------------------------------

/// Standard PNG CRC-32 (reflected polynomial 0xEDB88320), bitwise.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// zlib Adler-32 checksum of the uncompressed stream (RFC 1950: the
/// modulus is 65521 — the largest prime below 2^16, not 65536).
fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

/// Appends one PNG chunk (length, type, data, CRC over type+data).
fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Writes a minimal 8-bit RGB, non-interlaced PNG: signature, IHDR, one
/// IDAT holding a zlib stream of *stored* (uncompressed) deflate blocks —
/// a tiny test texture needs no compression — and IEND.
fn write_png_rgb(path: &Path, width: u32, height: u32, pixels: &[[u8; 3]]) {
    assert_eq!(
        pixels.len(),
        usize::try_from(width * height).expect("size fits")
    );

    // Raw scanlines: one 0x00 filter byte per row, then RGB triples.
    let mut raw = Vec::new();
    for row in pixels.chunks(width as usize) {
        raw.push(0u8);
        for pixel in row {
            raw.extend_from_slice(pixel);
        }
    }

    // zlib stream: 0x78 0x01 header (deflate, 32K window, check digits
    // valid), stored blocks of at most 65535 bytes, Adler-32 trailer.
    let mut idat = vec![0x78u8, 0x01];
    let mut offset = 0;
    while offset < raw.len() {
        let end = (offset + 65_535).min(raw.len());
        let block = &raw[offset..end];
        // Block header: BFINAL in bit 0, BTYPE=00 (stored) in bits 1-2.
        idat.push(u8::from(end >= raw.len()));
        let len = u16::try_from(block.len()).expect("block fits u16");
        idat.extend_from_slice(&len.to_le_bytes());
        idat.extend_from_slice(&(!len).to_le_bytes());
        idat.extend_from_slice(block);
        offset = end;
    }
    idat.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(2); // color type: RGB
    ihdr.push(0); // compression: deflate
    ihdr.push(0); // filter: adaptive
    ihdr.push(0); // interlace: none
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &idat);
    push_chunk(&mut png, b"IEND", &[]);
    fs::write(path, &png).expect("write test png");
}

/// Texture dimensions used by every test (small, fast, deterministic).
const TEXTURE_PX: u32 = 8;

/// Writes one original test texture under `<root>/textures/` and returns
/// its path plus the albedo checksum (recorded in the reference so the
/// resolver verifies content integrity end to end).
fn write_test_texture(root: &Path) -> (PathBuf, String) {
    let dir = root.join("textures");
    fs::create_dir_all(&dir).expect("create texture dir");
    let albedo = dir.join("albedo.png");
    let pixel = [220u8, 80, 40];
    let pixels = vec![pixel; usize::try_from(TEXTURE_PX * TEXTURE_PX).expect("fits")];
    write_png_rgb(&albedo, TEXTURE_PX, TEXTURE_PX, &pixels);
    let checksum = sha256_hex(&fs::read(&albedo).expect("read albedo"));
    (albedo, checksum)
}

// ---------------------------------------------------------------------------
// Scene staging and operation helpers
// ---------------------------------------------------------------------------

/// Stages a scene containing one 2 m cube (UV-mapped primitive) and
/// returns the staged scene plus the accepted revision hash.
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

/// Stages a scene containing one `open_plane` fixture (built with
/// `from_pydata`, no UV layer) and returns the staged scene plus the
/// accepted revision hash.
fn stage_plane(test: &TestDir, executable: &Path) -> (StagedScene, String) {
    let config = BlenderConfig::new().with_executable(executable);
    let staged = StagedScene::new(test.path(), "scene", config);
    let request = create_fixture_request(
        staged.scene_path(),
        FixtureKind::OpenPlane,
        1.0,
        &object_id("plane-1"),
    )
    .expect("valid fixture request");
    let response = staged.run(&request).expect("create_fixture job");
    let created = create_fixture_result(&response).expect("typed fixture result");
    assert_eq!(created.object_id, "plane-1");
    assert!(created.saved, "the fixture saved the staged scene");
    let revision = staged
        .accepted_revision_hash()
        .expect("hash the staged scene")
        .expect("the scene file exists");
    (staged, revision)
}

/// Runs, parses and checks the echo of one `mesh.uv_unwrap`.
fn unwrap(staged: &StagedScene, object: &str) -> UvUnwrapResult {
    let request =
        uv_unwrap_request(staged.scene_path(), &object_id(object)).expect("valid request");
    let response = staged.run(&request).expect("uv_unwrap job");
    let result = uv_unwrap_result(&response).expect("typed unwrap result");
    assert_eq!(result.operation, "mesh.uv_unwrap");
    assert_eq!(result.object_id, object);
    assert_eq!(
        result.scene_path,
        staged.scene_path().display().to_string(),
        "the result echoes the staged scene"
    );
    result
}

/// Runs, parses and checks the echo of one `mesh.uv_validate`.
fn validate(staged: &StagedScene, object: &str) -> UvValidateResult {
    let request =
        uv_validate_request(staged.scene_path(), &object_id(object)).expect("valid request");
    let response = staged.run(&request).expect("uv_validate job");
    let result = uv_validate_result(&response).expect("typed validate result");
    assert_eq!(result.operation, "mesh.uv_validate");
    assert_eq!(result.object_id, object);
    assert!(!result.saved, "validate is read-only");
    result
}

/// Runs one `scene.describe` through the typed API.
fn describe(staged: &StagedScene) -> DescribeResult {
    let request = describe_request(staged.scene_path()).expect("valid request");
    let response = staged.run(&request).expect("scene.describe job");
    describe_result(&response).expect("typed describe result")
}

/// Builds, runs and parses one `material.assign` through the typed API,
/// asserting the echo and identity fields. `project_root` is where the
/// intent's project-relative texture references resolve.
fn assign(
    staged: &StagedScene,
    project_root: &Path,
    object: &str,
    material: &str,
    intent: &MaterialIntent,
    require_uvs: bool,
) -> MaterialAssignResult {
    let request = material_assign_request(
        staged.scene_path(),
        project_root,
        &object_id(object),
        &material_id(material),
        intent,
        require_uvs,
    )
    .expect("intent with resolvable images builds");
    let response = staged.run(&request).expect("material.assign job");
    let result = material_assign_result(&response).expect("typed material result");
    assert_eq!(result.operation, "material.assign");
    assert_eq!(result.object_id, object);
    assert_eq!(result.material_id, material);
    assert_eq!(
        result.require_uvs, require_uvs,
        "the caller policy is echoed back"
    );
    assert!(result.saved, "a successful assignment saves the revision");
    result
}

// ---------------------------------------------------------------------------
// Blender subprocess runners (bounded, kill-and-reap)
// ---------------------------------------------------------------------------

/// Runs one Blender subprocess with the same safety flags as the
/// launcher, an optional scene file as positional argument (loaded
/// before the script runs), and the script itself. A hung child is
/// killed and reaped, never left behind.
fn run_blender_script(
    executable: &Path,
    test: &TestDir,
    script_name: &str,
    script: &str,
    scene_arg: Option<&Path>,
    envs: &[(&str, OsString)],
) {
    let script_path = test.path().join(script_name);
    fs::write(&script_path, script).expect("write blender script");
    let log_path = test.path().join(format!("{script_name}.log"));

    let log = fs::File::create(&log_path).expect("create script log");
    let mut command = Command::new(executable);
    command
        .arg("--background")
        .arg("--disable-autoexec")
        .arg("--factory-startup")
        .arg("--python-exit-code")
        .arg("1");
    if let Some(scene) = scene_arg {
        command.arg(scene);
    }
    command.arg("--python").arg(&script_path);
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .expect("spawn blender script");

    // Bounded wait: same kill-and-reap pattern as the launcher's
    // wait_with_deadline.
    let deadline = Instant::now() + INSPECTOR_TIMEOUT;
    loop {
        match child.try_wait().expect("wait for blender script") {
            Some(status) => {
                assert!(
                    status.success(),
                    "blender script failed (status {status}); see {}",
                    log_path.display()
                );
                return;
            }
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "blender script timed out after {}s; see {}",
                    INSPECTOR_TIMEOUT.as_secs(),
                    log_path.display()
                );
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Runs a fresh Blender process that reopens the saved native file and
/// dumps the tracked object's persisted UV state as JSON (the
/// acceptance criterion's *reopen* step: a new process, the on-disk
/// file, nothing carried over from the unwrap job). The digest is
/// recomputed from the persisted coordinates with the bridge's exact
/// recipe, proving both persistence and determinism.
///
/// Returns the parsed report:
///
/// ```text
/// { "objects": [ { name, uv_layers, active_uv_layer, loop_count,
///                  coordinates_sha256 } ] }
/// ```
fn inspect_saved_uv(executable: &Path, test: &TestDir, scene_path: &Path, object: &str) -> Value {
    let report_path = test.path().join("inspect-uv-report.json");
    let _ = fs::remove_file(&report_path);
    run_blender_script(
        executable,
        test,
        "inspect_uv.py",
        r#"
import bpy, hashlib, json, os

object_id = os.environ["LM_UV_REAL_OBJECT"]
report_path = os.environ["LM_UV_REAL_REPORT"]

report = {"objects": []}
for obj in bpy.data.objects:
    if obj.get("lm_object_id") == object_id and obj.type == "MESH":
        layers = sorted(layer.name for layer in obj.data.uv_layers)
        active = obj.data.uv_layers.active
        entry = {
            "name": obj.name,
            "uv_layers": layers,
            "active_uv_layer": active.name if active is not None else None,
            "loop_count": 0,
            "coordinates_sha256": None,
        }
        if active is not None:
            coords = [[float(item.uv[0]), float(item.uv[1])] for item in active.data]
            entry["loop_count"] = len(coords)
            # Same digest recipe as the bridge's collect_uv_data:
            # SHA-256 over the repr() of the coordinate list.
            entry["coordinates_sha256"] = hashlib.sha256(
                repr(coords).encode("utf-8")).hexdigest()
        report["objects"].append(entry)

with open(report_path, "w", encoding="utf-8") as handle:
    json.dump(report, handle)
"#,
        Some(scene_path),
        &[
            ("LM_UV_REAL_OBJECT", OsString::from(object)),
            ("LM_UV_REAL_REPORT", report_path.clone().into_os_string()),
        ],
    );
    serde_json::from_str(&fs::read_to_string(&report_path).expect("read inspector report"))
        .expect("inspector report is valid JSON")
}

/// Runs a fresh Blender process that writes a scene with a *known-bad*
/// UV set (injected directly, the unwrap method never involved): two
/// adjacent quads; face 0 covers the full unit square, face 1 is shifted
/// by (+0.5, +0.5) so its bounding box overlaps face 0's by exactly
/// 0.25 and three of its loops lie outside [0, 1] (two at u = 1.5, one
/// at v = 1.5). The object carries the stable `lm_object_id` the bridge
/// tracks.
fn write_bad_uv_scene(executable: &Path, test: &TestDir, scene_path: &Path) {
    run_blender_script(
        executable,
        test,
        "write_bad_uv.py",
        r#"
import bmesh, bpy, os

scene_path = os.environ["LM_UV_REAL_SCENE"]

# Start from the factory startup file with every object removed: an
# empty scene with exactly the fixture mesh.
for obj in list(bpy.data.objects):
    bpy.data.objects.remove(obj, do_unlink=True)

mesh = bpy.data.meshes.new("bad-plane")
bm = bmesh.new()
verts = [bm.verts.new((x, y, 0.0)) for (x, y) in
         [(0.0, 0.0), (1.0, 0.0), (2.0, 0.0),
          (0.0, 1.0), (1.0, 1.0), (2.0, 1.0)]]
bm.faces.new([verts[0], verts[1], verts[4], verts[3]])
bm.faces.new([verts[1], verts[2], verts[5], verts[4]])
bm.to_mesh(mesh)
bm.free()

obj = bpy.data.objects.new("bad-plane", mesh)
obj["lm_object_id"] = "plane-1"
bpy.context.scene.collection.objects.link(obj)

# Known-bad UV set, injected directly (mesh.polygons preserves the
# bmesh creation order, the same order the bridge validates in):
# - face 0 covers the full unit square;
# - face 1 is shifted by (+0.5, +0.5): its bounding box overlaps face
#   0's by exactly 0.25 and three of its loops lie outside [0, 1]
#   (two at u = 1.5, one at v = 1.5).
layer = mesh.uv_layers.new(name="UVMap")
for polygon, uvs in zip(mesh.polygons,
                        [[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
                         [(0.5, 0.5), (1.5, 0.5), (1.5, 1.5), (0.5, 1.5)]]):
    for loop_index, uv in zip(polygon.loop_indices, uvs):
        layer.data[loop_index].uv = uv

bpy.ops.wm.save_as_mainfile(filepath=scene_path)
"#,
        None,
        &[(
            "LM_UV_REAL_SCENE",
            scene_path.to_path_buf().into_os_string(),
        )],
    );
}

fn as_array<'a>(value: &'a Value, what: &str) -> &'a [Value] {
    value
        .as_array()
        .unwrap_or_else(|| panic!("{what}: expected a JSON array"))
}

/// Reads a JSON array of strings.
fn json_string_array(value: &Value, what: &str) -> Vec<String> {
    as_array(value, what)
        .iter()
        .map(|item| {
            item.as_str()
                .unwrap_or_else(|| panic!("{what}: expected a JSON string"))
                .to_owned()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// A1: the documented initial method on the original simple fixtures
// ---------------------------------------------------------------------------

/// LM020-A1 (cube): the documented unwrap runs on the cube primitive,
/// validates clean, saves; a second unwrap of the same geometry
/// reproduces the coordinate digest (determinism); a fresh Blender
/// process reopening the native file finds the layer, the loop count
/// and the same digest persisted.
#[test]
fn real_blender_uv_unwrap_cube_persists_and_is_deterministic() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("unwrap-cube");
    let (staged, revision) = stage_cube(&test, &executable);

    // The cube primitive ships with a UV layer; validate is read-only
    // and leaves the revision untouched.
    let before = validate(&staged, "cube-1");
    assert!(before.has_uv_layer, "the cube primitive carries a UV map");
    assert!(!before.saved, "mesh.uv_validate never saves");
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged scene exists"),
        revision,
        "validate is read-only on disk"
    );

    // The documented initial unwrap: clean on the simple fixture.
    let first = unwrap(&staged, "cube-1");
    assert!(first.saved, "a successful unwrap saves the revision");
    assert_eq!(first.uv_layers, vec!["UVMap".to_owned()]);
    assert_eq!(first.active_uv_layer.as_deref(), Some("UVMap"));
    assert_eq!(first.loop_count, 24, "6 cube faces x 4 loops");
    let digest = first
        .coordinates_sha256
        .clone()
        .expect("digest with an active layer");
    let summary = &first.validation;
    assert_eq!(
        summary.in_range,
        Some(true),
        "smart-project packs into [0,1]"
    );
    assert_eq!(summary.out_of_range_loops, 0);
    assert_eq!(
        summary.overlapping_face_pairs, 0,
        "cube islands do not overlap: {:?}",
        summary.overlap_examples
    );
    assert!(summary.bounds.is_some());

    // Determinism: a second unwrap of the same geometry reproduces the
    // same digest (the method is a contract, not per-call randomness).
    let second = unwrap(&staged, "cube-1");
    assert_eq!(
        second.coordinates_sha256.as_deref(),
        Some(digest.as_str()),
        "the same geometry unwrapped twice reproduces the digest"
    );

    // Reopen in a fresh Blender process: layers, loop count and the
    // coordinate digest persist; the inspector recomputes the digest
    // from the persisted coordinates with the bridge's recipe.
    let report = inspect_saved_uv(&executable, &test, staged.scene_path(), "cube-1");
    let objects = as_array(&report["objects"], "objects");
    assert_eq!(objects.len(), 1, "one tracked object");
    let obj = &objects[0];
    assert_eq!(
        json_string_array(&obj["uv_layers"], "uv_layers"),
        vec!["UVMap".to_owned()],
        "the layer assignment survives the save/reopen round trip"
    );
    assert_eq!(
        obj["active_uv_layer"].as_str(),
        Some("UVMap"),
        "the active layer survives"
    );
    assert_eq!(obj["loop_count"].as_u64(), Some(24));
    assert_eq!(
        obj["coordinates_sha256"].as_str(),
        Some(digest.as_str()),
        "the persisted coordinates reproduce the unwrap digest"
    );
}

/// LM020-A1 (plane + tracking): the `open_plane` fixture carries no UV
/// layer; validate reports that state read-only; the documented unwrap
/// *creates* the layer; `scene.describe` tracks the assignment before
/// and after; a fresh Blender process finds the created layer and the
/// same coordinate digest.
#[test]
fn real_blender_uv_unwrap_plane_creates_layer_and_describe_tracks_it() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("unwrap-plane");
    let (staged, _revision) = stage_plane(&test, &executable);

    // Missing UVs are reported, not guessed: no layer, no active layer,
    // no coordinates, null summaries.
    let before = validate(&staged, "plane-1");
    assert!(
        !before.has_uv_layer,
        "the from_pydata fixture has no UV layer"
    );
    assert!(before.uv_layers.is_empty());
    assert_eq!(before.active_uv_layer, None);
    assert_eq!(before.loop_count, 0);
    assert_eq!(before.coordinates_sha256, None);
    assert_eq!(before.validation.in_range, None);
    assert_eq!(before.validation.bounds, None);
    assert!(!before.saved);

    // Tracking surface: scene.describe reports the empty assignment.
    let described = describe(&staged);
    assert_eq!(described.object_count, 1);
    assert!(
        described.objects[0].uv_layers.is_empty(),
        "no UV layers before the unwrap"
    );

    // The documented method creates the layer on the UV-less mesh.
    let result = unwrap(&staged, "plane-1");
    assert!(result.saved);
    assert_eq!(result.uv_layers, vec!["UVMap".to_owned()]);
    assert_eq!(result.active_uv_layer.as_deref(), Some("UVMap"));
    assert_eq!(result.loop_count, 4, "one quad: 4 loops");
    let digest = result
        .coordinates_sha256
        .clone()
        .expect("digest with an active layer");
    assert_eq!(result.validation.in_range, Some(true));
    assert_eq!(result.validation.out_of_range_loops, 0);
    assert_eq!(result.validation.overlapping_face_pairs, 0);

    // Tracking surface: scene.describe now reports the created layer.
    let described = describe(&staged);
    assert_eq!(
        described.objects[0].uv_layers,
        vec!["UVMap".to_owned()],
        "scene.describe tracks the UV layer assignment"
    );

    // Reopen: the created layer and its coordinates persist.
    let report = inspect_saved_uv(&executable, &test, staged.scene_path(), "plane-1");
    let objects = as_array(&report["objects"], "objects");
    assert_eq!(objects.len(), 1);
    let obj = &objects[0];
    assert_eq!(
        json_string_array(&obj["uv_layers"], "uv_layers"),
        vec!["UVMap".to_owned()]
    );
    assert_eq!(obj["active_uv_layer"].as_str(), Some("UVMap"));
    assert_eq!(obj["loop_count"].as_u64(), Some(4));
    assert_eq!(obj["coordinates_sha256"].as_str(), Some(digest.as_str()));
}

// ---------------------------------------------------------------------------
// A2: missing UVs fail when a texture deliverable requires them
// ---------------------------------------------------------------------------

/// LM020-A2: with `require_uvs: true`, a texture deliverable on a UV-less
/// object fails with a structured `invalid_input` error *before any
/// mutation* (the staged revision hash is unchanged). The default
/// permissive policy keeps the LM-019 gap recording. After the documented
/// unwrap, the same deliverable succeeds with no gap.
#[test]
fn real_blender_require_uvs_fails_until_uvs_exist() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("require-uvs");
    let (staged, revision) = stage_plane(&test, &executable);

    let (_albedo, checksum) = write_test_texture(test.path());
    let intent = MaterialIntent::try_new([0.9, 0.9, 0.9, 1.0], 0.5, 0.0)
        .expect("valid intent")
        .with_base_color_image(
            TextureReference::try_new("textures/albedo.png", ColorSpace::Srgb, Some(checksum))
                .expect("valid reference"),
        );

    // The builder accepts the intent (the image resolves); the failure is
    // the bridge's UV-availability policy.
    let request = material_assign_request(
        staged.scene_path(),
        test.path(),
        &object_id("plane-1"),
        &material_id("sheet"),
        &intent,
        true,
    )
    .expect("resolvable intent builds");
    let error = staged
        .run(&request)
        .expect_err("a texture deliverable requires UV coordinates");
    assert_eq!(
        error.category(),
        ErrorCategory::InvalidInput,
        "structured client error: {error}"
    );
    let message = error.to_string();
    assert!(
        message.contains("require_uvs") && message.contains("no UV map"),
        "the error names the policy and the missing layer: {message}"
    );

    // The rejection happened before any mutation: the staged revision is
    // byte-identical.
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged scene exists"),
        revision,
        "rejected requests never touch the accepted revision"
    );

    // Default policy (require_uvs omitted/false): LM-019 permissive —
    // the material is assigned and linked, the gap is recorded.
    let assigned = assign(&staged, test.path(), "plane-1", "sheet", &intent, false);
    assert!(!assigned.has_uv_map);
    assert_eq!(assigned.images.len(), 1, "the texture is still linked");
    assert_eq!(
        assigned.unsupported_features.len(),
        1,
        "exactly one recorded gap: {:?}",
        assigned.unsupported_features
    );
    assert!(
        assigned.unsupported_features[0].contains("no UV map"),
        "the gap names the missing UV coordinates: {:?}",
        assigned.unsupported_features
    );

    // After the documented unwrap, the same deliverable succeeds.
    unwrap(&staged, "plane-1");
    let assigned = assign(&staged, test.path(), "plane-1", "sheet", &intent, true);
    assert!(
        assigned.has_uv_map,
        "the object now carries the generated UV layer"
    );
    assert!(
        assigned.unsupported_features.is_empty(),
        "no gap once UVs exist: {:?}",
        assigned.unsupported_features
    );
}

// ---------------------------------------------------------------------------
// Requirement 2: the validator reports injected defects exactly
// ---------------------------------------------------------------------------

/// `mesh.uv_validate` reports exactly the defects injected into a
/// fixture scene by a separate Blender process: three out-of-range loops
/// (two at u = 1.5, one at v = 1.5), one overlapping face pair
/// (intersection area 0.25), the correct bounds — and it never writes
/// the scene.
#[test]
fn real_blender_uv_validate_reports_injected_defects() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("validate-bad");
    let config = BlenderConfig::new().with_executable(&executable);
    let staged = StagedScene::new(test.path(), "scene", config);

    let bad_scene = test.path().join("bad-uv.blend");
    write_bad_uv_scene(&executable, &test, &bad_scene);
    let before = sha256_hex(&fs::read(&bad_scene).expect("read bad-uv scene"));

    // The request points at the injected scene (the bridge is the
    // operation authority for whatever scene file it loads).
    let request = uv_validate_request(&bad_scene, &object_id("plane-1")).expect("valid request");
    let response = staged.run(&request).expect("uv_validate job");
    let result = uv_validate_result(&response).expect("typed validate result");

    assert!(result.has_uv_layer);
    assert_eq!(result.uv_layers, vec!["UVMap".to_owned()]);
    assert_eq!(result.active_uv_layer.as_deref(), Some("UVMap"));
    assert_eq!(result.loop_count, 8, "two quads x 4 loops");
    assert!(result.coordinates_sha256.is_some());

    let summary = &result.validation;
    assert_eq!(summary.in_range, Some(false), "the fixture is out of range");
    assert_eq!(
        summary.out_of_range_loops, 3,
        "exactly the three injected loops (two at u = 1.5, one at v = 1.5)"
    );
    assert_eq!(
        summary.overlapping_face_pairs, 1,
        "exactly the injected face pair overlaps"
    );
    assert_eq!(summary.overlap_examples.len(), 1);
    assert_eq!(summary.overlap_examples[0].face_a, 0);
    assert_eq!(summary.overlap_examples[0].face_b, 1);
    assert_close(
        summary.overlap_examples[0].area,
        0.25,
        "the [0.5, 1] x [0.5, 1] intersection area",
    );
    let bounds = summary.bounds.clone().expect("bounds of the active layer");
    assert_close(bounds.u_min, 0.0, "u_min");
    assert_close(bounds.u_max, 1.5, "u_max");
    assert_close(bounds.v_min, 0.0, "v_min");
    assert_close(bounds.v_max, 1.5, "v_max");

    // Read-only on disk: validate never writes the scene file.
    assert!(!result.saved);
    assert_eq!(
        sha256_hex(&fs::read(&bad_scene).expect("read bad-uv scene after validate")),
        before,
        "validate is read-only on disk"
    );
}
