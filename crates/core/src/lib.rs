//! Shared application core for LibreModeler.
//!
//! Per DESIGN.md section 3, the core owns workflow state and domain contracts
//! shared by every interface (CLI, TUI, GUI) and backend adapter. Core code
//! must not depend on UI or Blender implementation code.
//!
//! LM-001 establishes the workspace foundation only; domain types and
//! versioned contracts are introduced with LM-002.

/// Human-readable application name.
pub const APP_NAME: &str = "LibreModeler";

/// Returns the current application version from package metadata.
#[must_use]
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Returns a one-line "name version" description used by CLI output.
#[must_use]
pub fn describe() -> String {
    format!("{APP_NAME} {}", version())
}

#[cfg(test)]
mod tests {
    use super::{APP_NAME, describe, version};

    #[test]
    fn app_name_is_stable() {
        assert_eq!(APP_NAME, "LibreModeler");
    }

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }

    #[test]
    fn describe_combines_name_and_version() {
        assert_eq!(describe(), format!("{APP_NAME} {}", version()));
    }
}
