//! LM-019 real-Blender acceptance tests (DESIGN.md 8.2: bridge tests must
//! exercise the actual Blender runtime, not a simulation; LM-019
//! acceptance criteria).
//!
//! Acceptance criteria covered here:
//!
//! - a material intent is assigned to a real staged cube and the native
//!   file is reopened by a fresh Blender process: the material datablock,
//!   the Principled BSDF values and the image color spaces survive the
//!   round trip; reassigning the same material id evolves the datablock
//!   in place without geometry revisions;
//! - unsupported features are recorded, not hidden: base-color alpha
//!   below 1 is reported (transparency not realized) and the material is
//!   realized opaque;
//! - a texture assigned to a UV-less object (the `open_plane` fixture)
//!   records the missing-UV gap while the material is still assigned;
//! - missing textures surface as structured errors both at the request
//!   builder (every missing file enumerated) and at the bridge
//!   (defense-in-depth re-validation), and rejected requests never touch
//!   the staged revision;
//! - invalid ranges and color-space metadata violations are rejected with
//!   structured `invalid_input` errors;
//! - a material inspection fixture renders through the documented
//!   deterministic pipeline with its settings recorded (engine, device,
//!   samples, seed, resolution, PNG format) and associated with the
//!   post-assignment revision hash.
//!
//! Test textures are small *original* PNGs generated in-test by the
//! hand-rolled encoder below (automatic texture creation is deferred by
//! the LM-019 scope boundary; provenance: this file).
//!
//! Like the LM-006/007/008/009/016 real tests, these skip loudly when no
//! Blender executable is available; a skip counts as *not run* for
//! assignment evidence purposes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use libremodeler_backends::{
    BlenderConfig, BridgeRequest, FixtureKind, MaterialAssignResult, RenderDevice, StagedScene,
    create_cube_request, create_fixture_request, create_fixture_result, create_result,
    material_assign_request, material_assign_result,
};
use libremodeler_core::ErrorCategory;
use libremodeler_core::RenderView;
use libremodeler_core::id::{MaterialId, ObjectId};
use libremodeler_core::material::{ColorSpace, MaterialIntent, TextureReference};
use libremodeler_core::storage::sha256_hex;
use serde_json::{Value, json};

/// Declared test tolerance. Intent constants travel as f64 and are
/// stored in Blender's float32 shader sockets, so read-back values are
/// compared within 1e-6.
const TOLERANCE: f64 = 1e-6;

/// Fixed render samples and seed of the deterministic inspection
/// pipeline (mirrors LM-009; recorded by the render result).
const SAMPLES: u32 = 64;

/// Material inspection render dimensions (small but 4:3, LM-009 pattern).
const WIDTH_PX: u32 = 96;
const HEIGHT_PX: u32 = 72;

/// Inspector job wall-clock budget (Blender startup dominates; generous).
const INSPECTOR_TIMEOUT: Duration = Duration::from_secs(120);

/// A uniquely named temporary directory removed on drop.
struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lm019-real-{}-{tag}", std::process::id()));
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
                "LM-019 SKIP: no Blender executable available on this machine \
                 ({error}); the real-Blender material checks did NOT run."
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
    assert!(
        (actual - expected).abs() <= TOLERANCE,
        "{what}: expected {expected}, got {actual} (tolerance {TOLERANCE})"
    );
}

fn assert_vector_close(actual: &[f64], expected: [f64; 4], what: &str) {
    assert_eq!(actual.len(), expected.len(), "{what}: component count");
    for (index, (got, want)) in actual.iter().zip(expected).enumerate() {
        assert_close(*got, want, &format!("{what}[{index}]"));
    }
}

// ---------------------------------------------------------------------------
// Hand-rolled PNG encoder (original test textures)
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
/// tiny test textures need no compression — and IEND.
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

/// IHDR width/height of a PNG on disk (bytes 16..24, big-endian).
fn png_ihdr(path: &Path) -> (u32, u32) {
    let blob = fs::read(path).expect("read png");
    assert_eq!(&blob[..8], b"\x89PNG\r\n\x1a\n", "png signature");
    let width = u32::from_be_bytes(blob[16..20].try_into().expect("4 bytes"));
    let height = u32::from_be_bytes(blob[20..24].try_into().expect("4 bytes"));
    (width, height)
}

/// Texture dimensions used by every test (small, fast, deterministic).
const TEXTURE_PX: u32 = 8;

/// Writes the two original test textures under `<root>/textures/` and
/// returns their paths plus the albedo checksum (recorded in the
/// reference so the resolver verifies content integrity end to end).
fn write_test_textures(root: &Path) -> (PathBuf, PathBuf, String) {
    let dir = root.join("textures");
    fs::create_dir_all(&dir).expect("create texture dir");
    let albedo = dir.join("albedo.png");
    let normal = dir.join("normal.png");

    let albedo_pixel = [220u8, 80, 40];
    let albedo_pixels = vec![albedo_pixel; usize::try_from(TEXTURE_PX * TEXTURE_PX).expect("fits")];
    write_png_rgb(&albedo, TEXTURE_PX, TEXTURE_PX, &albedo_pixels);

    let normal_pixel = [128u8, 128, 255]; // flat tangent-space normal
    let normal_pixels = vec![normal_pixel; usize::try_from(TEXTURE_PX * TEXTURE_PX).expect("fits")];
    write_png_rgb(&normal, TEXTURE_PX, TEXTURE_PX, &normal_pixels);

    let checksum = sha256_hex(&fs::read(&albedo).expect("read albedo"));
    (albedo, normal, checksum)
}

// ---------------------------------------------------------------------------
// Scene staging and assignment helpers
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
    assert_eq!(result.scene_path, staged.scene_path().display().to_string());
    assert_eq!(result.object_id, object);
    assert_eq!(result.material_id, material);
    assert_eq!(
        result.require_uvs, require_uvs,
        "the caller policy is echoed back"
    );
    assert!(result.saved, "a successful assignment saves the revision");
    result
}

/// Runs a fresh Blender process that reopens the saved native file and
/// dumps the tracked material's persisted state as JSON (the
/// acceptance criterion's *reopen* step: a new process, the on-disk
/// file, nothing carried over from the assigning job).
///
/// Returns the parsed report:
///
/// ```text
/// { "materials": [ { name, principled, textures, links } ],
///   "images":    [ { name, users, color_space, size } ],
///   "objects":   [ { name, type, uv_layers, material_slots } ] }
/// ```
fn inspect_saved_material(
    executable: &Path,
    test: &TestDir,
    scene_path: &Path,
    object: &str,
    material: &str,
) -> Value {
    let script_path = test.path().join("inspect_material.py");
    fs::write(
        &script_path,
        r#"
import bpy, json, os

material_id = os.environ["LM_MAT_REAL_MATERIAL"]
object_id = os.environ["LM_MAT_REAL_OBJECT"]
report_path = os.environ["LM_MAT_REAL_REPORT"]

report = {"materials": [], "images": [], "objects": []}

for mat in bpy.data.materials:
    if mat.get("lm_material_id") != material_id:
        continue
    tree = mat.node_tree
    entry = {"name": mat.name, "principled": None, "textures": [], "links": []}
    if tree is not None:
        for node in tree.nodes:
            if node.bl_idname == "ShaderNodeBsdfPrincipled":
                entry["principled"] = {
                    "base_color": list(node.inputs["Base Color"].default_value),
                    "roughness": float(node.inputs["Roughness"].default_value),
                    "metallic": float(node.inputs["Metallic"].default_value),
                    "alpha": float(node.inputs["Alpha"].default_value),
                }
            elif node.bl_idname == "ShaderNodeTexImage":
                image = node.image
                entry["textures"].append({
                    "image_name": image.name if image else None,
                    "color_space": image.colorspace_settings.name if image else None,
                    "size": list(image.size) if image else None,
                })
        entry["links"] = [
            {
                "from_node": link.from_node.bl_idname,
                "from_socket": link.from_socket.name,
                "to_node": link.to_node.bl_idname,
                "to_socket": link.to_socket.name,
            }
            for link in tree.links
        ]
    report["materials"].append(entry)

for image in bpy.data.images:
    if image.get("lm_material_id") == material_id:
        report["images"].append({
            "name": image.name,
            "users": int(image.users),
            "color_space": image.colorspace_settings.name,
            "size": list(image.size),
        })

for obj in bpy.data.objects:
    if obj.get("lm_object_id") == object_id:
        report["objects"].append({
            "name": obj.name,
            "type": obj.type,
            "uv_layers": len(obj.data.uv_layers),
            "material_slots": [
                slot.name if slot else None for slot in obj.data.materials
            ],
        })

with open(report_path, "w", encoding="utf-8") as handle:
    json.dump(report, handle)
"#,
    )
    .expect("write inspector script");

    let report_path = test.path().join("inspect-report.json");
    let _ = fs::remove_file(&report_path);
    let log_path = test.path().join("inspect.log");

    // Same safety flags as the launcher; the scene is loaded first
    // (positional argument order), then the inspector script runs.
    let log = fs::File::create(&log_path).expect("create inspector log");
    let mut child = Command::new(executable)
        .arg("--background")
        .arg("--disable-autoexec")
        .arg("--factory-startup")
        .arg("--python-exit-code")
        .arg("1")
        .arg(scene_path)
        .arg("--python")
        .arg(&script_path)
        .env("LM_MAT_REAL_MATERIAL", material)
        .env("LM_MAT_REAL_OBJECT", object)
        .env("LM_MAT_REAL_REPORT", &report_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .expect("spawn blender inspector");

    // Bounded wait: a hung inspector is killed, never left behind.
    let deadline = Instant::now() + INSPECTOR_TIMEOUT;
    loop {
        match child.try_wait().expect("wait for inspector") {
            Some(status) => {
                assert!(
                    status.success(),
                    "inspector failed (status {status}); see {}",
                    log_path.display()
                );
                break;
            }
            None if Instant::now() >= deadline => {
                // Same kill-and-reap pattern as the launcher's
                // wait_with_deadline: never leave the child behind.
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "inspector timed out after {}s; see {}",
                    INSPECTOR_TIMEOUT.as_secs(),
                    log_path.display()
                );
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    serde_json::from_str(&fs::read_to_string(&report_path).expect("read inspector report"))
        .expect("inspector report is valid JSON")
}

fn as_array<'a>(value: &'a Value, what: &str) -> &'a [Value] {
    value
        .as_array()
        .unwrap_or_else(|| panic!("{what}: expected a JSON array"))
}

fn as_str<'a>(value: &'a Value, what: &str) -> &'a str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{what}: expected a JSON string"))
}

/// Reads a JSON array of numbers into an f64 vector (each item asserted).
fn json_vector(value: &Value, what: &str) -> Vec<f64> {
    as_array(value, what)
        .iter()
        .map(|item| {
            item.as_f64()
                .unwrap_or_else(|| panic!("{what}: expected a JSON number, got {item}"))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Acceptance tests
// ---------------------------------------------------------------------------

/// LM019-R3a / A1: assign a material (constants + images with explicit
/// color spaces), save, reopen the native file in a fresh Blender
/// process and verify the realized graph survives; a reassignment with
/// the same material id evolves the datablock in place (material
/// revisions independent of base geometry).
#[test]
fn real_blender_material_assign_persists_and_reopens() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("assign-reopen");
    let (staged, _revision) = stage_cube(&test, &executable);
    let (_albedo, _normal, albedo_checksum) = write_test_textures(test.path());

    let intent_v1 = MaterialIntent::try_new([0.8, 0.2, 0.1, 1.0], 0.4, 0.0)
        .expect("valid intent")
        .with_base_color_image(
            TextureReference::try_new(
                "textures/albedo.png",
                ColorSpace::Srgb,
                Some(albedo_checksum.clone()),
            )
            .expect("valid reference"),
        )
        .with_normal_image(
            TextureReference::try_new("textures/normal.png", ColorSpace::NonColor, None)
                .expect("valid reference"),
        );

    let assigned = assign(
        &staged,
        test.path(),
        "cube-1",
        "painted-steel",
        &intent_v1,
        false,
    );
    assert!(assigned.scene_loaded, "the staged scene was opened");
    assert!(assigned.has_uv_map, "cube primitives carry a UV map");
    assert!(
        assigned.unsupported_features.is_empty(),
        "a fully supported intent records no gaps: {:?}",
        assigned.unsupported_features
    );
    assert_eq!(assigned.images.len(), 2, "both images realized");

    let find_image = |role: &str| {
        assigned
            .images
            .iter()
            .find(|image| image.role == role)
            .unwrap_or_else(|| panic!("image role '{role}' realized"))
    };
    let base = find_image("base_color");
    assert_eq!(base.color_space, "sRGB", "sRGB color space realized");
    assert_eq!(
        (base.width_px, base.height_px),
        (TEXTURE_PX, TEXTURE_PX),
        "decoded dimensions recorded"
    );
    assert!(base.path.ends_with("textures/albedo.png"));
    let normal = find_image("normal");
    assert_eq!(
        normal.color_space, "Non-Color",
        "Non-Color color space realized"
    );
    assert!(normal.path.ends_with("textures/normal.png"));

    // Material revisions evolve without geometry revisions: reassign the
    // same material id with different constants; the datablock is reused
    // (the fresh job reopens the saved file and finds it by id).
    let intent_v2 = MaterialIntent::try_new([0.1, 0.7, 0.3, 1.0], 0.9, 1.0)
        .expect("valid intent")
        .with_base_color_image(
            TextureReference::try_new(
                "textures/albedo.png",
                ColorSpace::Srgb,
                Some(albedo_checksum.clone()),
            )
            .expect("valid reference"),
        )
        .with_normal_image(
            TextureReference::try_new("textures/normal.png", ColorSpace::NonColor, None)
                .expect("valid reference"),
        );
    let reassigned = assign(
        &staged,
        test.path(),
        "cube-1",
        "painted-steel",
        &intent_v2,
        false,
    );
    assert_eq!(
        reassigned.material_name, assigned.material_name,
        "reassignment reuses the tracked datablock in place"
    );

    // Reopen the native file: a fresh Blender process reads only what
    // the second job saved.
    let report = inspect_saved_material(
        &executable,
        &test,
        staged.scene_path(),
        "cube-1",
        "painted-steel",
    );

    let materials = as_array(&report["materials"], "materials");
    assert_eq!(materials.len(), 1, "exactly one datablock per material id");
    let mat = &materials[0];
    assert_eq!(
        as_str(&mat["name"], "material name"),
        reassigned.material_name
    );

    // The realized constants are the *second* intent's values: the
    // reassignment updated the datablock in place.
    let principled = &mat["principled"];
    assert!(!principled.is_null(), "a Principled BSDF was realized");
    assert_vector_close(
        &json_vector(&principled["base_color"], "base_color"),
        [0.1, 0.7, 0.3, 1.0],
        "persisted base color",
    );
    assert_close(
        principled["roughness"].as_f64().expect("roughness"),
        0.9,
        "persisted roughness",
    );
    assert_close(
        principled["metallic"].as_f64().expect("metallic"),
        1.0,
        "persisted metallic",
    );

    // Image color spaces and decoded sizes survive the native round trip.
    let textures = as_array(&mat["textures"], "textures");
    assert_eq!(textures.len(), 2, "both image textures persisted");
    let srgb = textures
        .iter()
        .find(|t| as_str(&t["color_space"], "texture color space") == "sRGB")
        .expect("sRGB texture persisted");
    let size = as_array(&srgb["size"], "srgb size");
    assert_eq!(size.len(), 2);
    // Blender reports image sizes as floats; the decoded dimensions
    // must match the encoded texture.
    assert_close(
        size[0].as_f64().expect("width"),
        f64::from(TEXTURE_PX),
        "srgb width",
    );
    assert_close(
        size[1].as_f64().expect("height"),
        f64::from(TEXTURE_PX),
        "srgb height",
    );
    assert!(
        textures
            .iter()
            .any(|t| as_str(&t["color_space"], "texture color space") == "Non-Color"),
        "Non-Color texture persisted"
    );

    // Link structure: base color texture -> Base Color; normal texture
    // -> Normal Map node -> Principled Normal (tangent-space chain).
    let links = as_array(&mat["links"], "links");
    assert!(
        links.iter().any(|link| {
            link["from_node"] == "ShaderNodeTexImage"
                && link["to_node"] == "ShaderNodeBsdfPrincipled"
                && link["to_socket"] == "Base Color"
        }),
        "base color texture drives Base Color: {links:?}"
    );
    assert!(
        links.iter().any(|link| {
            link["from_node"] == "ShaderNodeTexImage"
                && link["to_node"] == "ShaderNodeNormalMap"
                && link["to_socket"] == "Color"
        }),
        "normal texture drives the Normal Map node: {links:?}"
    );
    assert!(
        links.iter().any(|link| {
            link["from_node"] == "ShaderNodeNormalMap"
                && link["to_node"] == "ShaderNodeBsdfPrincipled"
                && link["to_socket"] == "Normal"
        }),
        "Normal Map node drives Principled Normal: {links:?}"
    );

    // No orphaned image datablocks: reassignment cleaned up the previous
    // generation, and every tagged image has a user.
    let images = as_array(&report["images"], "tagged images");
    assert_eq!(images.len(), 2, "exactly one datablock per realized image");
    for image in images {
        assert!(
            image["users"].as_u64().expect("users") >= 1,
            "no orphaned tagged image: {image}"
        );
    }

    // The assignment itself survived: the object carries the material.
    let objects = as_array(&report["objects"], "objects");
    assert_eq!(objects.len(), 1, "one tracked object");
    let obj = &objects[0];
    assert_eq!(as_str(&obj["type"], "object type"), "MESH");
    assert!(
        obj["uv_layers"].as_u64().expect("uv_layers") >= 1,
        "the cube primitive still carries its UV map"
    );
    let slots = as_array(&obj["material_slots"], "material slots");
    assert_eq!(slots.len(), 1, "exactly one material slot, no duplicates");
    assert_eq!(as_str(&slots[0], "material slot"), reassigned.material_name);
}

/// LM019-R3b: unsupported features are recorded, not dropped silently —
/// base-color alpha below 1 is reported and the material is realized
/// opaque (blend settings are not changed).
#[test]
fn real_blender_alpha_below_one_is_recorded_not_hidden() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("alpha");
    let (staged, _revision) = stage_cube(&test, &executable);

    let intent = MaterialIntent::try_new([0.2, 0.4, 0.8, 0.5], 0.5, 0.0)
        .expect("alpha below 1 is legal intent");
    let assigned = assign(&staged, test.path(), "cube-1", "ghost", &intent, false);
    assert!(assigned.has_uv_map);
    assert_eq!(assigned.images.len(), 0, "no images in this intent");
    assert_eq!(
        assigned.unsupported_features.len(),
        1,
        "exactly one recorded gap: {:?}",
        assigned.unsupported_features
    );
    let gap = &assigned.unsupported_features[0];
    assert!(
        gap.contains("transparency not realized") && gap.contains("0.500000"),
        "the gap names the feature and the requested alpha: {gap}"
    );

    // Reopen: the material exists and is realized opaque — the Alpha
    // socket keeps 1.0 despite the requested 0.5.
    let report = inspect_saved_material(&executable, &test, staged.scene_path(), "cube-1", "ghost");
    let materials = as_array(&report["materials"], "materials");
    assert_eq!(materials.len(), 1);
    let principled = &materials[0]["principled"];
    assert_close(
        principled["alpha"].as_f64().expect("alpha"),
        1.0,
        "realized opaque: Alpha socket stays 1.0",
    );
    assert_vector_close(
        &json_vector(&principled["base_color"], "base_color"),
        [0.2, 0.4, 0.8, 1.0],
        "rgb preserved, alpha forced to 1",
    );
}

/// LM019-R3c: a texture assigned to a UV-less object (the `open_plane`
/// fixture is built with `from_pydata` and carries no UV layer) records
/// the missing-UV gap while the material is still assigned and linked.
#[test]
fn real_blender_texture_without_uv_map_records_gap() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("no-uv");
    let config = BlenderConfig::new().with_executable(&executable);
    let staged = StagedScene::new(test.path(), "scene", config);
    let fixture = create_fixture_request(
        staged.scene_path(),
        FixtureKind::OpenPlane,
        1.0,
        &object_id("plane-1"),
    )
    .expect("valid fixture request");
    let response = staged.run(&fixture).expect("create_fixture job");
    let created = create_fixture_result(&response).expect("typed fixture result");
    assert_eq!(created.object_id, "plane-1");
    assert!(created.saved, "the fixture saved the staged scene");

    let (_albedo, _normal, albedo_checksum) = write_test_textures(test.path());
    let intent = MaterialIntent::try_new([0.9, 0.9, 0.9, 1.0], 0.5, 0.0)
        .expect("valid intent")
        .with_base_color_image(
            TextureReference::try_new(
                "textures/albedo.png",
                ColorSpace::Srgb,
                Some(albedo_checksum),
            )
            .expect("valid reference"),
        );
    let assigned = assign(&staged, test.path(), "plane-1", "sheet", &intent, false);

    assert!(
        !assigned.has_uv_map,
        "the from_pydata fixture carries no UV layer"
    );
    assert_eq!(
        assigned.images.len(),
        1,
        "the texture is still linked even without UVs"
    );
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

    // Reopen: the material is still assigned to the object (the gap is
    // recorded, not enforced away).
    let report =
        inspect_saved_material(&executable, &test, staged.scene_path(), "plane-1", "sheet");
    let objects = as_array(&report["objects"], "objects");
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0]["uv_layers"].as_u64().expect("uv_layers"), 0);
    let slots = as_array(&objects[0]["material_slots"], "material slots");
    assert_eq!(slots.len(), 1, "material still assigned");
    let materials = as_array(&report["materials"], "materials");
    assert_eq!(materials.len(), 1);
    assert_eq!(as_array(&materials[0]["textures"], "textures").len(), 1);
}

/// LM019-A2 (missing textures): unresolved image dependencies are
/// reported exhaustively by the request builder *before* any job runs,
/// and the bridge re-validates at execution time (defense in depth).
/// Neither path touches the staged revision.
#[test]
fn real_blender_missing_textures_are_reported() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("missing-textures");
    let (staged, revision) = stage_cube(&test, &executable);
    let object = object_id("cube-1");
    let material = material_id("steel");

    // Builder level: two missing references, both enumerated in one
    // report; the request is refused before any job is spawned.
    let intent = MaterialIntent::try_new([0.5; 4], 0.5, 0.5)
        .expect("valid intent")
        .with_base_color_image(
            TextureReference::try_new("textures/gone.png", ColorSpace::Srgb, None)
                .expect("safe relative path"),
        )
        .with_normal_image(
            TextureReference::try_new("also-gone.png", ColorSpace::NonColor, None)
                .expect("safe relative path"),
        );
    let error = material_assign_request(
        staged.scene_path(),
        test.path(),
        &object,
        &material,
        &intent,
        false,
    )
    .expect_err("missing images must refuse the request");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    let message = error.to_string();
    assert!(
        message.contains("textures/gone.png") && message.contains("also-gone.png"),
        "every missing image is reported together: {message}"
    );

    // Bridge level: a raw request carrying an absolute path that does
    // not exist (bypassing the core resolver) is rejected by the bridge's
    // own existence check — it is the operation authority.
    let raw = BridgeRequest::new(
        "material.assign",
        Some(json!({
            "scene_path": staged.scene_path().display().to_string(),
            "object_id": "cube-1",
            "material_id": "steel",
            "intent": {
                "base_color": [0.5, 0.5, 0.5, 1.0],
                "roughness": 0.5,
                "metallic": 0.5,
                "base_color_image": {
                    "path": test.path().join("textures").join("gone.png").display().to_string(),
                    "color_space": "srgb",
                },
            },
        })),
    );
    let error = staged
        .run(&raw)
        .expect_err("the bridge re-validates image existence");
    assert_eq!(
        error.category(),
        ErrorCategory::InvalidInput,
        "the bridge refuses missing images structurally: {error}"
    );
    assert!(
        error.to_string().contains("gone.png"),
        "the bridge error names the missing file: {error}"
    );

    // Neither rejection touched the staged revision.
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged scene exists"),
        revision,
        "rejected requests never touch the accepted revision"
    );
}

/// LM019-A2 (invalid ranges + color-space metadata): out-of-range,
/// malformed and unknown color-space payloads are rejected by the bridge
/// with structured `invalid_input` errors; the revision is untouched.
#[test]
fn real_blender_invalid_ranges_and_color_spaces_are_rejected() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("invalid-inputs");
    let (staged, revision) = stage_cube(&test, &executable);
    let scene = staged.scene_path().display().to_string();

    let raw_request = |intent: Value| {
        BridgeRequest::new(
            "material.assign",
            Some(json!({
                "scene_path": scene,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": intent,
            })),
        )
    };
    let base = json!([0.5, 0.5, 0.5, 1.0]);

    let cases: [(&str, Value, &str); 6] = [
        (
            "roughness above 1",
            json!({"base_color": base, "roughness": 1.5, "metallic": 0.5}),
            "roughness",
        ),
        (
            "base_color component below 0",
            json!({"base_color": [-0.1, 0.5, 0.5, 1.0], "roughness": 0.5, "metallic": 0.5}),
            "base_color",
        ),
        (
            "base_color with three components",
            json!({"base_color": [0.5, 0.5, 0.0], "roughness": 0.5, "metallic": 0.5}),
            "base_color",
        ),
        (
            "unknown intent field",
            json!({"base_color": base, "roughness": 0.5, "metallic": 0.5, "sheen": 0.1}),
            "sheen",
        ),
        (
            "image without explicit color space",
            json!({
                "base_color": base, "roughness": 0.5, "metallic": 0.5,
                "base_color_image": {"path": "/tmp/lm019-invalid/albedo.png"},
            }),
            "color_space",
        ),
        (
            "unknown color-space token",
            json!({
                "base_color": base, "roughness": 0.5, "metallic": 0.5,
                "normal_image": {"path": "/tmp/lm019-invalid/normal.png", "color_space": "linear"},
            }),
            "color_space",
        ),
    ];
    for (name, intent, field) in cases {
        let error = staged
            .run(&raw_request(intent))
            .expect_err(&format!("'{name}' must be rejected"));
        assert_eq!(
            error.category(),
            ErrorCategory::InvalidInput,
            "'{name}' is rejected as invalid_input: {error}"
        );
        assert!(
            error.to_string().contains(field),
            "'{name}' error names the offending field '{field}': {error}"
        );
    }

    // Builder level: a struct literal that bypasses try_new is still
    // refused before any job is spawned.
    let broken = MaterialIntent {
        base_color: [1.5, 0.0, 0.0, 1.0],
        ..MaterialIntent::try_new([0.5; 4], 0.5, 0.5).expect("valid intent")
    };
    let error = material_assign_request(
        staged.scene_path(),
        test.path(),
        &object_id("cube-1"),
        &material_id("steel"),
        &broken,
        false,
    )
    .expect_err("the builder re-validates the intent");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);

    // None of the rejections touched the staged revision.
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged scene exists"),
        revision,
        "rejected requests never touch the accepted revision"
    );
}

/// LM019-A3: render a material inspection fixture through the documented
/// deterministic pipeline. The render's recorded settings (engine,
/// device, samples, seed, resolution, PNG RGBA 8-bit) and hashes are
/// asserted here and echoed to the test log as evidence.
#[test]
fn real_blender_material_inspection_render_records_settings() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("render-fixture");
    let (staged, _revision) = stage_cube(&test, &executable);
    let (_albedo, _normal, albedo_checksum) = write_test_textures(test.path());

    let intent = MaterialIntent::try_new([0.8, 0.2, 0.1, 1.0], 0.4, 0.0)
        .expect("valid intent")
        .with_base_color_image(
            TextureReference::try_new(
                "textures/albedo.png",
                ColorSpace::Srgb,
                Some(albedo_checksum),
            )
            .expect("valid reference"),
        );
    let assigned = assign(
        &staged,
        test.path(),
        "cube-1",
        "painted-steel",
        &intent,
        false,
    );
    assert!(assigned.has_uv_map);

    // The material changed the staged revision; the render must record
    // the post-assignment revision hash.
    let revision = staged
        .accepted_revision_hash()
        .expect("hash")
        .expect("staged scene exists");

    let output = test.path().join("views").join("material-front.png");
    let verified = staged
        .render_view(
            RenderView::Front,
            &output,
            WIDTH_PX,
            HEIGHT_PX,
            RenderDevice::Cpu,
        )
        .expect("real Blender must render the material fixture");

    let result = &verified.result;
    assert_eq!(result.operation, "view.render");
    assert_eq!(result.view, "front");
    assert!(result.scene_loaded);
    assert!(!result.saved, "render is read-only");
    assert_eq!(verified.revision_sha256, revision);
    assert!(!verified.image_sha256.is_empty());
    assert_eq!(png_ihdr(&verified.output_path), (WIDTH_PX, HEIGHT_PX));

    // Recorded settings: the deterministic CPU inspection pipeline.
    let settings = &result.settings;
    assert_eq!(settings.engine, "CYCLES");
    assert_eq!(settings.device, "CPU");
    assert_eq!(settings.samples, SAMPLES);
    assert_eq!(settings.seed, 0);
    assert!(!settings.denoising);
    assert_eq!(settings.resolution_x, WIDTH_PX);
    assert_eq!(settings.resolution_y, HEIGHT_PX);
    assert_eq!(settings.resolution_percentage, 100);
    assert!(settings.film_transparent);
    assert_eq!(settings.file_format, "PNG");
    assert_eq!(settings.color_mode, "RGBA");
    assert_eq!(settings.color_depth, "8");

    // Evidence record (captured by the gate log): the settings of the
    // material inspection render.
    println!(
        "material inspection render: view=front engine={} device={} samples={} seed={} \
         resolution={}x{} format={} mode={} depth={} image_sha256={} revision_sha256={}",
        settings.engine,
        settings.device,
        settings.samples,
        settings.seed,
        settings.resolution_x,
        settings.resolution_y,
        settings.file_format,
        settings.color_mode,
        settings.color_depth,
        verified.image_sha256,
        verified.revision_sha256,
    );
}
