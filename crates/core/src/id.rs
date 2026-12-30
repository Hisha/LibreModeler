//! Typed identifiers with explicit kinds (LM-002; DESIGN.md 5, 7, 11).
//!
//! Each identifier kind is a distinct newtype so a run ID can never be passed
//! where a revision ID is expected. Identifiers serialize as plain strings and
//! are validated both on construction and on deserialization.

use crate::error::ContractError;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Maximum accepted length, in characters, of any identifier or operation
/// name token.
pub const MAX_ID_LEN: usize = 128;

/// Validates a token used for identifiers and operation names.
///
/// A valid token is non-empty, at most [`MAX_ID_LEN`] characters long, and
/// contains no whitespace or control characters. Failures are reported as
/// [`ContractError::InvalidId`] tagged with `id_kind`.
pub(crate) fn validate_token(kind: &str, value: &str) -> Result<(), ContractError> {
    if value.is_empty() {
        return Err(ContractError::invalid_id(kind, "must not be empty"));
    }
    if value.chars().count() > MAX_ID_LEN {
        return Err(ContractError::invalid_id(
            kind,
            format!("must be at most {MAX_ID_LEN} characters"),
        ));
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ContractError::invalid_id(
            kind,
            "must not contain whitespace or control characters",
        ));
    }
    Ok(())
}

macro_rules! typed_id {
    ($(#[$meta:meta])* $name:ident, $kind:expr) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String")]
        pub struct $name(String);

        impl $name {
            /// The identifier kind label used in validation errors.
            pub const KIND: &'static str = $kind;

            /// Creates a validated identifier of this kind.
            ///
            /// # Errors
            ///
            /// Returns [`ContractError::InvalidId`] tagged with [`Self::KIND`]
            /// when `value` violates the token rules: non-empty, at most
            /// [`MAX_ID_LEN`] characters, no whitespace or control characters.
            pub fn new(value: impl Into<String>) -> Result<Self, ContractError> {
                let value = value.into();
                validate_token(Self::KIND, &value)?;
                Ok(Self(value))
            }

            /// Returns the identifier as a string slice.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = ContractError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

typed_id! {
    /// Identifies a project: the top-level ownership root.
    ProjectId,
    "project"
}

typed_id! {
    /// Identifies a single execution run of a plan.
    RunId,
    "run"
}

typed_id! {
    /// Identifies an immutable project revision.
    RevisionId,
    "revision"
}

typed_id! {
    /// Identifies an object inside a project scene.
    ObjectId,
    "object"
}

typed_id! {
    /// Identifies a material: a surface treatment whose intent is tracked
    /// separately from backend shader graphs (LM-019; DESIGN.md 9.1).
    MaterialId,
    "material"
}

typed_id! {
    /// Identifies a single material revision (LM-019; DESIGN.md 9.1: base
    /// geometry and material revisions stay independently traceable).
    MaterialRevisionId,
    "material-revision"
}

typed_id! {
    /// Identifies a reference to external content.
    ReferenceId,
    "reference"
}

typed_id! {
    /// Identifies a single recorded action.
    ActionId,
    "action"
}

typed_id! {
    /// Identifies a produced artifact file.
    ArtifactId,
    "artifact"
}

typed_id! {
    /// Identifies a single image in an observation set (LM-012;
    /// DESIGN.md 6.3: observations identify the images and views used).
    ImageId,
    "image"
}

typed_id! {
    /// Identifies a persisted plan (LM-013; DESIGN.md 5.3, 7.3).
    PlanId,
    "plan"
}

typed_id! {
    /// Identifies a single planned step inside a plan (LM-013;
    /// DESIGN.md 7.3: plans form ordered steps with dependencies).
    PlanStepId,
    "plan-step"
}

typed_id! {
    /// Identifies an authoritative user constraint (LM-013;
    /// DESIGN.md 5.3: authoritative constraints are kept separate from
    /// model-generated summaries and referenced by persisted summaries).
    ConstraintId,
    "constraint"
}

typed_id! {
    /// Identifies an inferred assumption (LM-013; DESIGN.md 6.2:
    /// assumptions are recorded and kept reversible, never authoritative).
    AssumptionId,
    "assumption"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCategory;

    #[test]
    fn valid_ids_construct_and_round_trip() {
        let id = ProjectId::new("demo-project").expect("valid id");
        assert_eq!(id.as_str(), "demo-project");
        assert_eq!(id.to_string(), "demo-project");
        let json = serde_json::to_string(&id).expect("serialize");
        assert_eq!(json, "\"demo-project\"");
        let back: ProjectId = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, id);
    }

    #[test]
    fn every_kind_rejects_empty_with_its_label() {
        fn assert_invalid(err: ContractError, kind: &str) {
            assert_eq!(err.category(), ErrorCategory::InvalidInput);
            match err {
                ContractError::InvalidId { id_kind, .. } => assert_eq!(id_kind, kind),
                other => panic!("unexpected variant: {other:?}"),
            }
        }

        assert_invalid(ProjectId::new("").unwrap_err(), "project");
        assert_invalid(RunId::new("").unwrap_err(), "run");
        assert_invalid(RevisionId::new("").unwrap_err(), "revision");
        assert_invalid(ObjectId::new("").unwrap_err(), "object");
        assert_invalid(ReferenceId::new("").unwrap_err(), "reference");
        assert_invalid(ActionId::new("").unwrap_err(), "action");
        assert_invalid(ArtifactId::new("").unwrap_err(), "artifact");
        assert_invalid(ImageId::new("").unwrap_err(), "image");
        assert_invalid(MaterialId::new("").unwrap_err(), "material");
        assert_invalid(
            MaterialRevisionId::new("").unwrap_err(),
            "material-revision",
        );
    }

    #[test]
    fn invalid_tokens_are_rejected_with_kind_label() {
        let mut cases: Vec<(String, &str)> = vec![
            (String::new(), "must not be empty"),
            ("   ".into(), "whitespace"),
            ("has space".into(), "whitespace"),
            ("tab\tchar".into(), "whitespace"),
            ("bell\u{7}char".into(), "control"),
        ];
        cases.push(("x".repeat(MAX_ID_LEN + 1), "at most"));

        for (value, fragment) in cases {
            let err = ProjectId::new(&value).expect_err("invalid token must be rejected");
            assert_eq!(err.category(), ErrorCategory::InvalidInput);
            match err {
                ContractError::InvalidId { id_kind, reason } => {
                    assert_eq!(id_kind, "project");
                    assert!(
                        reason.contains(fragment),
                        "reason '{reason}' lacks fragment '{fragment}'"
                    );
                }
                other => panic!("unexpected variant: {other:?}"),
            }
        }
    }

    #[test]
    fn boundary_length_is_accepted() {
        let id = ProjectId::new("x".repeat(MAX_ID_LEN));
        assert!(id.is_ok(), "MAX_ID_LEN characters must be accepted");
    }

    #[test]
    fn deserialization_validates_ids() {
        let bad = serde_json::from_str::<ProjectId>("\"\"");
        assert!(bad.is_err());
        let msg = bad.unwrap_err().to_string();
        assert!(msg.contains("must not be empty"), "error message: {msg}");

        let ok: ProjectId = serde_json::from_str("\"run-1\"").expect("valid id");
        assert_eq!(ok.as_str(), "run-1");
    }

    #[test]
    fn ids_are_orderable_and_hashable() {
        let mut ids = [
            RunId::new("run-3").unwrap(),
            RunId::new("run-1").unwrap(),
            RunId::new("run-2").unwrap(),
        ];
        ids.sort();
        assert_eq!(
            ids.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
            vec!["run-1", "run-2", "run-3"]
        );

        let mut set = std::collections::HashSet::new();
        set.insert(ObjectId::new("obj-1").unwrap());
        assert!(set.contains(&ObjectId::new("obj-1").unwrap()));
    }
}
