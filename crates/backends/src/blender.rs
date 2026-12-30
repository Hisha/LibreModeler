//! Blender bridge launcher and discovery (LM-006; DESIGN.md 3.2, 8.2, 13).
//!
//! This module launches a controlled Blender background job that executes
//! the reviewed Python bridge ([`BRIDGE_SCRIPT`], embedded at build time
//! from `adapters/blender/lm_bridge.py`) and communicates with it through a
//! versioned file-based protocol. Design constraints enforced here:
//!
//! - **Argument arrays only** (DESIGN.md 13.1): the child process is built
//!   from a [`Command`] argument list; no shell string is ever constructed.
//! - **Minimal environment** (DESIGN.md 13.2): the child starts with
//!   [`Command::env_clear`] plus a small allowlist of variables.
//! - **Structured result channel separate from logs**: the response file is
//!   the only protocol channel. Blender's stdout/stderr are redirected to
//!   `blender.log` in the job directory and are never parsed as protocol
//!   data.
//! - **Auto-execution disabled**: every job passes `--disable-autoexec`,
//!   `--factory-startup` and `--python-exit-code 1` (Python exceptions exit
//!   0 by default in Blender, so the exit-code flag is mandatory for crash
//!   detection).
//! - **Timeouts and cleanup**: every job has a deadline; on expiry the child
//!   is killed and reaped, and its diagnostic log is preserved on disk.
//!
//! A subprocess with a restricted environment is *not* a security sandbox;
//! see `docs/blender-setup.md` for the documented isolation limits.

use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use libremodeler_core::ContractError;
use serde::{Deserialize, Serialize};

/// Protocol version spoken by this build's launcher and bridge.
pub const BRIDGE_PROTOCOL_VERSION: u32 = 1;

/// Operations the current bridge implements. This mirrors
/// `SUPPORTED_OPERATIONS` in `adapters/blender/lm_bridge.py` and is
/// documentation for callers: the bridge itself is the authority on which
/// operations it accepts, and reports unsupported ones as structured
/// errors. `health` is LM-006; the mesh/scene operations are LM-007;
/// `mesh.create_fixture` and `mesh.inspect` are LM-008; `material.assign`
/// is LM-019; `mesh.uv_unwrap` and `mesh.uv_validate` are LM-020;
/// `asset.export` and `asset.reimport` are LM-021.
pub const BRIDGE_OPERATIONS: [&str; 22] = [
    "health",
    "scene.describe",
    "mesh.create_cylinder",
    "mesh.create_cube",
    "mesh.create_sphere",
    "mesh.create_fixture",
    "mesh.inspect",
    "object.transform",
    "object.set_parent",
    "object.join",
    "mesh.boolean_union",
    "mesh.boolean_difference",
    "mesh.boolean_intersect",
    "mesh.bevel",
    "mesh.array",
    "object.apply_modifiers",
    "view.render",
    "material.assign",
    "mesh.uv_unwrap",
    "mesh.uv_validate",
    "asset.export",
    "asset.reimport",
];

/// The reviewed Python bridge, embedded at build time from
/// `adapters/blender/lm_bridge.py` (DESIGN.md 13.2: reviewed adapter code
/// is part of the application).
pub const BRIDGE_SCRIPT: &str = include_str!("../../../adapters/blender/lm_bridge.py");

/// Default deadline for a single Blender job.
pub const DEFAULT_JOB_TIMEOUT: Duration = Duration::from_secs(120);

/// Environment variables forwarded to backend jobs (DESIGN.md 13.2:
/// minimal environment). Everything else is cleared.
const ENV_ALLOWLIST: [&str; 9] = [
    "PATH",
    "HOME",
    "USERPROFILE",
    "SYSTEMROOT",
    "WINDIR",
    "TEMP",
    "TMP",
    "LANG",
    "LC_ALL",
];

/// Poll interval while waiting for a child process to finish.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Configuration for launching Blender jobs.
#[derive(Debug, Clone)]
pub struct BlenderConfig {
    /// Explicit Blender executable. When `None`, resolution falls back to
    /// the `LIBREMODELOR_BLENDER` environment variable and then to
    /// `blender` on `PATH` (see [`BlenderConfig::resolve_executable`]).
    pub executable: Option<PathBuf>,
    /// Deadline for a single job. On expiry the child is killed and reaped
    /// and the call fails with
    /// [`libremodeler_core::ErrorCategory::ResourceExhausted`].
    pub job_timeout: Duration,
}

impl Default for BlenderConfig {
    fn default() -> Self {
        Self {
            executable: None,
            job_timeout: DEFAULT_JOB_TIMEOUT,
        }
    }
}

impl BlenderConfig {
    /// Creates a configuration with defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets an explicit Blender executable.
    #[must_use]
    pub fn with_executable(mut self, executable: impl Into<PathBuf>) -> Self {
        self.executable = Some(executable.into());
        self
    }

    /// Sets the per-job deadline.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.job_timeout = timeout;
        self
    }

    /// Resolves the Blender executable.
    ///
    /// Resolution order:
    ///
    /// 1. [`BlenderConfig::executable`] when set.
    /// 2. The `LIBREMODELOR_BLENDER` environment variable (an empty value
    ///    counts as unset).
    /// 3. `blender` (or `blender.exe` on Windows) found on `PATH`.
    ///
    /// A configured or environment-provided path that does not resolve to
    /// an executable file fails with [`libremodeler_core::ErrorCategory::InvalidInput`]; the
    /// launcher never silently falls back from a misconfigured path.
    ///
    /// # Errors
    ///
    /// [`ContractError::InvalidField`] (`"executable"`) when no usable
    /// executable can be resolved, or when the configured/environment path
    /// is not an executable file.
    pub fn resolve_executable(&self) -> Result<PathBuf, ContractError> {
        resolve_with(|key| std::env::var_os(key), self.executable.as_ref())
    }
}

/// Resolves the executable against an injectable environment lookup.
///
/// `env_var` returns the value of an environment variable (`"PATH"` and
/// `"LIBREMODELOR_BLENDER"` are consulted); injecting it keeps the
/// resolution order testable without mutating process environment.
fn resolve_with(
    env_var: impl Fn(&str) -> Option<std::ffi::OsString>,
    executable: Option<&PathBuf>,
) -> Result<PathBuf, ContractError> {
    if let Some(path) = executable {
        return check_executable(path, "executable");
    }
    if let Some(value) = env_var("LIBREMODELOR_BLENDER")
        && !value.is_empty()
    {
        let path = PathBuf::from(value);
        return check_executable(&path, "LIBREMODELOR_BLENDER");
    }
    let path_var = env_var("PATH").unwrap_or_default();
    find_in_path("blender", &path_var).ok_or_else(|| {
        ContractError::invalid_field(
            "executable",
            "no Blender executable found; set BlenderConfig::executable, the \
             LIBREMODELOR_BLENDER environment variable, or put 'blender' on PATH",
        )
    })
}

/// Checks that `path` is an existing executable file and canonicalizes it.
fn check_executable(path: &Path, source: &str) -> Result<PathBuf, ContractError> {
    let canonical = path.canonicalize().map_err(|_| {
        ContractError::invalid_field(source, format!("does not exist: {}", path.display()))
    })?;
    if !canonical.is_file() {
        return Err(ContractError::invalid_field(
            source,
            format!("is not a regular file: {}", canonical.display()),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&canonical)
            .map_err(|error| {
                ContractError::invalid_field(
                    source,
                    format!("cannot stat {}: {error}", canonical.display()),
                )
            })?
            .permissions()
            .mode();
        if mode & 0o111 == 0 {
            return Err(ContractError::invalid_field(
                source,
                format!("is not executable: {}", canonical.display()),
            ));
        }
    }
    Ok(canonical)
}

/// Searches a `PATH`-style list for an executable named `name`.
///
/// On Windows, `name.exe` is preferred over `name`. Non-executable
/// matches (unix mode bits) are skipped.
fn find_in_path(name: &str, path_var: &std::ffi::OsStr) -> Option<PathBuf> {
    let candidates: Vec<String> = if cfg!(windows) {
        vec![format!("{name}.exe"), name.to_string()]
    } else {
        vec![name.to_string()]
    };
    for dir in std::env::split_paths(path_var) {
        for candidate in &candidates {
            let joined = dir.join(candidate);
            if !joined.is_file() {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let executable = std::fs::metadata(&joined)
                    .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false);
                if !executable {
                    continue;
                }
            }
            return Some(joined);
        }
    }
    None
}

/// A Blender version parsed from `blender --version` output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlenderVersion {
    /// Major version component.
    pub major: u32,
    /// Minor version component.
    pub minor: u32,
    /// Patch version component.
    pub patch: u32,
    /// The version string as found in the output (e.g. `"5.3.0"`).
    pub raw: String,
}

impl BlenderVersion {
    /// Parses the first `Blender <major>.<minor>.<patch>` occurrence in
    /// `output`. Returns `None` when no such triple is present.
    #[must_use]
    pub fn parse(output: &str) -> Option<Self> {
        let index = output.find("Blender")?;
        let rest = output[index + "Blender".len()..].trim_start();
        let version: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let mut parts = version.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next()?.parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            raw: version,
        })
    }
}

/// A bridge request (protocol v1). Serialized to `request.json` in the job
/// directory and consumed by the Python bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeRequest {
    /// Protocol version; must equal [`BRIDGE_PROTOCOL_VERSION`].
    pub protocol_version: u32,
    /// Unique request identifier echoed back by the bridge.
    pub request_id: String,
    /// Operation name; the bridge rejects unknown operations with a
    /// structured `invalid_input` error.
    pub operation: String,
    /// Optional operation payload (plain data; never code).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
}

impl BridgeRequest {
    /// Creates a request with the current protocol version and a freshly
    /// generated unique `request_id`.
    pub fn new(operation: impl Into<String>, payload: Option<serde_json::Value>) -> Self {
        Self {
            protocol_version: BRIDGE_PROTOCOL_VERSION,
            request_id: next_request_id(),
            operation: operation.into(),
            payload,
        }
    }
}

/// Generates a unique request identifier.
fn next_request_id() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("req-{nanos}-{}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// The structured error object carried by a failed bridge response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeError {
    /// Error category as reported by the bridge (e.g. `"invalid_input"`).
    pub category: String,
    /// Human-readable detail.
    pub detail: String,
}

/// A bridge response (protocol v1). Parsed from `response.json` in the job
/// directory; this file is the only protocol channel (Blender's own
/// stdout/stderr are diagnostics).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeResponse {
    /// Protocol version echoed by the bridge.
    pub protocol_version: u32,
    /// The request identifier this response answers.
    pub request_id: String,
    /// `"ok"` or `"error"`.
    pub status: String,
    /// Result document; present when `status == "ok"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// Error object; present when `status == "error"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<BridgeError>,
}

/// The typed result of a successful `health` operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthResult {
    /// Blender version string as reported by `bpy.app.version_string`.
    pub blender_version: String,
    /// Blender version components reported by `bpy.app.version`.
    pub blender_version_tuple: Vec<u32>,
    /// Python version as reported inside Blender.
    pub python_version: String,
    /// Capabilities reported by the bridge.
    pub capabilities: Vec<String>,
}

/// Discovery outcome: a reachable executable plus bridge compatibility.
///
/// A report that is returned at all means the health probe completed and
/// echoed protocol v1, i.e. the bridge is compatible; probe failures
/// surface as [`ContractError`] instead of a partial report.
#[derive(Debug, Clone)]
pub struct DiscoveryReport {
    /// Canonicalized Blender executable that was probed.
    pub executable: PathBuf,
    /// Version parsed from `blender --version`.
    pub version: BlenderVersion,
    /// Whether the executable's `--help` output lists `--disable-autoexec`
    /// (i.e. embedded script auto-execution can be disabled).
    pub autoexec_disable_supported: bool,
    /// Protocol version this build's launcher and bridge speak.
    pub bridge_protocol_version: u32,
    /// Typed health result from the probe job.
    pub health: HealthResult,
}

/// Validates a request before it is sent to a backend job.
fn validate_request(request: &BridgeRequest) -> Result<(), ContractError> {
    if request.protocol_version != BRIDGE_PROTOCOL_VERSION {
        return Err(ContractError::invalid_field(
            "protocol_version",
            format!(
                "this build speaks bridge protocol v{BRIDGE_PROTOCOL_VERSION}, \
                 got v{}",
                request.protocol_version
            ),
        ));
    }
    if request.request_id.is_empty() {
        return Err(ContractError::invalid_field(
            "request_id",
            "must not be empty",
        ));
    }
    if request.operation.is_empty() {
        return Err(ContractError::invalid_field(
            "operation",
            "must not be empty",
        ));
    }
    Ok(())
}

/// Maps a bridge-reported error onto a [`ContractError`].
fn map_bridge_error(error: Option<&BridgeError>) -> ContractError {
    match error {
        Some(error) => match error.category.as_str() {
            "invalid_input" => ContractError::invalid_field("bridge_request", error.detail.clone()),
            // LM-016: a capability the running Blender build lacks maps
            // to the typed missing-capability category; the detail (which
            // capability, which build) is preserved.
            "capability_gap" => ContractError::missing_capability(error.detail.clone()),
            // LM-016: degenerate or non-finite geometry from a difficult
            // input; the numerical diagnostics ride in the detail.
            "numerical_failure" => ContractError::backend_failure("blender", error.detail.clone()),
            "backend_failure" => ContractError::backend_failure("blender", error.detail.clone()),
            other => ContractError::backend_failure(
                "blender",
                format!("bridge reported error category '{other}': {}", error.detail),
            ),
        },
        None => ContractError::backend_failure(
            "blender",
            "bridge reported status 'error' without an error object",
        ),
    }
}

/// Validates the response envelope: protocol version, request id echo and
/// status/result/error consistency.
fn validate_response(
    response: &BridgeResponse,
    expected_request_id: &str,
) -> Result<(), ContractError> {
    if response.protocol_version != BRIDGE_PROTOCOL_VERSION {
        return Err(ContractError::backend_failure(
            "blender",
            format!(
                "bridge protocol mismatch: launcher speaks v{BRIDGE_PROTOCOL_VERSION}, \
                 response claims v{}",
                response.protocol_version
            ),
        ));
    }
    if response.request_id != expected_request_id {
        return Err(ContractError::backend_failure(
            "blender",
            format!(
                "response request_id mismatch: sent '{expected_request_id}', \
                 received '{}'",
                response.request_id
            ),
        ));
    }
    match response.status.as_str() {
        "ok" if response.result.is_none() => Err(ContractError::backend_failure(
            "blender",
            "bridge reported status 'ok' without a result",
        )),
        "error" if response.error.is_none() => Err(ContractError::backend_failure(
            "blender",
            "bridge reported status 'error' without an error object",
        )),
        "ok" | "error" => Ok(()),
        other => Err(ContractError::backend_failure(
            "blender",
            format!("unknown bridge status '{other}'"),
        )),
    }
}

/// Runs one bounded Blender job.
///
/// Writes the embedded bridge script and the request into `workdir`
/// (which the caller must keep job-specific), removes any stale
/// `response.json`, spawns Blender with the safety flags above, waits for
/// up to `config.job_timeout`, and returns the validated response.
///
/// # Errors
///
/// - [`libremodeler_core::ErrorCategory::InvalidInput`]: the request is invalid, no executable
///   can be resolved, or the working directory cannot be prepared.
/// - [`libremodeler_core::ErrorCategory::ResourceExhausted`]: the deadline expired; the child
///   was killed and reaped and its log is preserved in `workdir`.
/// - [`libremodeler_core::ErrorCategory::BackendFailure`]: spawn failed, the process exited
///   without a valid response, the response is malformed or its protocol
///   version does not match, or the bridge reported a structured error.
pub fn run_job(
    config: &BlenderConfig,
    workdir: &Path,
    request: &BridgeRequest,
) -> Result<BridgeResponse, ContractError> {
    validate_request(request)?;
    let executable = config.resolve_executable()?;

    std::fs::create_dir_all(workdir).map_err(|error| {
        ContractError::invalid_field(
            "working_directory",
            format!("cannot create {}: {error}", workdir.display()),
        )
    })?;

    let bridge_path = workdir.join("lm_bridge.py");
    let request_path = workdir.join("request.json");
    let response_path = workdir.join("response.json");
    let log_path = workdir.join("blender.log");

    std::fs::write(&bridge_path, BRIDGE_SCRIPT).map_err(|error| {
        ContractError::invalid_field(
            "working_directory",
            format!(
                "cannot write bridge script to {}: {error}",
                bridge_path.display()
            ),
        )
    })?;
    let request_json = serde_json::to_string(request).map_err(|error| {
        ContractError::internal_fault(format!("cannot serialize bridge request: {error}"))
    })?;
    std::fs::write(&request_path, request_json).map_err(|error| {
        ContractError::invalid_field(
            "working_directory",
            format!(
                "cannot write request to {}: {error}",
                request_path.display()
            ),
        )
    })?;
    // Remove any stale response so a previous job's document can never be
    // mistaken for this job's result.
    match std::fs::remove_file(&response_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(ContractError::invalid_field(
                "working_directory",
                format!(
                    "cannot remove stale response {}: {error}",
                    response_path.display()
                ),
            ));
        }
    }

    let log_file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&log_path)
        .map_err(|error| {
            ContractError::invalid_field(
                "working_directory",
                format!("cannot open log {}: {error}", log_path.display()),
            )
        })?;
    let stdout = log_file
        .try_clone()
        .map_err(|error| io_error("blender", "cannot duplicate log handle", error))?;

    let mut command = Command::new(&executable);
    command
        .arg("--background")
        .arg("--disable-autoexec")
        .arg("--factory-startup")
        .arg("--python-exit-code")
        .arg("1")
        .arg("--python")
        .arg(&bridge_path)
        .arg("--")
        .arg(&request_path)
        .arg(&response_path)
        .current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(log_file));
    apply_minimal_env(&mut command);

    let mut child = command.spawn().map_err(|error| {
        ContractError::backend_failure(
            "blender",
            format!("failed to spawn {}: {error}", executable.display()),
        )
    })?;

    let status = wait_with_deadline(&mut child, config.job_timeout, Some(workdir))?;

    // The response file is the only protocol channel; the log is diagnostics.
    let raw = std::fs::read_to_string(&response_path).map_err(|_| {
        no_valid_response(&status, &log_path, workdir, "no response file was written")
    })?;
    let response: BridgeResponse = serde_json::from_str(&raw).map_err(|error| {
        no_valid_response(
            &status,
            &log_path,
            workdir,
            &format!("response file is not valid JSON: {error}"),
        )
    })?;
    validate_response(&response, &request.request_id)?;

    match response.status.as_str() {
        "ok" => Ok(response),
        _ => Err(map_bridge_error(response.error.as_ref())),
    }
}

/// Builds the `backend_failure` error used when a job produced no usable
/// response document.
fn no_valid_response(
    status: &ExitStatus,
    log_path: &Path,
    workdir: &Path,
    detail: &str,
) -> ContractError {
    let exit = match status.code() {
        Some(code) => format!("blender exited with status {code}"),
        None => "blender was terminated by a signal".to_string(),
    };
    ContractError::backend_failure(
        "blender",
        format!(
            "{exit} without a valid bridge response ({detail}); job directory: {}, \
             diagnostics: {}",
            workdir.display(),
            log_path.display()
        ),
    )
}

/// Waits for `child` until `timeout` elapses.
///
/// On expiry the child is killed and reaped and
/// [`libremodeler_core::ErrorCategory::ResourceExhausted`] is returned. Diagnostic output has
/// already been redirected to a file by the caller, so nothing is lost.
fn wait_with_deadline(
    child: &mut Child,
    timeout: Duration,
    workdir: Option<&Path>,
) -> Result<ExitStatus, ContractError> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(error) => {
                // Never leave an owned process behind on a wait failure.
                let _ = child.kill();
                let _ = child.wait();
                return Err(ContractError::backend_failure(
                    "blender",
                    format!("failed to wait for job: {error}"),
                ));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait(); // reap; prevents a zombie
            let directory = workdir
                .map(|dir| format!("; job directory: {}", dir.display()))
                .unwrap_or_default();
            return Err(ContractError::resource_exhausted(format!(
                "blender job exceeded its {}s deadline and was killed{directory}",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Clears the child environment and forwards only [`ENV_ALLOWLIST`].
fn apply_minimal_env(command: &mut Command) {
    command.env_clear();
    for key in ENV_ALLOWLIST {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
}

/// Runs a short probe (`--version` or `--help`) and returns its captured
/// output (stdout and stderr merged into one log file).
///
/// Probes are read-only flag checks; their diagnostics are kept in a
/// temporary directory that is removed after the call.
fn run_probe(
    config: &BlenderConfig,
    executable: &Path,
    args: &[&str],
) -> Result<String, ContractError> {
    let executable = executable.canonicalize().map_err(|_| {
        ContractError::invalid_field(
            "executable",
            format!("does not exist: {}", executable.display()),
        )
    })?;

    static PROBE_COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let probe_dir = std::env::temp_dir().join(format!(
        "libremodeler-probe-{}-{}",
        nanos,
        PROBE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&probe_dir).map_err(|error| {
        io_error(
            "blender",
            &format!("cannot create probe directory {}", probe_dir.display()),
            error,
        )
    })?;
    let log_path = probe_dir.join("probe.log");

    let log_file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&log_path)
        .map_err(|error| {
            io_error(
                "blender",
                &format!("cannot open probe log {}", log_path.display()),
                error,
            )
        })?;
    let stdout = log_file
        .try_clone()
        .map_err(|error| io_error("blender", "cannot duplicate probe log handle", error))?;

    let mut command = Command::new(&executable);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(log_file));
    apply_minimal_env(&mut command);

    let mut child = command.spawn().map_err(|error| {
        ContractError::backend_failure(
            "blender",
            format!("failed to run probe {}: {error}", executable.display()),
        )
    })?;

    // Probe exit statuses are not enforced: some Blender versions return
    // non-zero for `--help`. The captured output is what matters; an
    // unparseable version or missing flag surfaces as an error later.
    let _ = wait_with_deadline(&mut child, config.job_timeout, Some(&probe_dir));

    let output = std::fs::read_to_string(&log_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&probe_dir);
    Ok(output)
}

/// Probes the executable's version via `blender --version`.
///
/// # Errors
///
/// [`libremodeler_core::ErrorCategory::BackendFailure`] when the output does not contain a
/// parsable `Blender <major>.<minor>.<patch>` triple.
pub fn probe_version(
    config: &BlenderConfig,
    executable: &Path,
) -> Result<BlenderVersion, ContractError> {
    let output = run_probe(config, executable, &["--version"])?;
    BlenderVersion::parse(&output).ok_or_else(|| {
        ContractError::backend_failure(
            "blender",
            format!(
                "could not parse a version from '{}' output: {}",
                executable.display(),
                truncate(&output, 300)
            ),
        )
    })
}

/// Probes whether the executable supports `--disable-autoexec` by
/// searching its `--help` output.
pub fn probe_autoexec_support(
    config: &BlenderConfig,
    executable: &Path,
) -> Result<bool, ContractError> {
    let output = run_probe(config, executable, &["--help"])?;
    Ok(output.contains("disable-autoexec"))
}

/// Runs discovery against the configured Blender executable.
///
/// Steps: resolve the executable, probe its version, probe auto-execution
/// support, then run one real `health` job through [`run_job`] in
/// `workdir` (which the caller must keep job-specific).
///
/// # Errors
///
/// Propagates the errors of each step; in particular a bridge that cannot
/// complete the health probe fails the whole discovery.
pub fn discover(config: &BlenderConfig, workdir: &Path) -> Result<DiscoveryReport, ContractError> {
    let executable = config.resolve_executable()?;
    let version = probe_version(config, &executable)?;
    let autoexec_disable_supported = probe_autoexec_support(config, &executable)?;
    let request = BridgeRequest::new("health", None);
    let response = run_job(config, workdir, &request)?;
    let health = health_result(&response)?;
    Ok(DiscoveryReport {
        executable,
        version,
        autoexec_disable_supported,
        bridge_protocol_version: BRIDGE_PROTOCOL_VERSION,
        health,
    })
}

/// Extracts and validates the typed health result from a response.
///
/// # Errors
///
/// [`libremodeler_core::ErrorCategory::BackendFailure`] when the result is missing or does
/// not match the typed health schema.
pub fn health_result(response: &BridgeResponse) -> Result<HealthResult, ContractError> {
    let value = response.result.as_ref().ok_or_else(|| {
        ContractError::backend_failure("blender", "health response without a result")
    })?;
    serde_json::from_value(value.clone()).map_err(|error| {
        ContractError::backend_failure("blender", format!("malformed health result: {error}"))
    })
}

/// Wraps an [`io::Error`] into a backend failure.
fn io_error(backend: &str, context: &str, error: io::Error) -> ContractError {
    ContractError::backend_failure(backend, format!("{context}: {error}"))
}

/// Truncates `text` to at most `max` characters for error messages.
fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let truncated: String = text.chars().take(max).collect();
    format!("{truncated}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use libremodeler_core::ErrorCategory;
    use std::sync::atomic::AtomicU32;

    static PATHDIR_COUNTER: AtomicU32 = AtomicU32::new(0);

    #[test]
    fn version_parse_accepts_standard_output() {
        let version = BlenderVersion::parse("Blender 5.3.0\nbuild date: 2026-11-10").unwrap();
        assert_eq!(
            version,
            BlenderVersion {
                major: 5,
                minor: 3,
                patch: 0,
                raw: "5.3.0".to_string(),
            }
        );
    }

    #[test]
    fn version_parse_accepts_banner_line() {
        let version =
            BlenderVersion::parse("Blender 4.2.1 (hash 02f0899d78e3 built 2026-01-01)").unwrap();
        assert_eq!((version.major, version.minor, version.patch), (4, 2, 1));
    }

    #[test]
    fn version_parse_rejects_malformed_output() {
        assert!(BlenderVersion::parse("no version here").is_none());
        assert!(BlenderVersion::parse("Blender 5.3").is_none());
        assert!(BlenderVersion::parse("Blender 5.3.0.1").is_none());
        assert!(BlenderVersion::parse("").is_none());
    }

    #[test]
    fn request_defaults_to_current_protocol_and_unique_ids() {
        let first = BridgeRequest::new("health", None);
        let second = BridgeRequest::new("health", None);
        assert_eq!(first.protocol_version, BRIDGE_PROTOCOL_VERSION);
        assert_ne!(first.request_id, second.request_id);
        assert!(!first.request_id.is_empty());
    }

    #[test]
    fn request_validation_rejects_bad_envelopes() {
        let mut request = BridgeRequest::new("health", None);
        assert!(validate_request(&request).is_ok());

        request.protocol_version = 99;
        assert_eq!(
            validate_request(&request).unwrap_err().category(),
            ErrorCategory::InvalidInput
        );

        let mut request = BridgeRequest::new("health", None);
        request.request_id = String::new();
        assert_eq!(
            validate_request(&request).unwrap_err().category(),
            ErrorCategory::InvalidInput
        );

        let mut request = BridgeRequest::new("health", None);
        request.operation = String::new();
        assert_eq!(
            validate_request(&request).unwrap_err().category(),
            ErrorCategory::InvalidInput
        );
    }

    #[test]
    fn bridge_error_mapping_covers_categories() {
        let mapped = map_bridge_error(Some(&BridgeError {
            category: "invalid_input".to_string(),
            detail: "bad request".to_string(),
        }));
        assert_eq!(mapped.category(), ErrorCategory::InvalidInput);

        let mapped = map_bridge_error(Some(&BridgeError {
            category: "backend_failure".to_string(),
            detail: "kaboom".to_string(),
        }));
        assert_eq!(mapped.category(), ErrorCategory::BackendFailure);

        let mapped = map_bridge_error(Some(&BridgeError {
            category: "something_else".to_string(),
            detail: "mystery".to_string(),
        }));
        assert_eq!(mapped.category(), ErrorCategory::BackendFailure);

        assert_eq!(
            map_bridge_error(None).category(),
            ErrorCategory::BackendFailure
        );
    }

    #[test]
    fn response_validation_checks_protocol_and_echo() {
        let response = BridgeResponse {
            protocol_version: 1,
            request_id: "req-1".to_string(),
            status: "ok".to_string(),
            result: Some(serde_json::json!({"capabilities": ["health"]})),
            error: None,
        };
        assert!(validate_response(&response, "req-1").is_ok());

        let wrong_protocol = BridgeResponse {
            protocol_version: 99,
            ..response.clone()
        };
        let error = validate_response(&wrong_protocol, "req-1").unwrap_err();
        assert_eq!(error.category(), ErrorCategory::BackendFailure);
        assert!(error.to_string().contains("protocol mismatch"));

        let wrong_echo = BridgeResponse {
            request_id: "req-2".to_string(),
            ..response
        };
        let error = validate_response(&wrong_echo, "req-1").unwrap_err();
        assert_eq!(error.category(), ErrorCategory::BackendFailure);
        assert!(error.to_string().contains("request_id mismatch"));

        let ok_without_result = BridgeResponse {
            protocol_version: 1,
            request_id: "req-1".to_string(),
            status: "ok".to_string(),
            result: None,
            error: None,
        };
        assert_eq!(
            validate_response(&ok_without_result, "req-1")
                .unwrap_err()
                .category(),
            ErrorCategory::BackendFailure
        );

        let unknown_status = BridgeResponse {
            protocol_version: 1,
            request_id: "req-1".to_string(),
            status: "maybe".to_string(),
            result: None,
            error: None,
        };
        assert_eq!(
            validate_response(&unknown_status, "req-1")
                .unwrap_err()
                .category(),
            ErrorCategory::BackendFailure
        );
    }

    #[test]
    fn health_result_requires_typed_schema() {
        let good = BridgeResponse {
            protocol_version: 1,
            request_id: "req-1".to_string(),
            status: "ok".to_string(),
            result: Some(serde_json::json!({
                "blender_version": "5.3.0",
                "blender_version_tuple": [5, 3, 0],
                "python_version": "3.11.0",
                "capabilities": ["health"],
            })),
            error: None,
        };
        let parsed = health_result(&good).unwrap();
        assert_eq!(parsed.blender_version, "5.3.0");
        assert_eq!(parsed.capabilities, vec!["health".to_string()]);

        let missing = BridgeResponse {
            result: None,
            ..good
        };
        assert_eq!(
            health_result(&missing).unwrap_err().category(),
            ErrorCategory::BackendFailure
        );

        let malformed = BridgeResponse {
            result: Some(serde_json::json!({"blender_version": 5})),
            ..missing
        };
        assert_eq!(
            health_result(&malformed).unwrap_err().category(),
            ErrorCategory::BackendFailure
        );
    }

    #[test]
    fn truncate_respects_limit() {
        assert_eq!(truncate("abc", 5), "abc");
        let truncated = truncate("abcdef", 3);
        assert_eq!(truncated.chars().count(), 4); // 3 chars + ellipsis
        assert!(truncated.starts_with("abc"));
    }

    /// Creates a unique temporary executable file for resolution tests.
    fn temp_executable(tag: &str) -> PathBuf {
        let unique = std::env::temp_dir().join(format!(
            "lm006-resolve-{}-{tag}-{}",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&unique, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&unique, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        unique.canonicalize().unwrap()
    }

    static TEMP_FILE_COUNTER: AtomicU32 = AtomicU32::new(0);

    fn env_from<'a>(
        blender: Option<&'a str>,
        path_dirs: &[&'a Path],
    ) -> impl Fn(&str) -> Option<std::ffi::OsString> + 'a {
        let joined =
            std::env::join_paths(path_dirs.iter().map(|dir| dir.as_os_str().to_os_string()))
                .unwrap();
        move |key| match key {
            "LIBREMODELOR_BLENDER" => blender.map(std::ffi::OsString::from),
            "PATH" => Some(joined.clone()),
            _ => None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn resolution_order_is_explicit_then_env_then_path() {
        let explicit = temp_executable("explicit");
        let from_env = temp_executable("env");
        let from_path = temp_executable("path");
        let from_env_str = from_env.to_string_lossy().into_owned();
        // The file on PATH must be named `blender` for the fallback to find
        // it; copy one into a dedicated directory.
        let path_only_dir = std::env::temp_dir().join(format!(
            "lm006-resolve-pathdir-{}-{}",
            std::process::id(),
            PATHDIR_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path_only_dir).unwrap();
        let path_blender = path_only_dir.join("blender");
        std::fs::copy(&from_path, &path_blender).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path_blender, std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }

        // 1. Explicit config wins over the environment variable.
        let env = env_from(Some(&from_env_str), &[path_only_dir.as_path()]);
        let resolved = resolve_with(env, Some(&explicit)).unwrap();
        assert_eq!(resolved, explicit);

        // 2. Environment variable is used when no explicit executable.
        let env = env_from(Some(&from_env_str), &[path_only_dir.as_path()]);
        let resolved = resolve_with(env, None).unwrap();
        assert_eq!(resolved, from_env);

        // 3. An environment path that does not exist fails loudly (no
        //    silent fallback to PATH).
        let missing = path_only_dir.join("definitely-not-blender");
        let missing_str = missing.to_string_lossy().into_owned();
        let env = env_from(Some(&missing_str), &[path_only_dir.as_path()]);
        let error = resolve_with(env, None).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);

        // 4. Empty environment value counts as unset: PATH fallback.
        let env = env_from(Some(""), &[path_only_dir.as_path()]);
        let resolved = resolve_with(env, None).unwrap();
        assert_eq!(resolved, path_blender.canonicalize().unwrap());

        // 5. Nothing configured and nothing on PATH: InvalidInput.
        let env = env_from(None, &[]);
        let error = resolve_with(env, None).unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert!(error.to_string().contains("LIBREMODELOR_BLENDER"));

        let _ = std::fs::remove_dir_all(&path_only_dir);
        let _ = std::fs::remove_file(&explicit);
        let _ = std::fs::remove_file(&from_env);
        let _ = std::fs::remove_file(&from_path);
    }

    #[cfg(unix)]
    #[test]
    fn check_executable_rejects_directories_and_non_executables() {
        let dir = std::env::temp_dir().join(format!("lm006-resolve-dir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let error = check_executable(&dir, "executable").unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);

        let plain = dir.join("plain.txt");
        std::fs::write(&plain, "data").unwrap();
        let error = check_executable(&plain, "executable").unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);

        let missing = dir.join("missing");
        let error = check_executable(&missing, "executable").unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn find_in_path_skips_non_executable_matches() {
        let dir = std::env::temp_dir().join(format!("lm006-resolve-find-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path_var = std::env::join_paths([dir.as_os_str()]).unwrap();

        // A directory named `blender` must not match.
        std::fs::create_dir_all(dir.join("blender")).unwrap();
        assert!(find_in_path("blender", &path_var).is_none());
        std::fs::remove_dir(dir.join("blender")).unwrap();

        // A non-executable file named `blender` must not match.
        std::fs::write(dir.join("blender"), "#!/bin/sh\n").unwrap();
        assert!(find_in_path("blender", &path_var).is_none());

        // An executable file matches.
        std::fs::write(dir.join("blender"), "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join("blender"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let found = find_in_path("blender", &path_var).unwrap();
        assert_eq!(found, dir.join("blender"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn map_bridge_error_preserves_lm016_categories() {
        // LM-016: a capability gap maps to the typed missing-capability
        // category; the detail names the missing capability.
        let error = map_bridge_error(Some(&BridgeError {
            category: "capability_gap".to_string(),
            detail: "boolean solver EXACT is not available".to_string(),
        }));
        assert_eq!(error.category(), ErrorCategory::MissingCapability);
        assert!(error.to_string().contains("boolean solver EXACT"));

        // LM-016: numerical failure maps to backend failure and keeps the
        // numerical diagnostics in the detail.
        let error = map_bridge_error(Some(&BridgeError {
            category: "numerical_failure".to_string(),
            detail: "mesh.boolean_union produced 6 non-finite coordinate component(s)".to_string(),
        }));
        assert_eq!(error.category(), ErrorCategory::BackendFailure);
        assert!(error.to_string().contains("non-finite"));

        // Existing categories keep their mappings.
        let error = map_bridge_error(Some(&BridgeError {
            category: "invalid_input".to_string(),
            detail: "object_id 'c' not found".to_string(),
        }));
        assert_eq!(error.category(), ErrorCategory::InvalidInput);

        let error = map_bridge_error(Some(&BridgeError {
            category: "backend_failure".to_string(),
            detail: "join operator returned {'CANCELLED'}".to_string(),
        }));
        assert_eq!(error.category(), ErrorCategory::BackendFailure);

        // Unknown categories are backend failures that name the category.
        let error = map_bridge_error(Some(&BridgeError {
            category: "weird".to_string(),
            detail: "x".to_string(),
        }));
        assert_eq!(error.category(), ErrorCategory::BackendFailure);
        assert!(error.to_string().contains("weird"));

        // No error object at all.
        let error = map_bridge_error(None);
        assert_eq!(error.category(), ErrorCategory::BackendFailure);
    }
}
