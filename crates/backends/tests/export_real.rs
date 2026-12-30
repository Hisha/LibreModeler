//! LM-021 real-Blender acceptance tests (DESIGN.md 8.2: bridge tests must
//! exercise the actual Blender runtime, not a simulation; LM-021
//! acceptance criteria).
//!
//! Acceptance criteria covered here:
//!
//! - **A1** — an original textured fixture (cube primitive, documented
//!   unwrap, `material.assign` with an sRGB albedo and a Non-Color normal
//!   map) exports to GLB at a new path; the artifact is re-imported into
//!   an **isolated** workspace (a fresh factory-startup process that
//!   never loads the native file); the supported measurements (dimensions,
//!   triangulation-aware face count, UV layer count, material names,
//!   Principled factors, image color spaces) compare within the documented
//!   tolerances; and the native scene file is byte-identical before and
//!   after (DESIGN.md 11.2 native preservation);
//! - **A2** — unsupported features and failed exports never overwrite
//!   existing files: an untested format is a structured capability gap
//!   (no file written), an existing target is refused with the sentinel
//!   intact (no stray temporary artifacts), and `overwrite=true` is the
//!   only way an existing file is replaced;
//! - **A3** — the assembled delivery report distinguishes the three
//!   evidence sources: the native source (scene path + revision hash),
//!   the export (artifact path + artifact hash) and the re-import
//!   (isolated-workspace measurements), with every conversion recorded
//!   with its loss state.
//!
//! The test textures are small *original* PNGs produced by the
//! hand-rolled encoder below (same provenance note as LM-019/020).
//!
//! Like the LM-006/007/008/009/016/019/020 real tests, these skip loudly
//! when no Blender executable is available; a skip counts as *not run*
//! for assignment evidence purposes.

use std::fs;
use std::path::{Path, PathBuf};

use libremodeler_backends::{
    AssetExportResult, AssetReimportResult, BlenderConfig, BridgeRequest, OP_ASSET_EXPORT,
    StagedScene, TESTED_EXPORT_FORMATS, asset_export_request, asset_export_result,
    asset_reimport_request, asset_reimport_result, create_cube_request, create_result,
    material_assign_request, material_assign_result, uv_unwrap_request, uv_unwrap_result,
};
use libremodeler_core::ErrorCategory;
use libremodeler_core::asset_delivery::{
    ComparisonCheck, ConversionAspect, ConversionRecord, DeliveryReport, ExportEvidence,
    NativeObjectEvidence, NativeSourceEvidence, ReimportEvidence, RoundTripComparison,
    TOLERANCE_DIMENSIONS_M, compare_object,
};
use libremodeler_core::id::{MaterialId, ObjectId};
use libremodeler_core::material::{ColorSpace, MaterialIntent, TextureReference};
use libremodeler_core::storage::sha256_hex;
use serde_json::json;

/// Resolves the real Blender executable or skips the test loudly.
fn resolve_or_skip() -> Option<PathBuf> {
    match BlenderConfig::new().resolve_executable() {
        Ok(executable) => Some(executable),
        Err(error) => {
            eprintln!(
                "LM-021 SKIP: no Blender executable available on this machine \
                 ({error}); the real-Blender export checks did NOT run."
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

/// Writes one original test texture of a solid color under `<root>/textures/<name>.png`
/// and returns its path plus the content checksum (recorded in the
/// reference so the resolver verifies content integrity end to end).
fn write_test_texture(root: &Path, name: &str, pixel: [u8; 3]) -> (PathBuf, String) {
    let dir = root.join("textures");
    fs::create_dir_all(&dir).expect("create texture dir");
    let path = dir.join(format!("{name}.png"));
    let pixels = vec![pixel; usize::try_from(TEXTURE_PX * TEXTURE_PX).expect("fits")];
    write_png_rgb(&path, TEXTURE_PX, TEXTURE_PX, &pixels);
    let checksum = sha256_hex(&fs::read(&path).expect("read texture"));
    (path, checksum)
}

// ---------------------------------------------------------------------------
// Scene staging helpers
// ---------------------------------------------------------------------------

/// A uniquely named temporary directory removed on drop.
struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lm021-real-{}-{tag}", std::process::id()));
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

/// Stages a 2 m cube primitive and returns the staged scene plus the
/// accepted revision hash.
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

/// Runs the documented initial unwrap on the cube (the LM-020 method) so
/// the exported fixture carries a verified UV layer.
fn unwrap_cube(staged: &StagedScene) {
    let request =
        uv_unwrap_request(staged.scene_path(), &object_id("cube-1")).expect("valid request");
    let response = staged.run(&request).expect("uv_unwrap job");
    let result = uv_unwrap_result(&response).expect("typed unwrap result");
    assert!(result.saved, "a successful unwrap saves the revision");
    assert_eq!(result.loop_count, 24, "6 cube faces x 4 loops");
}

/// Builds the textured material intent: sRGB albedo + Non-Color normal
/// map, both original test textures with content checksums.
fn textured_intent(test: &TestDir) -> MaterialIntent {
    let (_albedo, albedo_hash) = write_test_texture(test.path(), "albedo", [220, 80, 40]);
    let (_normal, normal_hash) = write_test_texture(test.path(), "normal", [128, 128, 255]);
    let mut intent =
        MaterialIntent::try_new([0.9, 0.2, 0.1, 1.0], 0.5, 0.0).expect("valid factors");
    intent.base_color_image = Some(
        TextureReference::try_new("textures/albedo.png", ColorSpace::Srgb, Some(albedo_hash))
            .expect("valid albedo reference"),
    );
    intent.normal_image = Some(
        TextureReference::try_new(
            "textures/normal.png",
            ColorSpace::NonColor,
            Some(normal_hash),
        )
        .expect("valid normal reference"),
    );
    intent
}

/// Runs, parses and checks the echo of one `asset.export`.
fn export(staged: &StagedScene, format: &str, target: &Path, overwrite: bool) -> AssetExportResult {
    let request = asset_export_request(staged.scene_path(), &[], format, target, overwrite)
        .expect("valid export request");
    let response = staged.run(&request).expect("asset.export job");
    let result = asset_export_result(&response).expect("typed export result");
    assert_eq!(result.operation, OP_ASSET_EXPORT);
    assert!(!result.saved, "export never saves the native scene");
    result
}

/// Runs, parses and checks the echo of one `asset.reimport`.
fn reimport(staged: &StagedScene, artifact: &Path) -> AssetReimportResult {
    let request = asset_reimport_request(artifact).expect("valid reimport request");
    let response = staged.run(&request).expect("asset.reimport job");
    let result = asset_reimport_result(&response).expect("typed reimport result");
    assert!(!result.saved, "reimport is read-only");
    result
}

/// The native per-object evidence for the single tracked cube, built from
/// the export result's pre-export facts (the bridge's documented
/// double-duty: `asset.export` object facts *are* the native measurements).
fn native_evidence(exported: &AssetExportResult) -> NativeObjectEvidence {
    assert_eq!(exported.objects.len(), 1, "one tracked object");
    let object = &exported.objects[0];
    NativeObjectEvidence {
        object_id: object.object_id.clone(),
        name: object.name.clone(),
        dimensions_m: object.dimensions_m,
        vertex_count: object.vertex_count,
        face_count: object.face_count,
        triangle_count: object.triangle_count,
        loop_count: object.loop_count,
        uv_layers: object.uv_layers.clone(),
        material_names: object.materials.iter().map(|m| m.name.clone()).collect(),
        materials: object.materials.clone(),
    }
}

/// Fails the test with the full check list when any round-trip check
/// failed (the failure detail carries the observed values).
fn assert_all_passed(checks: &[ComparisonCheck]) {
    let failures: Vec<&ComparisonCheck> = checks.iter().filter(|check| !check.passed).collect();
    assert!(
        failures.is_empty(),
        "round-trip checks failed: {failures:#?}\nfull check list: {checks:#?}"
    );
}

/// The conversion records a GLB delivery of this fixture performed
/// (DESIGN.md 7.4: every conversion recorded with its loss state).
fn delivery_conversions() -> Vec<ConversionRecord> {
    vec![
        ConversionRecord::try_new(
            ConversionAspect::Units,
            false,
            "the scene is metric with scale_length 1.0 (meters); glTF's unit \
             convention is also meters, so units convert losslessly"
                .to_string(),
        )
        .expect("valid record"),
        ConversionRecord::try_new(
            ConversionAspect::Axes,
            false,
            "the native Z-up right-handed frame converts to glTF's Y-up \
             right-handed frame via the exporter's export_yup; the importer \
             converts back, so measurements compare in the native frame"
                .to_string(),
        )
        .expect("valid record"),
        ConversionRecord::try_new(
            ConversionAspect::Materials,
            true,
            "Principled BSDF constants and image textures convert to glTF \
             metallic-roughness materials; procedural node graphs beyond the \
             portable constants would be lost (the LM-019/020 bake boundary), \
             so the aspect is recorded lossy for the delivery contract"
                .to_string(),
        )
        .expect("valid record"),
        ConversionRecord::try_new(
            ConversionAspect::Dependencies,
            false,
            "external image dependencies are embedded in the GLB buffer \
             (export_image_format AUTO keeps the source encoding); the \
             external files remain on disk untouched, and the re-imported \
             images are packed"
                .to_string(),
        )
        .expect("valid record"),
        ConversionRecord::try_new(
            ConversionAspect::Geometry,
            true,
            "the exporter triangulates polygons (glTF primitives are \
             triangles) and applies the modifier stack; neither the quad \
             topology nor the modifier history survives the artifact"
                .to_string(),
        )
        .expect("valid record"),
    ]
}

// ---------------------------------------------------------------------------
// A1: round trip of an original textured fixture
// ---------------------------------------------------------------------------

/// LM021-A1: the textured fixture exports to GLB at a new path, the
/// artifact re-imports into an isolated workspace, the supported
/// measurements compare within the documented tolerances, and the native
/// file is byte-identical before and after (DESIGN.md 11.2).
#[test]
fn real_blender_glb_export_round_trips_textured_fixture() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("export-roundtrip");
    // The initial revision is superseded by the assignment's save; the
    // post-assignment hash below is the native baseline this test guards.
    let (staged, _initial_revision) = stage_cube(&test, &executable);

    // The fixture: documented unwrap + textured material (require_uvs so
    // the texture deliverable is only assigned with verified UVs).
    unwrap_cube(&staged);
    let intent = textured_intent(&test);
    let request = material_assign_request(
        staged.scene_path(),
        test.path(),
        &object_id("cube-1"),
        &material_id("painted"),
        &intent,
        true,
    )
    .expect("resolvable intent builds");
    let response = staged.run(&request).expect("material.assign job");
    let assigned = material_assign_result(&response).expect("typed material result");
    assert!(assigned.saved, "a successful assignment saves the revision");
    let native_hash = staged
        .accepted_revision_hash()
        .expect("hash")
        .expect("staged scene exists");

    // Export to a new path (new-path default: overwrite stays false).
    let out_dir = test.path().join("out");
    fs::create_dir_all(&out_dir).expect("create output dir");
    let artifact = out_dir.join("scene.glb");
    let exported = export(&staged, "glb", &artifact, false);

    // Artifact integrity: the typed result matches the file on disk.
    let bytes = fs::read(&artifact).expect("read exported artifact");
    assert_eq!(exported.byte_size, bytes.len() as u64);
    assert_eq!(exported.sha256, sha256_hex(&bytes));
    // Pin the artifact identity in the run log (evidence convention:
    // generated artifacts stay out of source control, pinned by hash).
    eprintln!(
        "LM-021 A1 artifact: {} ({} bytes, sha256 {})",
        artifact.display(),
        exported.byte_size,
        exported.sha256
    );
    assert_eq!(exported.format, "glb");
    assert_eq!(
        exported.target_path,
        artifact.display().to_string(),
        "the result echoes the placed target"
    );
    assert_eq!(exported.gltf_version, "2.0");
    assert!(
        exported.gltf_generator.contains("Khronos"),
        "generator names the glTF Blender I/O: {}",
        exported.gltf_generator
    );
    assert_eq!(exported.gltf_counts.meshes, 1, "one mesh");
    assert_eq!(exported.gltf_counts.materials, 1, "one material");
    assert_eq!(exported.gltf_counts.images, 2, "albedo + normal");
    assert_eq!(exported.gltf_counts.nodes, 1, "one node");
    assert_eq!(exported.scene_units.system, "METRIC");
    assert_eq!(exported.scene_units.scale_length, 1.0);
    assert_eq!(exported.scene_units.length_unit, "METERS");
    assert!(
        exported.warnings.is_empty(),
        "no warnings: {:?}",
        exported.warnings
    );

    // Native pre-export facts (the export result doubles as them).
    let native = native_evidence(&exported);
    assert_eq!(native.object_id, "cube-1");
    assert_eq!(native.face_count, 6, "the cube primitive's polygons");
    assert_eq!(
        native.triangle_count, 12,
        "6 quads tessellate to 12 triangles"
    );
    assert_eq!(native.uv_layers, vec!["UVMap".to_owned()]);
    assert_eq!(native.material_names, vec!["painted".to_owned()]);
    assert_eq!(native.materials.len(), 1);
    assert_eq!(native.materials[0].images.len(), 2);
    let mut colorspaces: Vec<&str> = native.materials[0]
        .images
        .iter()
        .map(|image| image.colorspace.as_str())
        .collect();
    colorspaces.sort_unstable();
    assert_eq!(
        colorspaces,
        vec!["Non-Color", "sRGB"],
        "the two textures keep their explicit color spaces"
    );
    for image in &native.materials[0].images {
        assert_eq!(image.width_px, TEXTURE_PX);
        assert_eq!(image.height_px, TEXTURE_PX);
        assert!(
            image
                .source_path
                .as_deref()
                .is_some_and(|p| p.ends_with(".png")),
            "external dependencies are recorded with their source path"
        );
    }

    // Native preservation: the staged file is untouched by the export.
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged scene exists"),
        native_hash,
        "export is read-only against the native file"
    );

    // Re-import into the isolated workspace (fresh factory-startup
    // process; the payload never names the native scene).
    let imported = reimport(&staged, &artifact);
    assert_eq!(imported.glb_path, artifact.display().to_string());
    assert_eq!(imported.imported_object_count, 1);
    assert_eq!(imported.objects.len(), 1);
    // Isolation evidence: the startup scene was cleared before import.
    for key in ["objects", "meshes", "materials", "images"] {
        assert!(
            imported.cleared_datablocks.contains_key(key),
            "isolation evidence records cleared {key} datablocks"
        );
    }
    assert!(
        imported.cleared_datablocks["objects"] >= 1,
        "the factory-startup objects were cleared: {:?}",
        imported.cleared_datablocks
    );

    // Supported measurements compare within the documented tolerances.
    let checks = compare_object(&native, &imported.objects[0]);
    assert!(!checks.is_empty());
    assert_all_passed(&checks);
    // The comparison actually exercised the documented measurements.
    let names: Vec<&str> = checks.iter().map(|check| check.name.as_str()).collect();
    for expected in [
        "dimensions",
        "triangulated_face_count",
        "uv_layer_count",
        "material_names",
        "base_color:painted",
        "roughness:painted",
        "metallic:painted",
        "image_colorspaces:painted",
    ] {
        assert!(names.contains(&expected), "check {expected} ran: {names:?}");
    }

    // Native preservation again after the re-import.
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged scene exists"),
        native_hash,
        "reimport never touches the native file"
    );

    // The re-imported images are packed (the GLB embeds them) with the
    // same sizes and color spaces — the dependency conversion record.
    let reimported_material = &imported.objects[0].materials[0];
    assert_eq!(reimported_material.name, "painted");
    assert!(
        reimported_material.images.iter().all(|image| image.packed),
        "GLB-embedded images report as packed: {:?}",
        reimported_material.images
    );
}

/// The tolerances the comparison documented are the ones actually used
/// (DESIGN.md 10.2: checks document their tolerances).
#[test]
fn round_trip_tolerances_are_documented_constants() {
    // Compile-time assertion (the const-block form of a constant
    // assertion): the documented tolerance stays inside the plausible
    // band — a regression fails the build, not just a test run.
    const {
        assert!(TOLERANCE_DIMENSIONS_M > 0.0 && TOLERANCE_DIMENSIONS_M < 1e-2);
    }
    assert_eq!(TESTED_EXPORT_FORMATS, ["glb"]);
}

// ---------------------------------------------------------------------------
// A2: unsupported features and failed exports never overwrite files
// ---------------------------------------------------------------------------

/// LM021-A2: an untested format is a structured capability gap with no
/// file written; an existing target is refused with the sentinel intact
/// and no stray temporary artifacts; `overwrite=true` is the only way an
/// existing file is replaced.
#[test]
fn real_blender_failed_exports_never_overwrite_files() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("export-refusals");
    let (staged, native_hash) = stage_cube(&test, &executable);

    let out_dir = test.path().join("out");
    fs::create_dir_all(&out_dir).expect("create output dir");

    // 1. Untested format: the typed builder refuses before any job
    //    spawns (pre-spawn gate).
    let stl_target = out_dir.join("scene.stl");
    let error = asset_export_request(staged.scene_path(), &[], "stl", &stl_target, false)
        .expect_err("untested formats are refused");
    assert_eq!(
        error.category(),
        ErrorCategory::MissingCapability,
        "structured capability gap: {error}"
    );
    assert!(
        !stl_target.exists(),
        "no file is written for an untested format"
    );

    // 2. The same format reaches the bridge as a hand-built request: the
    //    bridge's own gate reports the structured capability gap too,
    //    and nothing is written.
    let request = BridgeRequest::new(
        OP_ASSET_EXPORT,
        Some(json!({
            "scene_path": staged.scene_path().display().to_string(),
            "format": "stl",
            "target_path": stl_target.display().to_string(),
        })),
    );
    let error = staged
        .run(&request)
        .expect_err("the bridge refuses untested formats");
    assert_eq!(
        error.category(),
        ErrorCategory::MissingCapability,
        "bridge capability gap: {error}"
    );
    assert!(error.to_string().contains("stl"));
    assert!(!stl_target.exists(), "the failed export wrote nothing");

    // 3. Existing target: refused by the new-path default, sentinel
    //    intact, no stray temporary artifacts left behind.
    let sentinel = out_dir.join("sentinel.glb");
    let sentinel_content = b"pre-existing deliverable content".to_vec();
    fs::write(&sentinel, &sentinel_content).expect("write sentinel");
    let sentinel_hash = sha256_hex(&sentinel_content);
    let request = asset_export_request(staged.scene_path(), &[], "glb", &sentinel, false)
        .expect("valid request");
    let error = staged
        .run(&request)
        .expect_err("an existing target is refused without authorization");
    assert_eq!(
        error.category(),
        ErrorCategory::InvalidInput,
        "structured client error: {error}"
    );
    assert!(
        error.to_string().contains("already exists"),
        "the error names the refusal: {error}"
    );
    assert_eq!(
        sha256_hex(&fs::read(&sentinel).expect("read sentinel")),
        sentinel_hash,
        "the sentinel is untouched"
    );
    let stray: Vec<_> = fs::read_dir(&out_dir)
        .expect("read output dir")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name())
        .filter(|name| name.to_string_lossy().starts_with(".lm-export-"))
        .collect();
    assert!(stray.is_empty(), "no temporary artifacts remain: {stray:?}");

    // 4. overwrite=true is the explicit authorization: the export
    //    succeeds and replaces the sentinel with the artifact.
    let exported = export(&staged, "glb", &sentinel, true);
    assert!(exported.target_path.ends_with("sentinel.glb"));
    let replaced = fs::read(&sentinel).expect("read replaced sentinel");
    assert_eq!(replaced.len() as u64, exported.byte_size);
    assert_eq!(sha256_hex(&replaced), exported.sha256);
    assert_eq!(
        &replaced[..4],
        b"glTF",
        "the target now holds the GLB artifact"
    );

    // 5. The native file survived every failed export.
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged scene exists"),
        native_hash,
        "failed exports never touch the native file"
    );
}

// ---------------------------------------------------------------------------
// A3: the report distinguishes native source, export and re-import evidence
// ---------------------------------------------------------------------------

/// LM021-A3: the assembled delivery report keeps the three evidence
/// sources apart — the native source (scene path + revision hash), the
/// export (artifact path + artifact hash) and the re-import
/// (isolated-workspace measurements) — records every conversion with its
/// loss state, and survives a JSON round trip.
#[test]
fn real_blender_delivery_report_distinguishes_evidence_sources() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("export-report");
    // The unwrap saves a new accepted revision, so the native baseline
    // for the report is the post-unwrap hash, not the create_cube one.
    let (staged, _initial_revision) = stage_cube(&test, &executable);
    unwrap_cube(&staged);
    let native_hash = staged
        .accepted_revision_hash()
        .expect("hash")
        .expect("staged scene exists");

    let out_dir = test.path().join("out");
    fs::create_dir_all(&out_dir).expect("create output dir");
    let artifact = out_dir.join("scene.glb");
    let exported = export(&staged, "glb", &artifact, false);
    let imported = reimport(&staged, &artifact);

    let native = native_evidence(&exported);
    let checks = compare_object(&native, &imported.objects[0]);
    assert_all_passed(&checks);

    let report = DeliveryReport::try_new(
        "glb",
        delivery_conversions(),
        NativeSourceEvidence {
            scene_path: staged.scene_path().display().to_string(),
            scene_sha256: native_hash.clone(),
            objects: vec![native],
        },
        ExportEvidence {
            format: exported.format.clone(),
            path: exported.target_path.clone(),
            sha256: exported.sha256.clone(),
            byte_size: exported.byte_size,
            gltf_version: exported.gltf_version.clone(),
            gltf_generator: exported.gltf_generator.clone(),
            gltf_counts: exported.gltf_counts,
            scene_units: exported.scene_units.clone(),
            objects: exported.objects.clone(),
            warnings: exported.warnings.clone(),
        },
        ReimportEvidence {
            glb_path: imported.glb_path.clone(),
            objects: imported.objects.clone(),
        },
        RoundTripComparison { checks },
    )
    .expect("the real evidence assembles a valid report");
    assert!(report.comparison.all_passed());

    // The report is written to a new path and survives a JSON round trip.
    let report_path = out_dir.join("delivery-report.json");
    let json = serde_json::to_value(&report).expect("serialize report");
    let report_bytes = serde_json::to_vec_pretty(&json).expect("pretty json");
    fs::write(&report_path, &report_bytes).expect("write report");
    // Pin the report identity in the run log (evidence convention).
    eprintln!(
        "LM-021 A3 report: {} ({} bytes, sha256 {})",
        report_path.display(),
        report_bytes.len(),
        sha256_hex(&report_bytes)
    );
    let back: DeliveryReport =
        serde_json::from_value(json).expect("the report round-trips through JSON");
    assert_eq!(back, report);

    // The three evidence sections are distinct and each matches its own
    // artifact on disk.
    assert_ne!(
        back.native.scene_path, back.export.path,
        "native source vs export evidence are distinct"
    );
    assert_ne!(
        back.export.sha256, back.native.scene_sha256,
        "artifact hash vs native revision hash are distinct"
    );
    assert_eq!(
        back.reimport.glb_path, back.export.path,
        "the re-import measured the exported artifact"
    );
    assert_eq!(
        back.native.scene_sha256,
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged scene exists"),
        "the native section names the accepted revision"
    );
    let artifact_bytes = fs::read(&artifact).expect("read artifact");
    assert_eq!(
        back.export.sha256,
        sha256_hex(&artifact_bytes),
        "the export section names the artifact content"
    );

    // Every conversion aspect is recorded, losses included.
    let mut aspects: Vec<&str> = back
        .conversions
        .iter()
        .map(|record| record.aspect.as_str())
        .collect();
    aspects.sort_unstable();
    assert_eq!(
        aspects,
        vec!["axes", "dependencies", "geometry", "materials", "units"],
        "all five conversion aspects are recorded"
    );
    assert!(
        back.conversions.iter().any(|record| record.lossy),
        "known losses are recorded, not reported as lossless by omission"
    );

    // The report itself lives at a new path; the native file is intact.
    assert!(report_path.is_file());
    assert_eq!(
        staged
            .accepted_revision_hash()
            .expect("hash")
            .expect("staged scene exists"),
        native_hash
    );
}
