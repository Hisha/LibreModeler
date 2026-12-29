//! LM-005 CLI integration tests (assignment.md acceptance criteria):
//!
//! - create and inspect a project through the CLI;
//! - reject illegal transitions (`run cancel` on terminal runs);
//! - machine-readable stdout parses as documented JSON while logs stay on
//!   stderr (structured output is never contaminated);
//! - a mock-backed run reaches completion and an explicit failure with
//!   persisted events readable through `run status`.
//!
//! Runs are set up in-process with the core engine and the LM-004 mock
//! adapter (LM-005 scope boundary: the CLI has no run-start command yet),
//! then observed exclusively through the built binary as a subprocess.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use libremodeler_backends::MockAdapter;
use libremodeler_core::backend::BackendAdapter;
use libremodeler_core::id::{ActionId, RevisionId, RunId};
use libremodeler_core::operations::OperationName;
use libremodeler_core::run::{PlannedAction, RunBudget, RunEngine};
use libremodeler_core::storage::ProjectStore;
use serde_json::{Value, json};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A unique temporary directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let mut path = std::env::temp_dir();
        path.push(format!(
            "libremodeler-lm005-cli-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn libremodeler() -> Command {
    Command::new(env!("CARGO_BIN_EXE_libremodeler"))
}

fn run_cli(args: &[&str]) -> Output {
    libremodeler()
        .args(args)
        .output()
        .expect("failed to run libremodeler")
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).expect("stdout is valid UTF-8")
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).expect("stderr is valid UTF-8")
}

/// Runs the CLI and parses its stdout as JSON (the documented structured
/// output channel). Fails the test if stdout is not one JSON value.
fn cli_json(args: &[&str]) -> (Option<i32>, Value, String) {
    let out = run_cli(args);
    let stdout = stdout_of(&out);
    let value: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("stdout is not documented JSON: {err}\nstdout: {stdout}"));
    (out.status.code(), value, stderr_of(&out))
}

fn assert_exit(out: &Output, expected: i32) {
    assert_eq!(
        out.status.code(),
        Some(expected),
        "expected exit {expected}, got {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        stdout_of(out),
        stderr_of(out)
    );
}

/// Creates a project through the CLI itself (acceptance criterion: the
/// CLI creates and inspects a project).
fn create_project(tag: &str) -> (TempDir, PathBuf) {
    let tmp = TempDir::new(tag);
    let root = tmp.path().join("project");
    let out = run_cli(&[
        "project",
        "init",
        "--project",
        root.to_str().unwrap(),
        "--id",
        "lm005-cli",
        "--name",
        "LM-005 CLI test",
    ]);
    assert_exit(&out, 0);
    let value: Value = serde_json::from_str(stdout_of(&out).trim()).expect("init JSON");
    assert_eq!(value["project_id"], json!("lm005-cli"));
    assert_eq!(value["name"], json!("LM-005 CLI test"));
    (tmp, root)
}

fn cylinder(action: &str, expected: Option<&str>) -> PlannedAction {
    PlannedAction::try_new(
        ActionId::new(action).unwrap(),
        OperationName::new("mesh.create_cylinder").unwrap(),
        None,
        json!({
            "radius_m": 0.03,
            "height_m": 0.01,
            "segments": 8,
            "object_id": format!("hub-{action}"),
        }),
        expected.map(|value| RevisionId::new(value).unwrap()),
    )
    .unwrap()
}

fn ready_mock() -> MockAdapter {
    let mut adapter = MockAdapter::new();
    adapter.initialize().expect("mock initializes");
    adapter
}

/// Drives a mock-backed run to completion inside `root`, mirroring the
/// LM-005 engine tests. Returns the run id.
fn drive_completed_run(root: &Path, run_id: &str) -> RunId {
    let store = ProjectStore::open(root).expect("open project");
    let run = RunId::new(run_id).unwrap();
    let mut adapter = ready_mock();
    let base = adapter.revision_id();
    let base_str = base.as_str().to_owned();
    let mut engine =
        RunEngine::create(&store, run.clone(), base, RunBudget::new()).expect("create run");
    engine
        .schedule(cylinder("act-1", Some(&base_str)))
        .expect("schedule first action");
    let second_expected = RevisionId::new("rev-000001").unwrap();
    engine
        .schedule(cylinder("act-2", Some(second_expected.as_str())))
        .expect("schedule second action");
    let registry = adapter.registry().clone();
    let outcome = engine
        .run_pending(&registry, &mut adapter)
        .expect("run completes");
    assert_eq!(outcome.actions_executed, 2);
    run
}

/// Creates a run in its initial (`prepared`) state without executing
/// anything, for cancellation tests.
fn create_idle_run(root: &Path, run_id: &str) -> RunId {
    let store = ProjectStore::open(root).expect("open project");
    let run = RunId::new(run_id).unwrap();
    let adapter = ready_mock();
    RunEngine::create(&store, run.clone(), adapter.revision_id(), RunBudget::new())
        .expect("create run");
    run
}

// ---------------------------------------------------------------------------
// project init / project validate
// ---------------------------------------------------------------------------

#[test]
fn project_init_then_validate_succeeds() {
    let (_tmp, root) = create_project("init-validate");
    let (code, value, stderr) =
        cli_json(&["project", "validate", "--project", root.to_str().unwrap()]);
    assert_eq!(code, Some(0));
    assert_eq!(value, json!({"valid": true}));
    assert!(stderr.is_empty(), "expected empty stderr, got: {stderr}");

    // Re-initializing is an operational error: JSON envelope on stdout,
    // diagnostic on stderr, exit 1.
    let out = run_cli(&["project", "init", "--project", root.to_str().unwrap()]);
    assert_exit(&out, 1);
    let envelope: Value =
        serde_json::from_str(stdout_of(&out).trim()).expect("error envelope parses");
    assert_eq!(envelope["category"], json!("invalid_input"));
    assert!(stderr_of(&out).contains("error:"));
}

#[test]
fn project_validate_reports_missing_project_as_json() {
    let tmp = TempDir::new("validate-missing");
    let missing = tmp.path().join("no-such-project");
    let (code, value, stderr) = cli_json(&[
        "project",
        "validate",
        "--project",
        missing.to_str().unwrap(),
    ]);
    assert_eq!(code, Some(1));
    assert_eq!(value["valid"], json!(false));
    assert_eq!(value["error"]["category"], json!("invalid_input"));
    // Logs (diagnostics) go to stderr only; stdout stays pure JSON.
    assert!(stderr.contains("error:"));
}

// ---------------------------------------------------------------------------
// backend inspect
// ---------------------------------------------------------------------------

#[test]
fn backend_inspect_lists_mock_and_rejects_unknown_id() {
    let (code, value, _) = cli_json(&["backend", "inspect"]);
    assert_eq!(code, Some(0));
    let backends = value["backends"].as_array().expect("backends array");
    assert_eq!(backends.len(), 1);
    assert_eq!(backends[0]["backend_id"], json!("mock"));
    // Every compiled-in backend at M0 is synthetic (DESIGN.md 8.3).
    assert_eq!(backends[0]["synthetic"], json!(true));
    let operations: Vec<&str> = backends[0]["capabilities"]
        .as_array()
        .expect("capabilities array")
        .iter()
        .map(|capability| capability["operation"].as_str().unwrap())
        .collect();
    assert!(operations.contains(&"mesh.create_cylinder"));

    let (code, value, _) = cli_json(&["backend", "inspect", "mock"]);
    assert_eq!(code, Some(0));
    assert_eq!(value["backend"]["backend_id"], json!("mock"));

    let (code, value, stderr) = cli_json(&["backend", "inspect", "nope"]);
    assert_eq!(code, Some(1));
    assert_eq!(value["error"]["category"], json!("invalid_input"));
    assert!(stderr.contains("error:"));
}

// ---------------------------------------------------------------------------
// run status: mock run reaching completion with persisted events
// ---------------------------------------------------------------------------

#[test]
fn run_status_reports_completed_mock_run_with_persisted_events() {
    let (_tmp, root) = create_project("status-complete");
    let run = drive_completed_run(&root, "run-cli-complete");
    let project = root.to_str().unwrap();
    let run_str = run.as_str();

    let (code, value, stderr) =
        cli_json(&["run", "status", "--project", project, "--run", run_str]);
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty(), "expected empty stderr, got: {stderr}");

    assert_eq!(value["run_id"], json!(run_str));
    assert_eq!(value["state"], json!("completed"));
    assert_eq!(value["actions_executed"], json!(2));
    assert_eq!(value["current_revision"], json!("rev-000002"));
    // Unbounded budgets render with explicit nulls (docs/cli.md).
    assert_eq!(value["budget"]["max_actions"], Value::Null);
    assert_eq!(value["budget"]["max_runtime_secs"], Value::Null);
    assert_eq!(value["cancellation_requested"], json!(false));

    // The persisted event stream is documented shape and contiguous.
    let events = value["events"].as_array().expect("events array");
    assert!(!events.is_empty());
    assert_eq!(
        events.len() as u64,
        value["last_event_seq"].as_u64().unwrap()
    );
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event["run_id"], json!(run_str));
        assert_eq!(event["seq"], json!(index as u64 + 1));
        assert!(event["kind"]["type"].is_string());
    }
    assert!(
        events
            .iter()
            .any(|event| event["kind"]["type"] == json!("state_changed")
                && event["kind"]["to"] == json!("completed"))
    );

    // Without --run the command summarizes every run in the project.
    let (code, value, _) = cli_json(&["run", "status", "--project", project]);
    assert_eq!(code, Some(0));
    let runs = value["runs"].as_array().expect("runs array");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["run_id"], json!(run_str));
    assert_eq!(runs[0]["state"], json!("completed"));
}

#[test]
fn run_status_reports_explicit_failure_with_persisted_events() {
    let (_tmp, root) = create_project("status-failed");
    let store = ProjectStore::open(&root).expect("open project");
    let run = RunId::new("run-cli-failed").unwrap();
    let mut adapter = ready_mock();
    adapter.fail_next_operation("mesh boolean produced an empty result");
    let base = adapter.revision_id();
    let mut engine =
        RunEngine::create(&store, run.clone(), base, RunBudget::new()).expect("create run");
    engine
        .schedule(cylinder("act-1", None))
        .expect("schedule action");
    let registry = adapter.registry().clone();
    let err = engine
        .run_pending(&registry, &mut adapter)
        .expect_err("run fails");
    assert_eq!(
        err.category(),
        libremodeler_core::error::ErrorCategory::BackendFailure
    );
    drop(engine);

    let (code, value, _) = cli_json(&[
        "run",
        "status",
        "--project",
        root.to_str().unwrap(),
        "--run",
        run.as_str(),
    ]);
    assert_eq!(code, Some(0));
    assert_eq!(value["state"], json!("failed"));
    let events = value["events"].as_array().expect("events array");
    assert!(
        events
            .iter()
            .any(|event| event["kind"]["type"] == json!("action_finished")
                && event["kind"]["status"] == json!("failed"))
    );
}

#[test]
fn run_status_missing_run_exits_one_with_json_envelope() {
    let (_tmp, root) = create_project("status-missing");
    let (code, value, stderr) = cli_json(&[
        "run",
        "status",
        "--project",
        root.to_str().unwrap(),
        "--run",
        "no-such-run",
    ]);
    assert_eq!(code, Some(1));
    assert!(value["category"].is_string());
    assert!(stderr.contains("error:"));
}

// ---------------------------------------------------------------------------
// run cancel: cancellation hook and illegal-transition rejection
// ---------------------------------------------------------------------------

#[test]
fn run_cancel_cancels_idle_run_and_is_idempotent() {
    let (_tmp, root) = create_project("cancel-idle");
    let run = create_idle_run(&root, "run-cli-cancel");
    let project = root.to_str().unwrap();
    let run_str = run.as_str();

    let (code, value, _) = cli_json(&["run", "cancel", "--project", project, "--run", run_str]);
    assert_eq!(code, Some(0));
    assert_eq!(value["state"], json!("cancelled"));
    assert_eq!(value["cancellation_requested"], json!(true));

    // Idempotent: cancelling an already-cancelled run stays cancelled.
    let (code, value, _) = cli_json(&["run", "cancel", "--project", project, "--run", run_str]);
    assert_eq!(code, Some(0));
    assert_eq!(value["state"], json!("cancelled"));

    // The persisted state reflects the cancellation.
    let (code, value, _) = cli_json(&["run", "status", "--project", project, "--run", run_str]);
    assert_eq!(code, Some(0));
    assert_eq!(value["state"], json!("cancelled"));
    assert_eq!(value["cancellation_requested"], json!(true));
}

#[test]
fn run_cancel_rejects_terminal_run_as_illegal_transition() {
    let (_tmp, root) = create_project("cancel-terminal");
    let run = drive_completed_run(&root, "run-cli-cancel-terminal");
    let (code, value, stderr) = cli_json(&[
        "run",
        "cancel",
        "--project",
        root.to_str().unwrap(),
        "--run",
        run.as_str(),
    ]);
    // Terminal states stick: cancelling a completed run is rejected.
    assert_eq!(code, Some(1));
    assert_eq!(value["category"], json!("invalid_input"));
    assert!(stderr.contains("error:"));

    // The run is still completed afterwards.
    let (_, value, _) = cli_json(&[
        "run",
        "status",
        "--project",
        root.to_str().unwrap(),
        "--run",
        run.as_str(),
    ]);
    assert_eq!(value["state"], json!("completed"));
}

// ---------------------------------------------------------------------------
// usage errors and help
// ---------------------------------------------------------------------------

#[test]
fn usage_errors_exit_two_with_empty_stdout() {
    let cases: &[&[&str]] = &[
        &["project", "bogus"],
        &["backend", "bogus"],
        &["run", "bogus"],
        &["run", "cancel"], // missing required --run
        &["run", "status", "--bogus", "x"],
        &["project", "init", "--id"], // flag without value
        // LM-010 `run workflow` flag validation (all fail before the
        // workflow touches the project or Blender, so these are hermetic).
        &["run", "workflow", "--fixture", "bogus"],
        &["run", "workflow", "--device", "tpu"],
        &["run", "workflow", "--size", "abc"],
        &["run", "workflow", "--width", "abc"],
        &["run", "workflow", "--height", "-3"],
        &["run", "workflow", "--bogus", "x"],
        &["run", "workflow", "extra"],
        &["run", "workflow", "--fixture"], // flag without value
    ];
    for args in cases {
        let out = run_cli(args);
        assert_exit(&out, 2);
        assert!(
            out.stdout.is_empty(),
            "usage error must keep stdout empty ({args:?}), got: {}",
            stdout_of(&out)
        );
        assert!(
            stderr_of(&out).contains("error:"),
            "usage error needs a stderr diagnostic ({args:?}), got: {}",
            stderr_of(&out)
        );
    }
}

#[test]
fn command_help_exits_zero_with_usage() {
    for args in [
        vec!["project", "--help"],
        vec!["backend", "--help"],
        vec!["run", "--help"],
        vec!["project", "init", "--help"],
        vec!["project", "validate", "--help"],
        vec!["backend", "inspect", "--help"],
        vec!["run", "status", "--help"],
        vec!["run", "cancel", "--help"],
        vec!["run", "workflow", "--help"],
    ] {
        let out = run_cli(&args);
        assert_exit(&out, 0);
        let stdout = stdout_of(&out);
        assert!(
            stdout.contains("Usage:"),
            "help for {args:?} missing usage: {stdout}"
        );
        assert!(stderr_of(&out).is_empty(), "help for {args:?} wrote stderr");
    }
}

// ---------------------------------------------------------------------------
// LM-010 `run workflow`: operational errors and the real-Blender happy path
// ---------------------------------------------------------------------------

/// Resolves the real Blender executable or skips the test loudly.
fn resolve_blender_or_skip() -> Option<PathBuf> {
    match libremodeler_backends::BlenderConfig::new().resolve_executable() {
        Ok(executable) => Some(executable),
        Err(error) => {
            eprintln!(
                "LM-010 SKIP: no Blender executable available on this machine \
                 ({error}); the real-Blender CLI workflow test did NOT run."
            );
            None
        }
    }
}

#[test]
fn workflow_missing_project_exits_one_with_json_envelope() {
    // An existing but uninitialized directory: the workflow must fail when it
    // opens the project — before resolving Blender or writing any run state.
    let tmp = TempDir::new("wf-noproject");
    let out = run_cli(&["run", "workflow", "--project", tmp.path().to_str().unwrap()]);
    assert_exit(&out, 1);
    let stdout = stdout_of(&out);
    let value: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("stdout is not documented JSON: {err}\nstdout: {stdout}"));
    assert_eq!(value["category"], json!("invalid_input"));
    assert!(
        value["detail"]
            .as_str()
            .is_some_and(|detail| !detail.is_empty()),
        "the envelope carries a non-empty detail"
    );
    assert!(
        stderr_of(&out).contains("error:"),
        "the operational error is also logged to stderr"
    );
}

#[test]
fn workflow_missing_blender_exits_one_with_json_envelope() {
    let (_tmp, root) = create_project("wf-noblender");
    // An explicit, nonexistent executable is reported clearly before any run
    // state is written (M1 exit evidence: "missing Blender reported clearly").
    // The path is bogus, so this stays hermetic regardless of any system
    // Blender.
    let out = run_cli(&[
        "run",
        "workflow",
        "--project",
        root.to_str().unwrap(),
        "--blender",
        "/nonexistent/lm010-blender-executable",
    ]);
    assert_exit(&out, 1);
    let stdout = stdout_of(&out);
    let value: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("stdout is not documented JSON: {err}\nstdout: {stdout}"));
    assert_eq!(value["category"], json!("invalid_input"));
    let detail = value["detail"].as_str().expect("detail is a string");
    assert!(
        detail.contains("executable"),
        "the error names the executable field: {detail}"
    );
    assert!(
        detail.contains("does not exist"),
        "the error says the path does not exist: {detail}"
    );
    // The project is untouched and still validates (no partial run/revision).
    let validate = run_cli(&["project", "validate", "--project", root.to_str().unwrap()]);
    assert_exit(&validate, 0);
}

#[test]
fn workflow_real_blender_end_to_end_via_cli() {
    let Some(executable) = resolve_blender_or_skip() else {
        return;
    };
    let (_tmp, root) = create_project("wf-real");
    // The documented command sequence (docs/workflow.md): initialize a
    // project, then run the deterministic workflow headlessly — no AI
    // provider. Small renders keep the CLI test fast.
    let out = run_cli(&[
        "run",
        "workflow",
        "--project",
        root.to_str().unwrap(),
        "--blender",
        executable.to_str().unwrap(),
        "--width",
        "96",
        "--height",
        "72",
    ]);
    assert_exit(&out, 0);
    let stdout = stdout_of(&out);
    let value: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("stdout is not documented JSON: {err}\nstdout: {stdout}"));
    // The report is the single stdout JSON document (progress logs are on
    // stderr).
    assert_eq!(value["outcome"], json!("accepted"));
    assert_eq!(value["run_id"], json!("run-000001"));
    assert_eq!(value["scene_reopened"], json!(true));
    let revision = &value["revision"];
    assert_eq!(revision["revision_id"], json!("rev-000001"));
    assert_eq!(revision["parent_revision"], Value::Null);
    assert!(
        revision["native_file_sha256"]
            .as_str()
            .is_some_and(|hash| hash.len() == 64),
        "the native file carries a SHA-256 digest"
    );
    let renders = revision["renders"].as_array().expect("renders is an array");
    assert_eq!(renders.len(), 7, "seven inspection views are rendered");
    assert!(
        stderr_of(&out).contains("workflow:"),
        "progress logs are written to stderr, not stdout"
    );
}
