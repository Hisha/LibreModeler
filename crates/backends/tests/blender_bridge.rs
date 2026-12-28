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
    BRIDGE_PROTOCOL_VERSION, BRIDGE_SCRIPT, BlenderConfig, BridgeRequest, discover, run_job,
};
use libremodeler_core::ErrorCategory;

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
