//! LibreModeler command-line interface (LM-005; DESIGN.md 12.2).
//!
//! Deterministic headless commands: `project init`, `project validate`,
//! `backend inspect`, `run status`, `run cancel` and `run workflow` (the
//! LM-010 deterministic model → inspect → save vertical slice). Structured
//! results are written to stdout as JSON; diagnostics, logs and usage
//! errors go to stderr so structured output is never contaminated
//! (DESIGN.md 12.2).
//!
//! Exit codes: `0` success, `1` operational error (JSON error envelope on
//! stdout), `2` usage error (diagnostics on stderr, help reprinted).
//!
//! The full command reference, flag syntax and output shapes live in
//! `docs/cli.md`; the run lifecycle lives in `docs/run-state-machine.md`.

use std::path::PathBuf;
use std::process::ExitCode;

use libremodeler_backends::MockAdapter;
use libremodeler_backends::blender_ops::RenderDevice;
use libremodeler_backends::workflow::{WorkflowConfig, WorkflowFixture};
use libremodeler_core::backend::BackendAdapter;
use libremodeler_core::error::{ContractError, ErrorCategory};
use libremodeler_core::id::{ProjectId, RunId};
use libremodeler_core::run::{RunEngine, RunState};
use libremodeler_core::storage::{ProjectStore, StorageError};
use serde_json::{Value, json};

/// Exit code for operational errors (invalid project, missing run, ...).
const EXIT_OPERATIONAL_ERROR: u8 = 1;
/// Exit code reserved for usage errors (unknown or unexpected arguments).
const EXIT_USAGE_ERROR: u8 = 2;

fn main() -> ExitCode {
    run(&std::env::args().skip(1).collect::<Vec<String>>())
}

/// Handles CLI `args` (without the program name) and returns the exit code.
fn run(args: &[String]) -> ExitCode {
    let Some(first) = args.first() else {
        print!("{}", help_text());
        return ExitCode::SUCCESS;
    };

    match (first.as_str(), args.len()) {
        ("-h" | "--help", 1) => {
            print!("{}", help_text());
            ExitCode::SUCCESS
        }
        ("-V" | "--version", 1) => {
            println!("{}", libremodeler_core::describe());
            ExitCode::SUCCESS
        }
        ("project", _) => project_command(&args[1..]),
        ("backend", _) => backend_command(&args[1..]),
        ("run", _) => run_command(&args[1..]),
        _ => {
            eprintln!("error: unrecognized arguments: {}", args.join(" "));
            eprintln!();
            eprint!("{}", help_text());
            ExitCode::from(EXIT_USAGE_ERROR)
        }
    }
}

// ---------------------------------------------------------------------------
// Command families
// ---------------------------------------------------------------------------

/// Handles `libremodeler project <COMMAND> [ARGS]`.
fn project_command(args: &[String]) -> ExitCode {
    let help = family_help("project");
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help") => {
            print!("{help}");
            ExitCode::SUCCESS
        }
        Some("init") => with_help(&args[1..], &command_help("project", "init"), init_command),
        Some("validate") => with_help(
            &args[1..],
            &command_help("project", "validate"),
            validate_command,
        ),
        Some(other) => usage_error(&format!("unknown 'project' command: {other}"), &help),
    }
}

/// Handles `libremodeler backend <COMMAND> [ARGS]`.
fn backend_command(args: &[String]) -> ExitCode {
    let help = family_help("backend");
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help") => {
            print!("{help}");
            ExitCode::SUCCESS
        }
        Some("inspect") => with_help(
            &args[1..],
            &command_help("backend", "inspect"),
            inspect_command,
        ),
        Some(other) => usage_error(&format!("unknown 'backend' command: {other}"), &help),
    }
}

/// Handles `libremodeler run <COMMAND> [ARGS]`.
fn run_command(args: &[String]) -> ExitCode {
    let help = family_help("run");
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help") => {
            print!("{help}");
            ExitCode::SUCCESS
        }
        Some("status") => with_help(&args[1..], &command_help("run", "status"), status_command),
        Some("cancel") => with_help(&args[1..], &command_help("run", "cancel"), cancel_command),
        Some("workflow") => with_help(
            &args[1..],
            &command_help("run", "workflow"),
            workflow_command,
        ),
        Some(other) => usage_error(&format!("unknown 'run' command: {other}"), &help),
    }
}

/// Runs `command` unless its args request help (`-h`/`--help`), in which
/// case the command help is printed instead (exit 0).
fn with_help<F>(args: &[String], help: &str, command: F) -> ExitCode
where
    F: FnOnce(&[String]) -> ExitCode,
{
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{help}");
        return ExitCode::SUCCESS;
    }
    command(args)
}

// ---------------------------------------------------------------------------
// project init / project validate
// ---------------------------------------------------------------------------

/// `libremodeler project init [--project <path>] [--id <id>] [--name <name>]`
fn init_command(args: &[String]) -> ExitCode {
    let help = command_help("project", "init");
    let (flags, positional) = match parse_flags(args, &["project", "id", "name"]) {
        Ok(parsed) => parsed,
        Err(err) => return usage_error(&err, &help),
    };
    if let Some(extra) = positional.first() {
        return usage_error(&format!("unexpected argument '{extra}'"), &help);
    }

    let project = flag_path(&flags, "project");
    // Identifier and name default to the target directory's name.
    let resolved = std::fs::canonicalize(&project).unwrap_or_else(|_| project.clone());
    let dir_name = resolved
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "project".to_owned());
    let id = flag_value(&flags, "id").unwrap_or(&dir_name).to_owned();
    let name = flag_value(&flags, "name").unwrap_or(&dir_name).to_owned();

    let project_id = match ProjectId::new(&id) {
        Ok(value) => value,
        Err(err) => return operational(&envelope_for_contract(&err)),
    };
    match ProjectStore::init(&project, project_id, &name) {
        Ok(store) => {
            let root =
                std::fs::canonicalize(store.root()).unwrap_or_else(|_| store.root().to_path_buf());
            print_json(&json!({
                "project_id": store.project_id().as_str(),
                "name": store.manifest().name,
                "root": root,
            }));
            ExitCode::SUCCESS
        }
        Err(err) => operational(&envelope_for_storage(&err)),
    }
}

/// `libremodeler project validate [--project <path>]`
fn validate_command(args: &[String]) -> ExitCode {
    let help = command_help("project", "validate");
    let (flags, positional) = match parse_flags(args, &["project"]) {
        Ok(parsed) => parsed,
        Err(err) => return usage_error(&err, &help),
    };
    if let Some(extra) = positional.first() {
        return usage_error(&format!("unexpected argument '{extra}'"), &help);
    }

    let project = flag_path(&flags, "project");
    let store = match ProjectStore::open(&project) {
        Ok(store) => store,
        Err(err) => {
            return operational(&json!({
                "valid": false,
                "error": envelope_for_storage(&err),
            }));
        }
    };
    match store.validate() {
        Ok(()) => {
            print_json(&json!({"valid": true}));
            ExitCode::SUCCESS
        }
        Err(err) => operational(&json!({
            "valid": false,
            "error": envelope_for_storage(&err),
        })),
    }
}

// ---------------------------------------------------------------------------
// backend inspect
// ---------------------------------------------------------------------------

/// `libremodeler backend inspect [<id>]`
fn inspect_command(args: &[String]) -> ExitCode {
    let help = command_help("backend", "inspect");
    let (_flags, positional) = match parse_flags(args, &[]) {
        Ok(parsed) => parsed,
        Err(err) => return usage_error(&err, &help),
    };
    if positional.len() > 1 {
        return usage_error(&format!("unexpected argument '{}'", positional[1]), &help);
    }

    // The mock is the only compiled-in backend at M0; every output it can
    // produce is synthetic (DESIGN.md 8.3 scope boundary).
    let mock = MockAdapter::new();
    let mut entry = serde_json::to_value(mock.descriptor()).expect("descriptor serializes");
    entry
        .as_object_mut()
        .expect("descriptor is a JSON object")
        .insert("synthetic".to_owned(), json!(true));

    match positional.first() {
        None => {
            print_json(&json!({"backends": [entry]}));
            ExitCode::SUCCESS
        }
        Some(id) if id == "mock" => {
            print_json(&json!({"backend": entry}));
            ExitCode::SUCCESS
        }
        Some(id) => operational(&json!({
            "error": envelope(ErrorCategory::InvalidInput,
                format!("unknown backend '{id}'; known backends: mock")),
        })),
    }
}

// ---------------------------------------------------------------------------
// run status / run cancel
// ---------------------------------------------------------------------------

/// `libremodeler run status [--project <path>] [--run <id>]`
fn status_command(args: &[String]) -> ExitCode {
    let help = command_help("run", "status");
    let (flags, positional) = match parse_flags(args, &["project", "run"]) {
        Ok(parsed) => parsed,
        Err(err) => return usage_error(&err, &help),
    };
    if let Some(extra) = positional.first() {
        return usage_error(&format!("unexpected argument '{extra}'"), &help);
    }

    let project = flag_path(&flags, "project");
    let store = match ProjectStore::open(&project) {
        Ok(store) => store,
        Err(err) => return operational(&envelope_for_storage(&err)),
    };

    let Some(run) = flag_value(&flags, "run") else {
        // Without --run: summarize every run in the project.
        let runs = match store.runs() {
            Ok(runs) => runs,
            Err(err) => return operational(&envelope_for_storage(&err)),
        };
        let mut entries = Vec::new();
        for id in &runs {
            let state = match store.load_run_state(id) {
                Ok(state) => state,
                Err(err) => return operational(&envelope_for_storage(&err)),
            };
            entries.push(json!({
                "run_id": id.as_str(),
                "state": state.state,
                "actions_executed": state.actions_executed,
                "last_event_seq": state.last_event_seq,
            }));
        }
        print_json(&json!({"runs": entries}));
        return ExitCode::SUCCESS;
    };

    let run_id = match RunId::new(run) {
        Ok(value) => value,
        Err(err) => return operational(&envelope_for_contract(&err)),
    };
    let record = match store.load_run_record(&run_id) {
        Ok(record) => record,
        Err(err) => return operational(&envelope_for_storage(&err)),
    };
    let state = match store.load_run_state(&run_id) {
        Ok(state) => state,
        Err(err) => return operational(&envelope_for_storage(&err)),
    };
    let events = match store.run_events(&run_id) {
        Ok(events) => events,
        Err(err) => return operational(&envelope_for_storage(&err)),
    };
    let cancellation_requested = match store.run_cancellation_requested(&run_id) {
        Ok(value) => value,
        Err(err) => return operational(&envelope_for_storage(&err)),
    };

    print_json(&json!({
        "run_id": run_id.as_str(),
        "project_id": record.project_id.as_str(),
        "state": state.state,
        "base_revision": record.revision_id.as_str(),
        "current_revision": state.current_revision.as_ref().map(|revision| revision.as_str()),
        "actions_executed": state.actions_executed,
        // Budget limits render with explicit nulls when unbounded (the
        // interface shape, not a contract fixture; docs/cli.md).
        "budget": {
            "max_actions": state.budget.max_actions,
            "max_runtime_secs": state.budget.max_runtime_secs,
        },
        "last_event_seq": state.last_event_seq,
        "cancellation_requested": cancellation_requested,
        "events": events,
    }));
    ExitCode::SUCCESS
}

/// `libremodeler run cancel --project <path> --run <id>`
///
/// The externally visible cancellation hook (DESIGN.md 12.2): writes the
/// durable `cancel` marker — an executing runner observes it at its next
/// check point — and transitions the persisted run state to `cancelled`.
/// Idempotent on already-cancelled runs; rejected on other terminal states.
fn cancel_command(args: &[String]) -> ExitCode {
    let help = command_help("run", "cancel");
    let (flags, positional) = match parse_flags(args, &["project", "run"]) {
        Ok(parsed) => parsed,
        Err(err) => return usage_error(&err, &help),
    };
    if let Some(extra) = positional.first() {
        return usage_error(&format!("unexpected argument '{extra}'"), &help);
    }
    let Some(run) = flag_value(&flags, "run") else {
        return usage_error("missing required option '--run <run-id>'", &help);
    };

    let project = flag_path(&flags, "project");
    let store = match ProjectStore::open(&project) {
        Ok(store) => store,
        Err(err) => return operational(&envelope_for_storage(&err)),
    };
    let run_id = match RunId::new(run) {
        Ok(value) => value,
        Err(err) => return operational(&envelope_for_contract(&err)),
    };
    let mut engine = match RunEngine::load(&store, &run_id) {
        Ok(engine) => engine,
        Err(err) => return operational(&envelope_for_contract(&err)),
    };

    let current = engine.current_state();
    if current.is_terminal() {
        if current == RunState::Cancelled {
            // Idempotent: an already-cancelled run stays cancelled.
            let requested = match store.run_cancellation_requested(&run_id) {
                Ok(value) => value,
                Err(err) => return operational(&envelope_for_storage(&err)),
            };
            print_json(&json!({
                "run_id": run_id.as_str(),
                "state": RunState::Cancelled,
                "cancellation_requested": requested,
            }));
            return ExitCode::SUCCESS;
        }
        let label = serde_json::to_value(current)
            .expect("run state serializes")
            .as_str()
            .unwrap_or("unknown")
            .to_owned();
        return operational(&envelope(
            ErrorCategory::InvalidInput,
            format!("cannot cancel run in terminal state '{label}'"),
        ));
    }

    // Durable marker first: a runner executing this run in another process
    // observes the cancellation at its next check point.
    if let Err(err) = store.request_run_cancellation(&run_id) {
        return operational(&envelope_for_storage(&err));
    }
    engine.cancel();
    if let Err(err) = engine.transition(RunState::Cancelled) {
        return operational(&envelope_for_contract(&err));
    }
    print_json(&json!({
        "run_id": run_id.as_str(),
        "state": RunState::Cancelled,
        "cancellation_requested": true,
    }));
    ExitCode::SUCCESS
}

// ---------------------------------------------------------------------------
// run workflow
// ---------------------------------------------------------------------------

/// `libremodeler run workflow [--project <path>] [--blender <path>]
/// [--fixture <kind>] [--size <m>] [--width <px>] [--height <px>]
/// [--device <cpu|gpu>]`
///
/// The deterministic headless model → inspect → save workflow (LM-010;
/// DESIGN.md M1 vertical slice): builds a fixture with a staged Blender
/// operation, measures it, evaluates the check plan and promotes the
/// revision only when every required check passes. A rejected run leaves
/// the previous accepted revision unchanged. No AI provider is involved.
fn workflow_command(args: &[String]) -> ExitCode {
    let help = command_help("run", "workflow");
    let (flags, positional) = match parse_flags(
        args,
        &[
            "project", "blender", "fixture", "size", "width", "height", "device",
        ],
    ) {
        Ok(parsed) => parsed,
        Err(err) => return usage_error(&err, &help),
    };
    if let Some(extra) = positional.first() {
        return usage_error(&format!("unexpected argument '{extra}'"), &help);
    }

    let project = flag_path(&flags, "project");
    let mut config = WorkflowConfig::new(project);
    if let Some(blender) = flag_value(&flags, "blender") {
        config = config.with_blender(blender);
    }
    if let Some(fixture) = flag_value(&flags, "fixture") {
        match fixture.parse::<WorkflowFixture>() {
            Ok(value) => config = config.with_fixture(value),
            Err(err) => return usage_error(&err, &help),
        }
    }
    if let Some(size) = flag_value(&flags, "size") {
        match size.parse::<f64>() {
            Ok(value) => config = config.with_size(value),
            Err(_) => {
                return usage_error(
                    &format!("'--size' expects a number of meters, got '{size}'"),
                    &help,
                );
            }
        }
    }
    if let Some(width) = flag_value(&flags, "width") {
        match width.parse::<u32>() {
            Ok(value) => config.render_width_px = value,
            Err(_) => {
                return usage_error(
                    &format!("'--width' expects a pixel count, got '{width}'"),
                    &help,
                );
            }
        }
    }
    if let Some(height) = flag_value(&flags, "height") {
        match height.parse::<u32>() {
            Ok(value) => config.render_height_px = value,
            Err(_) => {
                return usage_error(
                    &format!("'--height' expects a pixel count, got '{height}'"),
                    &help,
                );
            }
        }
    }
    if let Some(device) = flag_value(&flags, "device") {
        match device {
            "cpu" => config.render_device = RenderDevice::Cpu,
            "gpu" => config.render_device = RenderDevice::Gpu,
            other => {
                return usage_error(
                    &format!("unknown device '{other}'; expected 'cpu' or 'gpu'"),
                    &help,
                );
            }
        }
    }

    // Progress logs go to stderr (inside the workflow); the structured
    // report is the single stdout JSON document. Both outcomes (accepted
    // and rejected) exit 0: a rejection is recorded evidence, not an
    // operational error.
    match libremodeler_backends::workflow::run(&config) {
        Ok(report) => {
            print_json(&serde_json::to_value(&report).expect("report serializes"));
            ExitCode::SUCCESS
        }
        Err(err) => operational(&envelope(err.category(), err.to_string())),
    }
}

// ---------------------------------------------------------------------------
// Argument parsing and output helpers
// ---------------------------------------------------------------------------

/// Parsed arguments: `--flag value` pairs plus positional arguments.
type ParsedArgs = (Vec<(String, String)>, Vec<String>);

/// Splits `args` into `--flag value` pairs and positional arguments.
///
/// Only flags listed in `known` are accepted; any other `--flag` or `-x`
/// token is a usage error. Flag values are taken verbatim (a value may
/// start with `-`).
fn parse_flags(args: &[String], known: &[&str]) -> Result<ParsedArgs, String> {
    let mut flags = Vec::new();
    let mut positional = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let token = &args[index];
        if let Some(flag) = token.strip_prefix("--") {
            if !known.contains(&flag) {
                return Err(format!("unknown option '--{flag}'"));
            }
            let value = args
                .get(index + 1)
                .ok_or_else(|| format!("option '--{flag}' requires a value"))?;
            flags.push((flag.to_owned(), value.clone()));
            index += 2;
        } else if token.len() > 1 && token.starts_with('-') {
            return Err(format!("unknown option '{token}'"));
        } else {
            positional.push(token.clone());
            index += 1;
        }
    }
    Ok((flags, positional))
}

/// Returns the value of `--name`, if present.
fn flag_value<'a>(flags: &'a [(String, String)], name: &str) -> Option<&'a str> {
    flags
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// Returns the `--project` path (default `.`).
fn flag_path(flags: &[(String, String)], name: &str) -> PathBuf {
    flag_value(flags, name)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Builds a structured error envelope (DESIGN.md 11.4 categories).
fn envelope(category: ErrorCategory, detail: impl Into<String>) -> Value {
    json!({"category": category, "detail": detail.into()})
}

fn envelope_for_storage(err: &StorageError) -> Value {
    envelope(err.category(), err.to_string())
}

fn envelope_for_contract(err: &ContractError) -> Value {
    envelope(err.category(), err.to_string())
}

/// Prints the JSON error envelope on stdout plus a diagnostic on stderr and
/// returns the operational exit code.
fn operational(envelope: &Value) -> ExitCode {
    let detail = envelope["detail"].as_str().unwrap_or("operational error");
    eprintln!("error: {detail}");
    print_json(envelope);
    ExitCode::from(EXIT_OPERATIONAL_ERROR)
}

/// Prints a usage error on stderr (plus help) and returns exit code 2;
/// stdout stays empty.
fn usage_error(detail: &str, help: &str) -> ExitCode {
    eprintln!("error: {detail}");
    eprintln!();
    eprint!("{help}");
    ExitCode::from(EXIT_USAGE_ERROR)
}

/// Prints a structured result as one JSON line on stdout — the only thing
/// this process writes to stdout (DESIGN.md 12.2).
fn print_json(value: &Value) {
    println!("{}", serde_json::to_string(value).expect("values are JSON"));
}

// ---------------------------------------------------------------------------
// Help text
// ---------------------------------------------------------------------------

/// Returns the top-level help text printed for `--help`, `-h`, no arguments
/// and usage errors.
fn help_text() -> String {
    format!(
        "{}
Local-first, vision-enabled 3D modeling and animation.
Status: early development (milestone M0); deterministic headless commands.

Usage:
  libremodeler [OPTIONS]
  libremodeler <COMMAND> [ARGS] [OPTIONS]

Commands:
  project init [--project <path>] [--id <id>] [--name <name>]
      Initialize a project; id/name default to the directory name
  project validate [--project <path>]
      Validate project storage and contract integrity
  backend inspect [<id>]
      List compiled-in backends, or inspect one by id
  run status [--project <path>] [--run <id>]
      Show run state, budget and persisted events
  run cancel --project <path> --run <id>
      Cancel a run (durable marker; idempotent)
  run workflow [OPTIONS]
      Deterministic headless model -> inspect -> save workflow (no AI)

Options:
  -h, --help      Print help
  -V, --version   Print version

Exit codes:
  0  success
  1  operational error (JSON error envelope on stdout)
  2  usage error (diagnostics on stderr)

Structured JSON results go to stdout; diagnostics and logs go to stderr.
See docs/cli.md for the full command reference and output shapes, and
docs/run-state-machine.md for the run lifecycle. See DESIGN.md for the
architecture and assignments/ for the roadmap.
",
        libremodeler_core::describe()
    )
}

/// Returns the help text for a command family (`project`, `backend`, `run`).
fn family_help(family: &str) -> String {
    match family {
        "project" => "Usage:
  libremodeler project <COMMAND>

Commands:
  init [OPTIONS]        Initialize a project in --project <path> (default '.')
  validate [OPTIONS]    Validate project storage and contract integrity

Options:
  -h, --help  Print this help

Run 'libremodeler project <COMMAND> --help' for command details.
"
        .to_owned(),
        "backend" => "Usage:
  libremodeler backend <COMMAND>

Commands:
  inspect [<id>]  List compiled-in backends, or inspect one by id

Options:
  -h, --help  Print this help

Run 'libremodeler backend inspect --help' for command details.
"
        .to_owned(),
        "run" => "Usage:
  libremodeler run <COMMAND>

Commands:
  status [OPTIONS]        Show run state, budget and persisted events
  cancel --run <id>       Cancel a run (durable marker; idempotent)
  workflow [OPTIONS]      Deterministic headless model -> inspect -> save

Options:
  -h, --help  Print this help

Run 'libremodeler run <COMMAND> --help' for command details.
"
        .to_owned(),
        _ => unreachable!("families are dispatched from fixed literals"),
    }
}

/// Returns the help text for one command, including its flag syntax and
/// output shape summary.
fn command_help(family: &str, command: &str) -> String {
    match (family, command) {
        ("project", "init") => "Usage:
  libremodeler project init [OPTIONS]

Options:
  --project <path>  Project root to initialize (default: '.')
  --id <id>         Project identifier (default: target directory name)
  --name <name>     Project name (default: target directory name)
  -h, --help        Print this help

Output (stdout JSON): {\"project_id\", \"name\", \"root\"}.
Exit codes: 0 created, 1 already initialized or invalid id/name, 2 usage.
"
        .to_owned(),
        ("project", "validate") => "Usage:
  libremodeler project validate [OPTIONS]

Options:
  --project <path>  Project root to validate (default: '.')
  -h, --help        Print this help

Output (stdout JSON): {\"valid\": true} or {\"valid\": false, \"error\": ...}.
Exit codes: 0 valid, 1 invalid or unreadable project, 2 usage.
"
        .to_owned(),
        ("backend", "inspect") => "Usage:
  libremodeler backend inspect [<id>]

Arguments:
  [<id>]  Backend id to inspect (default: list all compiled-in backends)

Output (stdout JSON): {\"backends\": [...]} or {\"backend\": {...}}.
Every compiled-in backend at M0 is the synthetic mock (DESIGN.md 8.3).
Exit codes: 0 known backend or list, 1 unknown backend id, 2 usage.
"
        .to_owned(),
        ("run", "status") => "Usage:
  libremodeler run status [OPTIONS]

Options:
  --project <path>  Project root (default: '.')
  --run <id>        Run to report (default: summarize all runs)
  -h, --help        Print this help

Output (stdout JSON): {\"runs\": [...]} or a single run object with state,
budget (explicit nulls), revision chain, cancellation flag and persisted
events. See docs/cli.md for the shapes.
Exit codes: 0 success, 1 missing project or run, 2 usage.
"
        .to_owned(),
        ("run", "cancel") => "Usage:
  libremodeler run cancel --project <path> --run <id>

Options:
  --project <path>  Project root (default: '.')
  --run <id>        Run to cancel (required)
  -h, --help        Print this help

Writes the durable cancellation marker and transitions the run to
'cancelled' from any non-terminal state. Idempotent on already-cancelled
runs; rejected on other terminal states.
Output (stdout JSON): {\"run_id\", \"state\", \"cancellation_requested\"}.
Exit codes: 0 cancelled (or already cancelled), 1 terminal/missing run,
2 usage.
"
        .to_owned(),
        ("run", "workflow") => "Usage:
  libremodeler run workflow [OPTIONS]

Options:
  --project <path>    Project root (default: '.')
  --blender <path>    Blender executable (default: resolve via the
                      LIBREMODELOR_BLENDER environment variable, then PATH)
  --fixture <kind>    Fixture to build: cube (default), open_plane,
                      nonfinite_cube
  --size <meters>     Fixture size in meters (default: 1.0)
  --width <pixels>    Inspection render width (default: 256)
  --height <pixels>   Inspection render height (default: 192)
  --device <cpu|gpu>  Render device (default: cpu)
  -h, --help          Print this help

Builds the fixture with a staged Blender operation, saves it, reopens and
measures it, evaluates the check plan (bounds, dimensions, finite
coordinates, manifold; self-intersection is a declared capability gap) and
promotes the revision only when every required check passes. A rejected run
copies/renders/saves nothing and leaves the previous accepted revision
unchanged. An accepted revision is materialized under revisions/<id>/ with
seven inspection renders. Writes runs/<run-id>/report.json. No AI provider
is involved (deterministic baseline).
Output (stdout JSON): the workflow report {\"outcome\", \"revision\",
\"measurements\", \"checks\", \"versions\", \"warnings\", ...}.
Exit codes: 0 accepted or rejected (recorded evidence), 1 operational
(missing project/Blender, bridge failure), 2 usage.
"
        .to_owned(),
        _ => unreachable!("commands are dispatched from fixed literals"),
    }
}
