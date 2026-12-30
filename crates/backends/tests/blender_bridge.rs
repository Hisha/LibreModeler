//! LM-006 integration tests for the Blender bridge launcher using fake
//! executables (shell-script test doubles).
//!
//! These tests exercise the launcher's process management, protocol
//! validation and error mapping without requiring a real Blender install.
//! The real-Blender counterpart lives in `blender_real.rs`.
//!
//! The fakes deliberately avoid any dependency on the child's environment
//! `PATH` (absolute Python interpreter path, shell builtins only) so that
//! launcher behaviour under test is not confounded by environment details.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use libremodeler_backends::{
    BRIDGE_PROTOCOL_VERSION, BRIDGE_SCRIPT, BlenderConfig, BridgeRequest, FixtureKind,
    PromotionOutcome, RenderDevice, StagedScene, create_cylinder_request, create_fixture_request,
    create_fixture_result, create_result, describe_request, describe_result, discover,
    inspect_request, inspect_result, join_request, join_result, run_job, set_parent_request,
    set_parent_result, transform_request, transform_result,
};
use libremodeler_core::ErrorCategory;
use libremodeler_core::RenderView;
use libremodeler_core::checks::{
    CheckKind, CheckPlan, CheckSpec, CheckStatus, GeometryMeasurements, MeasurementOutcome,
    evaluate_plan,
};
use libremodeler_core::id::ObjectId;
use libremodeler_core::storage::sha256_hex;
use libremodeler_core::units::{Transform, Vector3};

// ---------------------------------------------------------------------------
// Test scaffolding
// ---------------------------------------------------------------------------

/// A uniquely named temporary directory removed on drop.
struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "lm006-it-{}-{tag}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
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

/// Locates the absolute `python3` path so generated fakes never depend on
/// the child's `PATH`.
fn python3_path() -> PathBuf {
    let path_var = std::env::var_os("PATH").expect("PATH must be set for tests");
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("python3");
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("python3 not found on PATH; required to generate test fakes");
}

/// Writes an executable fake `blender` script into `dir`.
///
/// The script content is written to a template file first and then copied
/// to the final path by a helper process (`/bin/cp`), rather than written
/// directly by this process. Reason: on some kernels (observed on Linux
/// 7.0.0-56-generic, 2026-12-28) `execve` of a file that the calling
/// process itself wrote spuriously fails with `ETXTBSY` ("Text file busy")
/// for a few milliseconds after the writer closes the file, even when no
/// process holds a write descriptor. Keeping writer and exec'er in
/// separate processes avoids the window entirely (verified: 0/1280 spawns
/// with the helper pattern vs. repeated failures without it under 32-way
/// parallel load). The production launcher never executes files it wrote,
/// so this only affects the test fakes.
fn write_fake(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    let script = body
        .replace("__PYTHON3__", &python3_path().to_string_lossy())
        .replace("__PREAMBLE__", PREAMBLE);
    let template = dir.join(format!(".{name}.template"));
    fs::write(&template, script.as_bytes()).expect("write fake template");
    fs::set_permissions(&template, fs::Permissions::from_mode(0o644)).expect("chmod fake template");
    let status = std::process::Command::new("/bin/cp")
        .arg(&template)
        .arg(&path)
        .status()
        .expect("run /bin/cp to materialize fake executable");
    assert!(status.success(), "/bin/cp failed to materialize fake");
    fs::remove_file(&template).expect("remove fake template");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod fake script");
    path
}

/// Shared shell preamble: extracts the request/response paths that follow
/// the last `--` in the argument list (Blender's own argv layout).
const PREAMBLE: &str = r#"REQ=""; RES=""; after=0
for a in "$@"; do
  if [ "$after" = 1 ]; then
    if [ -z "$REQ" ]; then REQ="$a"; else RES="$a"; fi
  fi
  [ "$a" = "--" ] && after=1
done
DIR=${RES%/*}"#;

/// Fake Blender that answers `--version`, `--help` (with
/// `--disable-autoexec`) and bridge jobs with a valid `health` response.
const OK_BODY: &str = r#"#!/bin/sh
for a in "$@"; do
  if [ "$a" = "--version" ]; then
    echo "Blender 0.0.0-fake"
    echo "build date: 2026-12-28"
    exit 0
  fi
  if [ "$a" = "--help" ]; then
    echo "usage: fake-blender [options]"
    echo "  -Y or --disable-autoexec  disable automatic script execution"
    exit 0
  fi
done
__PREAMBLE__
printf '%s\n' "$@" > "$DIR/argv.txt"
echo "fake-blender stdout marker"
echo "fake-blender stderr marker" >&2
__PYTHON3__ - "$REQ" "$RES" <<'PYEOF'
import json, sys
req = json.load(open(sys.argv[1]))
res = {
    "protocol_version": req["protocol_version"],
    "request_id": req["request_id"],
    "status": "ok",
    "result": {
        "blender_version": "0.0.0-fake",
        "blender_version_tuple": [0, 0, 0],
        "python_version": "0-fake",
        "capabilities": ["health"],
    },
}
with open(sys.argv[2], "w") as fh:
    json.dump(res, fh)
PYEOF
exit 0
"#;

/// Like [`OK_BODY`] but the help output does not list `--disable-autoexec`.
const OLD_HELP_BODY: &str = r#"#!/bin/sh
for a in "$@"; do
  if [ "$a" = "--version" ]; then
    echo "Blender 0.0.0-fake"
    exit 0
  fi
  if [ "$a" = "--help" ]; then
    echo "usage: fake-blender [options]"
    exit 0
  fi
done
__PREAMBLE__
printf '%s\n' "$@" > "$DIR/argv.txt"
__PYTHON3__ - "$REQ" "$RES" <<'PYEOF'
import json, sys
req = json.load(open(sys.argv[1]))
res = {
    "protocol_version": req["protocol_version"],
    "request_id": req["request_id"],
    "status": "ok",
    "result": {
        "blender_version": "0.0.0-fake",
        "blender_version_tuple": [0, 0, 0],
        "python_version": "0-fake",
        "capabilities": ["health"],
    },
}
with open(sys.argv[2], "w") as fh:
    json.dump(res, fh)
PYEOF
exit 0
"#;

/// Writes a non-JSON document to the response file.
const MALFORMED_BODY: &str = r#"#!/bin/sh
__PREAMBLE__
echo 'NOT JSON {{{' > "$RES"
exit 0
"#;

/// Writes a structurally valid response claiming protocol version 99.
const WRONG_PROTOCOL_BODY: &str = r#"#!/bin/sh
__PREAMBLE__
__PYTHON3__ - "$REQ" "$RES" <<'PYEOF'
import json, sys
req = json.load(open(sys.argv[1]))
res = {
    "protocol_version": 99,
    "request_id": req["request_id"],
    "status": "ok",
    "result": {"blender_version": "x", "blender_version_tuple": [0, 0, 0],
               "python_version": "x", "capabilities": ["health"]},
}
with open(sys.argv[2], "w") as fh:
    json.dump(res, fh)
PYEOF
exit 0
"#;

/// Exits non-zero without writing any response.
const EXIT1_BODY: &str = r#"#!/bin/sh
echo "fake crash" >&2
exit 1
"#;

/// Exits zero without writing any response.
const NO_RESPONSE_BODY: &str = r#"#!/bin/sh
echo "fake finished without writing a response"
exit 0
"#;

/// Writes a structured error response whose category comes from the
/// request payload, then exits 1 (like the real bridge on handled errors).
const ERROR_BODY: &str = r#"#!/bin/sh
__PREAMBLE__
__PYTHON3__ - "$REQ" "$RES" <<'PYEOF'
import json, sys
req = json.load(open(sys.argv[1]))
payload = req.get("payload")
category = "backend_failure"
if isinstance(payload, dict) and isinstance(payload.get("category"), str):
    category = payload["category"]
res = {
    "protocol_version": req["protocol_version"],
    "request_id": req["request_id"],
    "status": "error",
    "error": {"category": category, "detail": "fake bridge error"},
}
with open(sys.argv[2], "w") as fh:
    json.dump(res, fh)
PYEOF
exit 1
"#;

/// Records its own pid next to the response path, then busy-waits using
/// only shell builtins (no `PATH` dependency) until killed.
const HANG_BODY: &str = r#"#!/bin/sh
__PREAMBLE__
echo $$ > "$RES.pid"
while :; do :; done
"#;

/// LM-007: fake Blender that answers the mesh operations with canned
/// typed results shaped like the real bridge's responses (it echoes the
/// requested transform and ids back, so round-trip tests can assert on
/// them). Unknown operations come back as structured backend failures.
const OPS_BODY: &str = r#"#!/bin/sh
__PREAMBLE__
__PYTHON3__ - "$REQ" "$RES" <<'PYEOF'
import json, sys
req = json.load(open(sys.argv[1]))
op = req["operation"]
payload = req.get("payload") or {}
scene = payload.get("scene_path", "/fake/scene.blend")
object_id = payload.get("object_id", "fake-object")
if op == "scene.describe":
    result = {
        "operation": op, "scene_path": scene, "scene_loaded": True,
        "object_count": 1,
        "objects": [{
            "object_id": "cyl-1", "name": "cyl-1", "type": "MESH",
            "parent_id": None, "dimensions_m": [1.0, 1.0, 2.0],
            "transform": {"translation_m": [0.0, 0.0, 0.0],
                          "rotation_radians": [0.0, 0.0, 0.0],
                          "scale": 1.0},
            "vertex_count": 64,
            "uv_layers": ["UVMap"]}],
        "saved": False,
    }
elif op == "mesh.create_cylinder":
    result = {"operation": op, "object_id": object_id, "name": object_id,
              "dimensions_m": [1.0, 1.0, 2.0], "vertex_count": 64,
              "scene_path": scene, "saved": True}
elif op == "object.transform":
    result = {"operation": op, "object_id": object_id,
              "transform": {"translation_m": payload["translation_m"],
                            "rotation_radians": payload["rotation_radians"],
                            "scale": payload["scale"]},
              "scene_path": scene, "saved": True}
elif op == "object.set_parent":
    result = {"operation": op, "child_id": payload["child_id"],
              "parent_id": payload["parent_id"],
              "keep_world_transform": payload.get("keep_world_transform", True),
              "scene_path": scene, "saved": True}
elif op == "object.join":
    result = {"operation": op, "target_id": payload["target_id"],
              "joined_ids": payload["source_ids"], "vertex_count": 16,
              "scene_path": scene, "saved": True}
else:
    res = {"protocol_version": req["protocol_version"],
           "request_id": req["request_id"], "status": "error",
           "error": {"category": "backend_failure",
                     "detail": "fake does not implement %s" % op}}
    with open(sys.argv[2], "w") as fh:
        json.dump(res, fh)
    sys.exit(1)
res = {"protocol_version": req["protocol_version"],
       "request_id": req["request_id"], "status": "ok", "result": result}
with open(sys.argv[2], "w") as fh:
    json.dump(res, fh)
PYEOF
exit 0
"#;

/// LM-008: fake Blender that answers the geometry operations with canned
/// typed results shaped exactly like the real bridge's responses. The
/// measurements depend on the requested `object_id` so round-trip and
/// promotion-gate tests can exercise the closed, open and invalid fixture
/// classes without a real Blender install:
///
/// - `cube-1` (default): a closed unit cube — finite bounds, 8/12/6, no
///   boundary edges;
/// - `plane-1`: the open fixture — a single quad with four boundary edges;
/// - `nan-1`: the invalid fixture — one NaN coordinate, so the wire form
///   reports `null` bounds (JSON cannot carry NaN) and a count of 1.
const CHECKS_BODY: &str = r#"#!/bin/sh
__PREAMBLE__
__PYTHON3__ - "$REQ" "$RES" <<'PYEOF'
import json, sys
req = json.load(open(sys.argv[1]))
op = req["operation"]
payload = req.get("payload") or {}
scene = payload.get("scene_path", "/fake/scene.blend")
object_id = payload.get("object_id", "fake-object")

def measurements(oid):
    if oid == "plane-1":
        return {
            "bounds_min_m": [-1.0, -1.0, 0.0], "bounds_max_m": [1.0, 1.0, 0.0],
            "vertex_count": 4, "edge_count": 4, "face_count": 1,
            "nonfinite_coordinate_count": 0, "boundary_edge_count": 4,
            "nonmanifold_edge_count": 0, "loose_edge_count": 0,
            "loose_vertex_count": 0, "connected_component_count": 1,
        }
    if oid == "nan-1":
        return {
            "bounds_min_m": None, "bounds_max_m": None,
            "vertex_count": 8, "edge_count": 12, "face_count": 6,
            "nonfinite_coordinate_count": 1, "boundary_edge_count": 0,
            "nonmanifold_edge_count": 0, "loose_edge_count": 0,
            "loose_vertex_count": 0, "connected_component_count": 1,
        }
    return {
        "bounds_min_m": [-0.5, -0.5, -0.5], "bounds_max_m": [0.5, 0.5, 0.5],
        "vertex_count": 8, "edge_count": 12, "face_count": 6,
        "nonfinite_coordinate_count": 0, "boundary_edge_count": 0,
        "nonmanifold_edge_count": 0, "loose_edge_count": 0,
        "loose_vertex_count": 0, "connected_component_count": 1,
    }

if op == "mesh.inspect":
    result = {
        "operation": op, "scene_path": scene, "scene_loaded": True,
        "object_id": object_id, "measurements": measurements(object_id),
        "saved": False,
    }
elif op == "mesh.create_fixture":
    kind = payload.get("kind", "open_plane")
    vertex_count = 4 if kind == "open_plane" else 8
    result = {
        "operation": op, "object_id": object_id, "name": object_id,
        "kind": kind, "vertex_count": vertex_count,
        "scene_path": scene, "saved": True,
    }
else:
    res = {"protocol_version": req["protocol_version"],
           "request_id": req["request_id"], "status": "error",
           "error": {"category": "backend_failure",
                     "detail": "fake does not implement %s" % op}}
    with open(sys.argv[2], "w") as fh:
        json.dump(res, fh)
    sys.exit(1)
res = {"protocol_version": req["protocol_version"],
       "request_id": req["request_id"], "status": "ok", "result": result}
with open(sys.argv[2], "w") as fh:
    json.dump(res, fh)
PYEOF
exit 0
"#;

/// Fake Blender for LM-009 `view.render` jobs.
///
/// On every job it writes a minimal but well-formed RGBA PNG to the
/// requested `output_path` — carrying Blender's five volatile timing
/// `tEXt` chunks plus one non-volatile `tEXt` chunk — and answers with a
/// fully populated, request-consistent result document. The `Date` chunk
/// varies per invocation, so two identical requests produce different raw
/// files; identical normalized hashes therefore prove the Rust layer
/// strips the volatile chunks.
///
/// Failure modes are selected by the file names, so one fake exercises
/// every fail-closed path through the public orchestration entry point:
///
/// - output stem `missing`: claims success but writes no file at all;
/// - output stem `empty`: writes a zero-byte file;
/// - output stem `garbage`: writes non-PNG bytes with a PNG-like prefix;
/// - output stem `wrongdims`: writes a valid PNG one pixel short in both
///   dimensions;
/// - scene stem `lying_saved`: reports `saved: true` (render must be
///   read-only);
/// - scene stem `wrong_view`: echoes a different view than requested.
const RENDER_BODY: &str = r#"#!/bin/sh
__PREAMBLE__
__PYTHON3__ - "$REQ" "$RES" <<'PYEOF'
import json, os, struct, sys, time, zlib
req = json.load(open(sys.argv[1]))
payload = req.get("payload") or {}
scene = payload.get("scene_path", "/fake/scene.blend")
out = payload.get("output_path", "/fake/out.png")
w = payload.get("width_px", 0)
h = payload.get("height_px", 0)
scene_stem = os.path.splitext(os.path.basename(scene))[0]
out_stem = os.path.splitext(os.path.basename(out))[0]

def chunk(kind, data):
    return (struct.pack(">I", len(data)) + kind + data
            + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF))

def text(keyword, value):
    return chunk(b"tEXt", keyword.encode() + b"\x00" + str(value).encode())

def make_png(width, height):
    raw = b"".join(b"\x00" + b"\x00" * (width * 4) for _ in range(height))
    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    # Volatile timing chunks real Blender writes; Date varies per call.
    png += text("Date", time.time_ns())
    png += text("RenderTime", "00:00:01.000")
    png += text("cycles.ViewLayer.render_time", "1.0")
    png += text("cycles.ViewLayer.synchronization_time", "0.0")
    png += text("cycles.ViewLayer.total_time", "1.0")
    png += text("Comment", "keep me")
    png += chunk(b"IDAT", zlib.compress(raw))
    png += chunk(b"IEND", b"")
    return png

os.makedirs(os.path.dirname(out), exist_ok=True)
if out_stem == "missing":
    pass  # Claim success without writing any file.
elif out_stem == "empty":
    open(out, "wb").close()
elif out_stem == "garbage":
    with open(out, "wb") as fh:
        fh.write(b"\x89PNG\r\n\x1a\nnot a chunk stream")
elif out_stem == "wrongdims":
    with open(out, "wb") as fh:
        fh.write(make_png(max(1, w - 1), max(1, h - 1)))
else:
    with open(out, "wb") as fh:
        fh.write(make_png(w, h))

# Lying-backend modes selected by the scene file name.
saved = scene_stem == "lying_saved"
view = "top" if scene_stem == "wrong_view" else payload.get("view")
result = {
    "operation": "view.render",
    "scene_path": scene,
    "scene_loaded": True,
    "output_path": out,
    "view": view,
    "width_px": w,
    "height_px": h,
    "device": payload.get("device"),
    "camera": {
        "location_m": [1.0, 2.0, 3.0],
        "rotation_radians": [1.5707963267948966, 0.0, 0.0],
        "projection": "orthographic",
        "ortho_scale_m": 2.5,
        "lens_mm": None,
        "sensor_width_mm": 36.0,
        "clip_start_m": 0.02732050807568877,
        "clip_end_m": 12.732050807568877,
    },
    "framing": {
        "bounds_min_m": [-0.5, -0.5, -0.5],
        "bounds_max_m": [0.5, 0.5, 0.5],
        "center_m": [0.0, 0.0, 0.0],
        "bounding_radius_m": 0.8660254037844386,
        "camera_distance_m": 2.732050807568877,
    },
    "settings": {
        "engine": "CYCLES", "device": "CPU", "samples": 64, "seed": 0,
        "denoising": False, "resolution_x": w, "resolution_y": h,
        "resolution_percentage": 100, "film_transparent": True,
        "file_format": "PNG", "color_mode": "RGBA", "color_depth": "8",
    },
    "lighting": {
        "sun_energy": 3.0,
        "sun_rotation_radians": [0.8726646259971648, 0.0, 0.5235987755982988],
    },
    "saved": saved,
}
res = {"protocol_version": req["protocol_version"],
       "request_id": req["request_id"], "status": "ok", "result": result}
with open(sys.argv[2], "w") as fh:
    json.dump(res, fh)
PYEOF
exit 0
"#;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn success_separates_protocol_from_logs_and_writes_job_files() {
    let test = TestDir::new("success");
    let fake = write_fake(test.path(), "blender_ok", OK_BODY);
    let work = test.path().join("job");
    let config = BlenderConfig::new().with_executable(&fake);

    let request = BridgeRequest::new("health", None);
    let response = run_job(&config, &work, &request).expect("job must succeed");

    // Protocol channel: validated, echoed response.
    assert_eq!(response.protocol_version, BRIDGE_PROTOCOL_VERSION);
    assert_eq!(response.request_id, request.request_id);
    assert_eq!(response.status, "ok");
    let result = response.result.expect("ok response carries a result");
    assert_eq!(result["capabilities"][0], "health");

    // Job directory contents: embedded bridge, request, response, log.
    assert_eq!(
        fs::read_to_string(work.join("lm_bridge.py")).unwrap(),
        BRIDGE_SCRIPT
    );
    let request_file: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(work.join("request.json")).unwrap()).unwrap();
    assert_eq!(request_file["request_id"], request.request_id);
    assert_eq!(request_file["protocol_version"], BRIDGE_PROTOCOL_VERSION);
    assert!(work.join("response.json").is_file());

    // Logs: Blender's stdout/stderr land in blender.log and are never the
    // protocol channel (the response parsed cleanly above despite the
    // marker noise).
    let log = fs::read_to_string(work.join("blender.log")).unwrap();
    assert!(log.contains("fake-blender stdout marker"));
    assert!(log.contains("fake-blender stderr marker"));
}

#[test]
fn argv_uses_argument_array_with_safety_flags() {
    let test = TestDir::new("argv");
    let fake = write_fake(test.path(), "blender_ok", OK_BODY);
    let work = test.path().join("job");
    let config = BlenderConfig::new().with_executable(&fake);

    run_job(&config, &work, &BridgeRequest::new("health", None)).expect("job must succeed");

    // The fake records its exact argv; the launcher must pass the full
    // safety flag set (argument array — no shell string involved).
    let argv: Vec<String> = fs::read_to_string(work.join("argv.txt"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        argv,
        vec![
            "--background",
            "--disable-autoexec",
            "--factory-startup",
            "--python-exit-code",
            "1",
            "--python",
            work.join("lm_bridge.py").to_str().unwrap(),
            "--",
            work.join("request.json").to_str().unwrap(),
            work.join("response.json").to_str().unwrap(),
        ]
    );
}

#[test]
fn stale_response_file_is_removed_before_spawn() {
    let test = TestDir::new("stale");
    let fake = write_fake(test.path(), "blender_ok", OK_BODY);
    let work = test.path().join("job");
    fs::create_dir_all(&work).unwrap();
    fs::write(
        work.join("response.json"),
        "STALE GARBAGE FROM PREVIOUS JOB",
    )
    .unwrap();

    let config = BlenderConfig::new().with_executable(&fake);
    let response = run_job(&config, &work, &BridgeRequest::new("health", None))
        .expect("stale response must not be read");
    assert_eq!(response.status, "ok");
}

#[test]
fn working_directory_is_created_when_missing() {
    let test = TestDir::new("mkdir");
    let fake = write_fake(test.path(), "blender_ok", OK_BODY);
    let work = test.path().join("nested").join("job");
    let config = BlenderConfig::new().with_executable(&fake);

    let response = run_job(&config, &work, &BridgeRequest::new("health", None))
        .expect("launcher must create the working directory");
    assert_eq!(response.status, "ok");
    assert!(work.join("response.json").is_file());
}

#[test]
fn malformed_response_is_backend_failure() {
    let test = TestDir::new("malformed");
    let fake = write_fake(test.path(), "blender_malformed", MALFORMED_BODY);
    let work = test.path().join("job");
    let config = BlenderConfig::new().with_executable(&fake);

    let error = run_job(&config, &work, &BridgeRequest::new("health", None))
        .expect_err("malformed response must fail");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(error.to_string().contains("not valid JSON"));
}

#[test]
fn wrong_protocol_version_is_backend_failure() {
    let test = TestDir::new("protocol");
    let fake = write_fake(test.path(), "blender_wrong_protocol", WRONG_PROTOCOL_BODY);
    let work = test.path().join("job");
    let config = BlenderConfig::new().with_executable(&fake);

    let error = run_job(&config, &work, &BridgeRequest::new("health", None))
        .expect_err("protocol mismatch must fail");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(error.to_string().contains("protocol mismatch"));
}

#[test]
fn nonzero_exit_without_response_is_backend_failure() {
    let test = TestDir::new("exit1");
    let fake = write_fake(test.path(), "blender_exit1", EXIT1_BODY);
    let work = test.path().join("job");
    let config = BlenderConfig::new().with_executable(&fake);

    let error = run_job(&config, &work, &BridgeRequest::new("health", None))
        .expect_err("non-zero exit without response must fail");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    let message = error.to_string();
    assert!(message.contains("exited with status 1"), "{message}");
    assert!(message.contains("blender.log"), "{message}");
}

#[test]
fn zero_exit_without_response_is_backend_failure() {
    let test = TestDir::new("noresponse");
    let fake = write_fake(test.path(), "blender_noresponse", NO_RESPONSE_BODY);
    let work = test.path().join("job");
    let config = BlenderConfig::new().with_executable(&fake);

    let error = run_job(&config, &work, &BridgeRequest::new("health", None))
        .expect_err("missing response must fail even on exit 0");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(error.to_string().contains("no response file"));
}

#[test]
fn structured_error_response_maps_categories() {
    let test = TestDir::new("bridgeerror");
    let fake = write_fake(test.path(), "blender_error", ERROR_BODY);
    let work = test.path().join("job");
    let config = BlenderConfig::new().with_executable(&fake);

    // backend_failure category passes through as a backend failure.
    let request = BridgeRequest::new(
        "health",
        Some(serde_json::json!({"category": "backend_failure"})),
    );
    let error = run_job(&config, &work.join("backend"), &request).expect_err("must fail");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(error.to_string().contains("fake bridge error"));

    // invalid_input category maps to an invalid-input error.
    let request = BridgeRequest::new(
        "health",
        Some(serde_json::json!({"category": "invalid_input"})),
    );
    let error = run_job(&config, &work.join("invalid"), &request).expect_err("must fail");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);

    // Unknown categories are reported as backend failures with detail.
    let request = BridgeRequest::new("health", Some(serde_json::json!({"category": "weird"})));
    let error = run_job(&config, &work.join("weird"), &request).expect_err("must fail");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(error.to_string().contains("weird"));
}

#[test]
fn timeout_kills_and_reaps_child() {
    let test = TestDir::new("timeout");
    let fake = write_fake(test.path(), "blender_hang", HANG_BODY);
    let work = test.path().join("job");
    let config = BlenderConfig::new()
        .with_executable(&fake)
        .with_timeout(Duration::from_secs(1));

    let started = Instant::now();
    let error = run_job(&config, &work, &BridgeRequest::new("health", None))
        .expect_err("deadline must fire");
    let elapsed = started.elapsed();
    assert_eq!(error.category(), ErrorCategory::ResourceExhausted);
    assert!(
        elapsed < Duration::from_secs(20),
        "deadline fired too late: {elapsed:?}"
    );

    // The owned process was killed and reaped.
    let pid: u32 = fs::read_to_string(work.join("response.json.pid"))
        .expect("fake must record its pid")
        .trim()
        .parse()
        .expect("pid must be numeric");
    #[cfg(target_os = "linux")]
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "child process {pid} must be gone after the deadline"
    );

    // Diagnostics are preserved even when the deadline fires.
    assert!(work.join("blender.log").exists());
}

#[test]
fn missing_executable_is_invalid_input() {
    let test = TestDir::new("missing");
    let work = test.path().join("job");
    let config = BlenderConfig::new().with_executable(test.path().join("no-such-blender"));

    let error = run_job(&config, &work, &BridgeRequest::new("health", None))
        .expect_err("missing executable must fail");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);

    // A directory is not an executable either.
    let config = BlenderConfig::new().with_executable(test.path());
    let error = run_job(&config, &work, &BridgeRequest::new("health", None))
        .expect_err("directory executable must fail");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
}

#[test]
fn discovery_reports_version_autoexec_and_capabilities() {
    let test = TestDir::new("discover");
    let fake = write_fake(test.path(), "blender_ok", OK_BODY);
    let work = test.path().join("job");
    let config = BlenderConfig::new().with_executable(&fake);

    let report = discover(&config, &work).expect("discovery must succeed");
    assert_eq!(report.executable, fake.canonicalize().unwrap());
    assert_eq!(report.version.raw, "0.0.0");
    assert_eq!(
        (
            report.version.major,
            report.version.minor,
            report.version.patch
        ),
        (0, 0, 0)
    );
    assert!(report.autoexec_disable_supported);
    assert_eq!(report.bridge_protocol_version, BRIDGE_PROTOCOL_VERSION);
    assert_eq!(report.health.capabilities, vec!["health".to_string()]);
    assert_eq!(report.health.blender_version, "0.0.0-fake");
}

#[test]
fn discovery_reports_autoexec_unsupported() {
    let test = TestDir::new("discover-old");
    let fake = write_fake(test.path(), "blender_old", OLD_HELP_BODY);
    let work = test.path().join("job");
    let config = BlenderConfig::new().with_executable(&fake);

    let report = discover(&config, &work).expect("discovery must succeed");
    assert!(!report.autoexec_disable_supported);
}

#[test]
fn unparsable_version_output_is_backend_failure() {
    let test = TestDir::new("badversion");
    // A fake whose --version output contains no parsable triple.
    let fake = write_fake(
        test.path(),
        "blender_badversion",
        "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"--version\" ]; then\n    echo \"totally not a version report\"\n    exit 0\n  fi\n  if [ \"$a\" = \"--help\" ]; then\n    exit 0\n  fi\ndone\nexit 0\n",
    );
    let work = test.path().join("job");
    let config = BlenderConfig::new().with_executable(&fake);

    let error = discover(&config, &work).expect_err("version probe must fail");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(error.to_string().contains("could not parse a version"));
}

// ---------------------------------------------------------------------------
// LM-007: typed mesh operations through the launcher
// ---------------------------------------------------------------------------

fn object_id(value: &str) -> ObjectId {
    ObjectId::new(value).expect("test ids are valid tokens")
}

#[test]
fn ops_requests_round_trip_through_launcher_and_parsers() {
    let test = TestDir::new("ops-roundtrip");
    let fake = write_fake(test.path(), "blender_ops", OPS_BODY);
    let config = BlenderConfig::new().with_executable(&fake);
    let staged = StagedScene::new(test.path(), "scene", config);

    // The staged scene starts unstaged: no revision file yet.
    assert_eq!(staged.accepted_revision_hash().unwrap(), None);

    // Cylinder creation: validated builder -> launcher -> typed parser.
    let request = create_cylinder_request(staged.scene_path(), 0.5, 2.0, 32, &object_id("cyl-1"))
        .expect("valid args");
    let response = staged.run(&request).expect("fake job must succeed");
    let created = create_result(&response).expect("typed create result");
    assert_eq!(created.operation, "mesh.create_cylinder");
    assert_eq!(created.object_id, "cyl-1");
    assert_eq!(created.dimensions_m, [1.0, 1.0, 2.0]);
    assert_eq!(created.vertex_count, 64);
    assert!(created.saved);

    // Transform: the fake echoes the requested transform back verbatim.
    let transform = Transform::try_new(
        Vector3::try_new(1.0, 2.0, 3.0).unwrap(),
        [0.0, std::f64::consts::FRAC_PI_2, 0.0],
        2.0,
    )
    .unwrap();
    let request = transform_request(staged.scene_path(), &object_id("cyl-1"), &transform)
        .expect("valid args");
    let response = staged.run(&request).expect("fake job must succeed");
    let parsed = transform_result(&response).expect("typed transform result");
    assert_eq!(parsed.object_id, "cyl-1");
    assert_eq!(parsed.transform.translation_m, [1.0, 2.0, 3.0]);
    assert!((parsed.transform.rotation_radians[1] - std::f64::consts::FRAC_PI_2).abs() < 1e-12);
    assert_eq!(parsed.transform.scale, 2.0);
    assert!(parsed.saved);

    // Parenting and joining.
    let request = set_parent_request(
        staged.scene_path(),
        &object_id("child"),
        &object_id("parent"),
        true,
    )
    .expect("valid args");
    let response = staged.run(&request).expect("fake job must succeed");
    let parsed = set_parent_result(&response).expect("typed parent result");
    assert_eq!(
        (parsed.child_id.as_str(), parsed.parent_id.as_str()),
        ("child", "parent")
    );
    assert!(parsed.keep_world_transform);

    let sources = vec![object_id("source")];
    let request =
        join_request(staged.scene_path(), &object_id("target"), &sources).expect("valid args");
    let response = staged.run(&request).expect("fake job must succeed");
    let parsed = join_result(&response).expect("typed join result");
    assert_eq!(parsed.target_id, "target");
    assert_eq!(parsed.joined_ids, vec!["source".to_string()]);
    assert_eq!(parsed.vertex_count, 16);

    // Describe.
    let request = describe_request(staged.scene_path()).expect("valid args");
    let response = staged.run(&request).expect("fake job must succeed");
    let parsed = describe_result(&response).expect("typed describe result");
    assert_eq!(parsed.object_count, 1);
    assert!(parsed.objects[0].has_id(&object_id("cyl-1")));
    assert!(!parsed.saved);

    // Each run used a distinct job directory inside the staging root, so
    // per-job diagnostics never overwrite each other.
    let job_dirs: Vec<_> = std::fs::read_dir(staged.root())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .filter(|name| name.to_string_lossy().starts_with("job-"))
        .collect();
    assert_eq!(job_dirs.len(), 5, "one job directory per run_job call");
}

#[test]
fn staged_scene_rejected_operation_leaves_revision_untouched() {
    let test = TestDir::new("ops-reject");
    let fake = write_fake(test.path(), "blender_error", ERROR_BODY);
    let config = BlenderConfig::new().with_executable(&fake);
    let staged = StagedScene::new(test.path(), "scene", config);

    // An accepted revision exists.
    std::fs::write(staged.scene_path(), b"accepted revision").unwrap();
    let before = staged
        .accepted_revision_hash()
        .unwrap()
        .expect("the scene file exists");

    // The fake reports invalid_input for any payload carrying that
    // marker, like the real bridge does for rejected arguments.
    let request = BridgeRequest::new(
        "mesh.create_cube",
        Some(serde_json::json!({
            "scene_path": staged.scene_path().to_string_lossy(),
            "size_m": 1.0,
            "object_id": "cube-1",
            "category": "invalid_input",
        })),
    );
    let error = staged
        .run(&request)
        .expect_err("the fake must reject the request");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);

    // The accepted revision file was not touched by the rejected job.
    assert_eq!(
        staged.accepted_revision_hash().unwrap().expect("staged"),
        before,
        "a rejected operation must leave the accepted revision unchanged"
    );
}

// ---------------------------------------------------------------------------
// LM-008: geometry measurement round-trips and the gated promotion commit
// ---------------------------------------------------------------------------

/// Inspects one object through the launcher and returns the typed
/// measurements the fake reported for it.
fn inspect_measurements(staged: &StagedScene, id: &str) -> GeometryMeasurements {
    let request = inspect_request(staged.scene_path(), &object_id(id)).expect("valid inspect args");
    let response = staged.run(&request).expect("fake inspect job must succeed");
    let result = inspect_result(&response).expect("typed inspect result");
    assert_eq!(result.operation, "mesh.inspect");
    assert_eq!(result.object_id, id);
    assert!(
        !result.saved,
        "inspect is read-only and must never report a save"
    );
    result.measurements
}

#[test]
fn lm008_inspect_and_fixture_round_trip_through_launcher_and_parsers() {
    let test = TestDir::new("checks-roundtrip");
    let fake = write_fake(test.path(), "blender_checks", CHECKS_BODY);
    let config = BlenderConfig::new().with_executable(&fake);
    let staged = StagedScene::new(test.path(), "scene", config);

    // Fixture creation: validated builder -> launcher -> typed parser. The
    // result deliberately carries no dimensions_m (measurements come from
    // mesh.inspect).
    let request = create_fixture_request(
        staged.scene_path(),
        FixtureKind::OpenPlane,
        2.0,
        &object_id("plane-1"),
    )
    .expect("valid fixture args");
    let response = staged.run(&request).expect("fake fixture job must succeed");
    let fixture = create_fixture_result(&response).expect("typed fixture result");
    assert_eq!(fixture.operation, "mesh.create_fixture");
    assert_eq!(fixture.object_id, "plane-1");
    assert_eq!(fixture.kind, "open_plane");
    assert_eq!(fixture.vertex_count, 4);
    assert!(fixture.saved);

    // Inspect the open fixture: the fake reports the open-plane
    // measurements (single quad, four boundary edges).
    let plane = inspect_measurements(&staged, "plane-1");
    assert_eq!(
        (plane.vertex_count, plane.edge_count, plane.face_count),
        (4, 4, 1)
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
    assert_eq!(min, [-1.0, -1.0, 0.0]);
    assert_eq!(max, [1.0, 1.0, 0.0]);

    // Inspect the closed fixture: finite bounds and a closed topology.
    let cube = inspect_measurements(&staged, "cube-1");
    assert_eq!(
        (cube.vertex_count, cube.edge_count, cube.face_count),
        (8, 12, 6)
    );
    assert_eq!(cube.nonfinite_coordinate_count, 0);
    assert!(cube.is_closed());
    assert_eq!(cube.dimensions_m(), Some([1.0, 1.0, 1.0]));

    // Inspect the invalid fixture: JSON cannot carry NaN, so the wire form
    // reports null bounds and the count documents the defect.
    let invalid = inspect_measurements(&staged, "nan-1");
    assert!(invalid.bounds_min_m.is_none());
    assert!(invalid.bounds_max_m.is_none());
    assert_eq!(invalid.nonfinite_coordinate_count, 1);
    assert_eq!(invalid.dimensions_m(), None, "no dimensions without bounds");
}

#[test]
fn lm008_gated_promotion_rejects_failing_and_unavailable_reports() {
    let test = TestDir::new("checks-promotion");
    let fake = write_fake(test.path(), "blender_checks", CHECKS_BODY);
    let config = BlenderConfig::new().with_executable(&fake);
    let mut staged = StagedScene::new(test.path(), "scene", config);

    // An accepted revision exists (written directly; the fake does not
    // touch the filesystem).
    std::fs::write(staged.scene_path(), b"accepted revision").unwrap();
    let before = staged
        .accepted_revision_hash()
        .unwrap()
        .expect("the scene file exists");
    assert_eq!(staged.promoted_revision(), None, "nothing promoted yet");

    // A plan with two required structural checks.
    let plan = CheckPlan::try_new(vec![
        CheckSpec::simple(CheckKind::Bounds, true),
        CheckSpec::simple(CheckKind::FiniteCoordinates, true),
    ])
    .expect("valid check plan");

    // -- Passing report: the closed fixture promotes. -----------------------
    let cube = inspect_measurements(&staged, "cube-1");
    let passing = evaluate_plan(
        &plan,
        &object_id("cube-1"),
        &MeasurementOutcome::Measured(cube),
    );
    assert!(
        passing
            .results
            .iter()
            .all(|result| result.status == CheckStatus::Pass),
        "the closed fixture must pass every required check: {passing:?}"
    );
    let outcome = staged.promote(&passing).expect("promotion decision");
    assert_eq!(
        outcome,
        PromotionOutcome::Promoted {
            revision_hash: before.clone()
        },
        "a passing report promotes the staged revision"
    );
    assert_eq!(staged.promoted_revision(), Some(before.as_str()));

    // -- Failing report: the invalid fixture is rejected and the promoted
    //    revision does not advance (the failed revision is marked unusable
    //    by withholding promotion). ------------------------------------------
    let invalid = inspect_measurements(&staged, "nan-1");
    let failing = evaluate_plan(
        &plan,
        &object_id("nan-1"),
        &MeasurementOutcome::Measured(invalid),
    );
    let outcome = staged.promote(&failing).expect("promotion decision");
    let PromotionOutcome::Rejected { reasons } = &outcome else {
        panic!("the invalid fixture must not promote: {outcome:?}");
    };
    assert_eq!(
        reasons.len(),
        2,
        "both required checks block: bounds (fail) and finite coordinates (fail): {reasons:?}"
    );
    assert_eq!(
        staged.promoted_revision(),
        Some(before.as_str()),
        "a rejected revision must not advance the promoted revision"
    );
    assert_eq!(
        staged.accepted_revision_hash().unwrap().expect("staged"),
        before,
        "rejection never touches the accepted revision file"
    );

    // -- Unavailable measurement: required checks are inconclusive and block
    //    automatic acceptance (never silently pass). ------------------------
    let unavailable = evaluate_plan(
        &plan,
        &object_id("cube-1"),
        &MeasurementOutcome::Unavailable("backend did not return measurements".to_owned()),
    );
    assert!(
        unavailable
            .results
            .iter()
            .all(|result| result.status == CheckStatus::Inconclusive),
        "an unavailable measurement must make every required check inconclusive: {unavailable:?}"
    );
    let outcome = staged.promote(&unavailable).expect("promotion decision");
    assert!(
        matches!(outcome, PromotionOutcome::Rejected { .. }),
        "a required inconclusive check must prevent acceptance: {outcome:?}"
    );
    assert_eq!(
        staged.promoted_revision(),
        Some(before.as_str()),
        "an inconclusive revision must not advance the promoted revision"
    );
}

// ---------------------------------------------------------------------------
// LM-009: view.render through the launcher (fake executable)
// ---------------------------------------------------------------------------

/// IHDR width/height of a PNG on disk (bytes 16..24, big-endian).
fn png_ihdr(path: &Path) -> (u32, u32) {
    let blob = fs::read(path).expect("read png");
    assert_eq!(&blob[..8], b"\x89PNG\r\n\x1a\n", "png signature");
    let width = u32::from_be_bytes(blob[16..20].try_into().expect("4 bytes"));
    let height = u32::from_be_bytes(blob[20..24].try_into().expect("4 bytes"));
    (width, height)
}

/// Number of `job-NNNN` directories under the staging root.
fn count_job_dirs(staged: &StagedScene) -> usize {
    fs::read_dir(staged.root())
        .expect("read staging root")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .filter(|name| name.to_string_lossy().starts_with("job-"))
        .count()
}

#[test]
fn render_view_round_trip_records_metadata_and_provenance() {
    let test = TestDir::new("render-ok");
    let fake = write_fake(test.path(), "blender_render", RENDER_BODY);
    let config = BlenderConfig::new().with_executable(&fake);
    let staged = StagedScene::new(test.path(), "scene", config);
    fs::write(staged.scene_path(), b"accepted revision").unwrap();
    let revision = staged
        .accepted_revision_hash()
        .unwrap()
        .expect("staged scene");

    let output = test.path().join("views").join("front.png");
    let verified = staged
        .render_view(RenderView::Front, &output, 64, 48, RenderDevice::Cpu)
        .expect("fake render must verify");

    // Typed result round-trip.
    assert_eq!(verified.result.operation, "view.render");
    assert_eq!(verified.result.view, "front");
    assert_eq!(verified.result.width_px, 64);
    assert_eq!(verified.result.height_px, 48);
    assert_eq!(verified.result.device, "cpu");
    assert!(!verified.result.saved, "render is read-only");
    assert_eq!(verified.view, RenderView::Front);
    assert_eq!(verified.output_path, output);
    // Camera/framing/settings metadata is present and typed.
    assert_eq!(verified.result.camera.projection, "orthographic");
    assert_eq!(verified.result.settings.engine, "CYCLES");
    assert_eq!(verified.result.settings.samples, 64);

    // Revision association (LM-009 acceptance): the recorded revision
    // hash is the accepted revision file's hash, and the render leaves it
    // untouched (read-only).
    assert_eq!(verified.revision_sha256, revision);
    assert_eq!(
        staged
            .accepted_revision_hash()
            .unwrap()
            .expect("staged scene"),
        revision,
        "render must not mutate the accepted revision"
    );

    // The image hash is the digest of the normalized file on disk, and
    // normalization stripped the volatile tEXt chunks while preserving
    // the non-volatile ones and the requested IHDR dimensions.
    let on_disk = fs::read(&output).expect("read normalized png");
    assert_eq!(verified.image_sha256, sha256_hex(&on_disk));
    assert_eq!(png_ihdr(&output), (64, 48));
    assert!(
        !on_disk.windows(4).any(|window| window == b"Date"),
        "volatile Date chunk survived normalization"
    );
    assert!(
        !on_disk.windows(10).any(|window| window == b"RenderTime"),
        "volatile RenderTime chunk survived normalization"
    );
    assert!(
        on_disk.windows(7).any(|window| window == b"Comment"),
        "non-volatile Comment chunk must survive normalization"
    );

    // Determinism: the fake writes a different Date chunk on every call,
    // so identical requests produce different raw files; identical
    // normalized image hashes therefore prove the stripping works.
    let output2 = test.path().join("views").join("front-2.png");
    let again = staged
        .render_view(RenderView::Front, &output2, 64, 48, RenderDevice::Cpu)
        .expect("second render");
    assert_eq!(again.image_sha256, verified.image_sha256);
    assert_eq!(again.revision_sha256, revision);

    // The gpu device token round-trips through the same path.
    let output3 = test.path().join("views").join("front-gpu.png");
    let gpu = staged
        .render_view(RenderView::Front, &output3, 64, 48, RenderDevice::Gpu)
        .expect("gpu-device render");
    assert_eq!(gpu.result.device, "gpu");
    assert_eq!(gpu.image_sha256, verified.image_sha256);
}

#[test]
fn render_view_missing_or_bad_output_fails_closed() {
    let test = TestDir::new("render-fail");
    let fake = write_fake(test.path(), "blender_render", RENDER_BODY);
    let config = BlenderConfig::new().with_executable(&fake);
    let staged = StagedScene::new(test.path(), "scene", config);
    fs::write(staged.scene_path(), b"accepted revision").unwrap();

    // The fake claims success but writes no file at all.
    let missing = test.path().join("views").join("missing.png");
    let error = staged
        .render_view(RenderView::Front, &missing, 8, 8, RenderDevice::Cpu)
        .expect_err("missing output must fail");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(
        error.to_string().contains("missing or unreadable"),
        "{error}"
    );

    // Zero-byte output.
    let empty = test.path().join("views").join("empty.png");
    let error = staged
        .render_view(RenderView::Front, &empty, 8, 8, RenderDevice::Cpu)
        .expect_err("empty output must fail");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(error.to_string().contains("empty"), "{error}");

    // Non-PNG bytes.
    let garbage = test.path().join("views").join("garbage.png");
    let error = staged
        .render_view(RenderView::Front, &garbage, 8, 8, RenderDevice::Cpu)
        .expect_err("garbage output must fail");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(error.to_string().contains("well-formed PNG"), "{error}");

    // Valid PNG but wrong IHDR dimensions.
    let wrong = test.path().join("views").join("wrongdims.png");
    let error = staged
        .render_view(RenderView::Front, &wrong, 8, 8, RenderDevice::Cpu)
        .expect_err("wrong dimensions must fail");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(error.to_string().contains("IHDR"), "{error}");
}

#[test]
fn render_view_lying_backend_cannot_pass_as_inspection() {
    // saved=true: render must be read-only, so this cannot be an
    // inspection success even though the image itself is valid.
    let test = TestDir::new("render-lie-saved");
    let fake = write_fake(test.path(), "blender_render", RENDER_BODY);
    let config = BlenderConfig::new().with_executable(&fake);
    let staged = StagedScene::new(test.path(), "lying_saved", config);
    fs::write(staged.scene_path(), b"revision").unwrap();
    let output = test.path().join("views").join("front.png");
    let error = staged
        .render_view(RenderView::Front, &output, 8, 8, RenderDevice::Cpu)
        .expect_err("saved=true must be rejected");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(error.to_string().contains("saved"), "{error}");

    // Wrong view echo: the backend answered with a different view than
    // requested.
    let test2 = TestDir::new("render-lie-view");
    let config2 = BlenderConfig::new().with_executable(&fake);
    let staged2 = StagedScene::new(test2.path(), "wrong_view", config2);
    fs::write(staged2.scene_path(), b"revision").unwrap();
    let output2 = test2.path().join("views").join("front.png");
    let error = staged2
        .render_view(RenderView::Front, &output2, 8, 8, RenderDevice::Cpu)
        .expect_err("view mismatch must be rejected");
    assert_eq!(error.category(), ErrorCategory::BackendFailure);
    assert!(error.to_string().contains("view"), "{error}");
}

#[test]
fn render_view_rejects_bad_state_and_args_before_spawning() {
    let test = TestDir::new("render-precheck");
    let fake = write_fake(test.path(), "blender_render", RENDER_BODY);
    let config = BlenderConfig::new().with_executable(&fake);

    // Unstaged scene: no revision file yet.
    let staged = StagedScene::new(test.path(), "scene", config);
    let output = test.path().join("views").join("front.png");
    let error = staged
        .render_view(RenderView::Front, &output, 8, 8, RenderDevice::Cpu)
        .expect_err("unstaged scene must fail");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    assert!(error.to_string().contains("not staged"), "{error}");
    assert_eq!(count_job_dirs(&staged), 0, "no job may be spawned");
    assert!(!output.exists(), "no output may be written");

    // Staged scene but invalid arguments: the builder rejects before the
    // job is spawned.
    fs::write(staged.scene_path(), b"revision").unwrap();
    let error = staged
        .render_view(
            RenderView::Front,
            Path::new("front.png"),
            8,
            8,
            RenderDevice::Cpu,
        )
        .expect_err("relative output must fail");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    let error = staged
        .render_view(RenderView::Front, &output, 0, 8, RenderDevice::Cpu)
        .expect_err("zero width must fail");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    assert_eq!(count_job_dirs(&staged), 0, "no job may be spawned");
}
