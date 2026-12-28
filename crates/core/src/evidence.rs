//! Evidence references (LM-002; DESIGN.md 11.1, 11.4).
//!
//! Evidence preserves visual and geometric proof of work. References are
//! project-relative and portable; credentials and machine-specific paths must
//! never appear here.

use crate::error::ContractError;
use serde::{Deserialize, Serialize};

/// The kind of evidence a file holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    /// Log file.
    Log,
    /// Rendered image or screenshot.
    Image,
    /// Mesh data file.
    Mesh,
    /// Validation or analysis report.
    Report,
}

/// Validates a project-relative path used by evidence and artifact records.
///
/// Rules (DESIGN.md 11.1 — relative paths for portable content):
/// - non-empty;
/// - relative (no leading `/` or `\`, no drive-letter prefix);
/// - `/` is the only separator (backslashes are rejected);
/// - no `..` segments (cannot escape the project);
/// - normalized (no empty segments from `//` or a trailing `/`).
///
/// # Errors
///
/// Returns [`ContractError::InvalidField`] on the `path` field.
pub fn validate_relative_path(path: &str) -> Result<(), ContractError> {
    if path.is_empty() {
        return Err(ContractError::invalid_field("path", "must not be empty"));
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(ContractError::invalid_field("path", "must be relative"));
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(ContractError::invalid_field("path", "must be relative"));
    }
    if path.contains('\\') {
        return Err(ContractError::invalid_field(
            "path",
            "must use '/' as separator",
        ));
    }
    for segment in path.split('/') {
        if segment == ".." {
            return Err(ContractError::invalid_field(
                "path",
                "must not contain '..' segments",
            ));
        }
        if segment.is_empty() {
            return Err(ContractError::invalid_field("path", "must be normalized"));
        }
    }
    Ok(())
}

/// Validates a SHA-256 checksum string: 64 lowercase hexadecimal characters.
///
/// # Errors
///
/// Returns [`ContractError::InvalidField`] on the `sha256` field.
pub fn validate_sha256(value: &str) -> Result<(), ContractError> {
    if value.len() != 64
        || !value
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err(ContractError::invalid_field(
            "sha256",
            "must be 64 lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

/// A reference to evidence produced or inspected by an operation, stored
/// inside or alongside the project (DESIGN.md 11.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceRef {
    /// Kind of evidence.
    pub kind: EvidenceKind,
    /// Project-relative path to the evidence file.
    pub path: String,
    /// Optional SHA-256 checksum of the evidence file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Optional human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl EvidenceRef {
    /// Creates an evidence reference, validating its fields.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for invalid paths or checksums.
    pub fn try_new(
        kind: EvidenceKind,
        path: impl Into<String>,
        sha256: Option<String>,
        description: Option<String>,
    ) -> Result<Self, ContractError> {
        let reference = Self {
            kind,
            path: path.into(),
            sha256,
            description,
        };
        reference.validate()?;
        Ok(reference)
    }

    /// Re-validates the reference.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for invalid paths or checksums.
    pub fn validate(&self) -> Result<(), ContractError> {
        validate_relative_path(&self.path)?;
        if let Some(checksum) = &self.sha256 {
            validate_sha256(checksum)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCategory;

    #[test]
    fn valid_paths_are_accepted() {
        for path in [
            "evidence",
            "evidence/run-1/preview.png",
            "references/spec-sheet.pdf",
            "a/b/c/d.txt",
        ] {
            assert!(
                validate_relative_path(path).is_ok(),
                "path should be valid: {path}"
            );
        }
    }

    #[test]
    fn invalid_paths_are_rejected_with_structured_errors() {
        let cases = [
            ("", "must not be empty"),
            ("/absolute/path.png", "must be relative"),
            ("\\windows\\path.png", "must be relative"),
            ("C:/projects/x.png", "must be relative"),
            ("evidence\\preview.png", "must use '/'"),
            ("evidence/../secret.txt", "'..'"),
            ("evidence//double.png", "normalized"),
            ("evidence/trailing/", "normalized"),
        ];
        for (path, fragment) in cases {
            let err = validate_relative_path(path).expect_err("invalid path");
            assert_eq!(err.category(), ErrorCategory::InvalidInput);
            match err {
                ContractError::InvalidField { field, reason } => {
                    assert_eq!(field, "path");
                    assert!(
                        reason.contains(fragment),
                        "reason '{reason}' lacks '{fragment}' for path '{path}'"
                    );
                }
                other => panic!("unexpected variant: {other:?}"),
            }
        }
    }

    #[test]
    fn sha256_validation() {
        let valid = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert!(validate_sha256(valid).is_ok());

        for invalid in [
            "",                                                                 // empty
            &"a".repeat(63),                                                    // too short
            &"a".repeat(65),                                                    // too long
            "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855", // uppercase
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b85z", // non-hex
        ] {
            let err = validate_sha256(invalid).expect_err("invalid checksum");
            assert!(
                matches!(err, ContractError::InvalidField { ref field, .. } if field == "sha256"),
                "unexpected error for '{invalid}': {err:?}"
            );
        }
    }

    #[test]
    fn evidence_ref_round_trips_and_validates() {
        let reference = EvidenceRef::try_new(
            EvidenceKind::Image,
            "evidence/run-1/preview.png",
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into()),
            Some("Rendered preview".into()),
        )
        .unwrap();
        reference.validate().unwrap();

        let json = serde_json::to_value(&reference).unwrap();
        let back: EvidenceRef = serde_json::from_value(json).unwrap();
        assert_eq!(back, reference);

        // Optional fields may be omitted on the wire.
        let minimal: EvidenceRef =
            serde_json::from_str(r#"{"kind":"log","path":"evidence/run-1/x.log"}"#).unwrap();
        assert_eq!(minimal.sha256, None);
        assert_eq!(minimal.description, None);
        minimal.validate().unwrap();

        // Invalid paths are rejected on construction and by validate().
        assert!(EvidenceRef::try_new(EvidenceKind::Log, "/etc/passwd", None, None).is_err());
        let broken = EvidenceRef {
            path: "../escape.txt".into(),
            ..reference
        };
        assert!(matches!(
            broken.validate(),
            Err(ContractError::InvalidField { .. })
        ));
    }

    #[test]
    fn invalid_checksum_is_rejected_on_construction() {
        let err = EvidenceRef::try_new(EvidenceKind::Mesh, "m.obj", Some("nope".into()), None)
            .unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "sha256"),
            "unexpected error: {err:?}"
        );
    }
}
