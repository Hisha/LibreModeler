//! CLI behavior tests.
//!
//! These run the built binary as a subprocess and assert exact exit codes
//! with stdout and stderr captured separately.

use std::process::Command;

fn libremodeler() -> Command {
    Command::new(env!("CARGO_BIN_EXE_libremodeler"))
}

fn stdout_of(out: &std::process::Output) -> String {
    String::from_utf8(out.stdout.clone()).expect("stdout is not valid UTF-8")
}

fn stderr_of(out: &std::process::Output) -> String {
    String::from_utf8(out.stderr.clone()).expect("stderr is not valid UTF-8")
}

#[test]
fn no_arguments_prints_help_and_exits_zero() {
    let out = libremodeler().output().expect("failed to run libremodeler");
    assert!(
        out.status.success(),
        "expected exit code 0, got {:?}",
        out.status.code()
    );
    let stdout = stdout_of(&out);
    assert!(
        stdout.contains("Usage:"),
        "help text missing from stdout: {stdout}"
    );
    assert!(
        stderr_of(&out).is_empty(),
        "expected empty stderr, got: {}",
        stderr_of(&out)
    );
}

#[test]
fn help_flags_print_help_and_exit_zero() {
    for flag in ["-h", "--help"] {
        let out = libremodeler()
            .arg(flag)
            .output()
            .expect("failed to run libremodeler");
        assert!(
            out.status.success(),
            "flag {flag}: expected exit code 0, got {:?}",
            out.status.code()
        );
        let stdout = stdout_of(&out);
        assert!(
            stdout.contains("Usage:"),
            "flag {flag}: missing usage: {stdout}"
        );
        assert!(
            stdout.contains("-V, --version"),
            "flag {flag}: missing options list: {stdout}"
        );
        assert!(
            stderr_of(&out).is_empty(),
            "flag {flag}: expected empty stderr, got: {}",
            stderr_of(&out)
        );
    }
}

#[test]
fn version_flags_print_version_and_exit_zero() {
    for flag in ["-V", "--version"] {
        let out = libremodeler()
            .arg(flag)
            .output()
            .expect("failed to run libremodeler");
        assert!(
            out.status.success(),
            "flag {flag}: expected exit code 0, got {:?}",
            out.status.code()
        );
        let stdout = stdout_of(&out);
        assert!(
            stdout.contains("LibreModeler"),
            "flag {flag}: missing app name: {stdout}"
        );
        assert!(
            stdout.contains(env!("CARGO_PKG_VERSION")),
            "flag {flag}: missing version: {stdout}"
        );
        assert!(
            stderr_of(&out).is_empty(),
            "flag {flag}: expected empty stderr, got: {}",
            stderr_of(&out)
        );
    }
}

#[test]
fn unknown_argument_exits_two_with_error_on_stderr() {
    let out = libremodeler()
        .arg("--nope")
        .output()
        .expect("failed to run libremodeler");
    assert_eq!(
        out.status.code(),
        Some(2),
        "expected usage exit code 2, got {:?}",
        out.status.code()
    );
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("error:"),
        "expected error diagnostic on stderr, got: {stderr}"
    );
    assert!(
        stderr.contains("--nope"),
        "expected offending argument echoed on stderr, got: {stderr}"
    );
    assert!(
        out.stdout.is_empty(),
        "expected empty stdout on usage error, got: {}",
        stdout_of(&out)
    );
}

#[test]
fn extra_arguments_are_rejected() {
    let out = libremodeler()
        .args(["--version", "extra"])
        .output()
        .expect("failed to run libremodeler");
    assert_eq!(
        out.status.code(),
        Some(2),
        "expected usage exit code 2, got {:?}",
        out.status.code()
    );
    assert!(stderr_of(&out).contains("error:"));
}
