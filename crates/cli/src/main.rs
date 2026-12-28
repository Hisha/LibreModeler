//! Minimal command-line entry point for LibreModeler.
//!
//! LM-001 provides only the bootstrap surface: help and version output with
//! stable exit codes (DESIGN.md section 12.2). Task, project and backend
//! commands arrive with later assignments (LM-005 onward).

use std::process::ExitCode;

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
        _ => {
            eprintln!("error: unrecognized arguments: {}", args.join(" "));
            eprintln!();
            eprint!("{}", help_text());
            ExitCode::from(EXIT_USAGE_ERROR)
        }
    }
}

/// Returns the help text printed for `--help`, `-h`, and usage errors.
fn help_text() -> String {
    format!(
        "{}
Local-first, vision-enabled 3D modeling and animation.
Status: early development (milestone M0); no modeling commands yet.

Usage:
  libremodeler [OPTIONS]

Options:
  -h, --help      Print help
  -V, --version   Print version

See DESIGN.md for the architecture and assignments/ for the roadmap.
",
        libremodeler_core::describe()
    )
}
