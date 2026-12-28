//! Structured errors for contract validation and backend/provider boundaries
//! (DESIGN.md 11.4).
//!
//! Categories follow the design's error categories — invalid input, missing
//! capability, backend failure, resource exhaustion, cancellation, internal
//! faults — plus `UnsupportedVersion` for contract versioning.

use serde::{Deserialize, Serialize};
use std::fmt;

/// High-level error category used by interfaces, logs and run records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    /// Malformed, invalid or untrusted input.
    InvalidInput,
    /// A contract or document version is not supported by this build.
    UnsupportedVersion,
    /// A required capability is not available.
    MissingCapability,
    /// A backend reported a failure.
    BackendFailure,
    /// A resource limit or budget was exhausted.
    ResourceExhausted,
    /// The operation was cancelled.
    Cancelled,
    /// An internal fault in LibreModeler.
    InternalFault,
}

/// Structured error carrying a category tag plus machine-readable fields.
///
/// Serialized form is an internally tagged object, for example:
///
/// ```json
/// { "category": "invalid_field", "field": "arguments", "reason": "must be a JSON object" }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "category", rename_all = "snake_case")]
pub enum ContractError {
    /// An identifier of the given kind failed validation.
    InvalidId {
        /// Identifier kind label (e.g. `"project"`, `"object"`).
        id_kind: String,
        /// Human-readable validation failure reason.
        reason: String,
    },
    /// A field failed validation. Field paths are relative to the enclosing
    /// contract document.
    InvalidField {
        /// Field path relative to the document root.
        field: String,
        /// Human-readable validation failure reason.
        reason: String,
    },
    /// A numeric field was not finite (NaN or infinity).
    NonFiniteNumber {
        /// Field path of the non-finite value.
        field: String,
    },
    /// A contract version is not supported by this build.
    UnsupportedVersion {
        /// Name of the contract that carried the version.
        contract: String,
        /// Version found in the document.
        found: u32,
        /// Version supported by this build.
        supported: u32,
    },
    /// A required capability is missing.
    MissingCapability {
        /// Capability identifier that was not available.
        capability: String,
    },
    /// A backend reported a failure.
    BackendFailure {
        /// Name of the backend that failed.
        backend: String,
        /// Failure detail reported by the backend.
        detail: String,
    },
    /// A resource or budget limit was exhausted.
    ResourceExhausted {
        /// Resource or budget that was exhausted.
        resource: String,
    },
    /// The operation was cancelled.
    Cancelled {
        /// Cancellation detail.
        detail: String,
    },
    /// An internal fault in LibreModeler.
    InternalFault {
        /// Internal failure detail.
        detail: String,
    },
}

impl ContractError {
    /// Creates an [`ErrorCategory::InvalidInput`] error for an identifier.
    pub fn invalid_id(id_kind: &str, reason: impl Into<String>) -> Self {
        Self::InvalidId {
            id_kind: id_kind.to_owned(),
            reason: reason.into(),
        }
    }

    /// Creates an [`ErrorCategory::InvalidInput`] error for a field.
    pub fn invalid_field(field: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::InvalidField {
            field: field.into(),
            reason: reason.into(),
        }
    }

    /// Creates an [`ErrorCategory::InvalidInput`] error for a non-finite value.
    pub fn non_finite(field: impl Into<String>) -> Self {
        Self::NonFiniteNumber {
            field: field.into(),
        }
    }

    /// Creates an [`ErrorCategory::UnsupportedVersion`] error.
    pub fn unsupported_version(contract: &str, found: u32, supported: u32) -> Self {
        Self::UnsupportedVersion {
            contract: contract.to_owned(),
            found,
            supported,
        }
    }

    /// Creates an [`ErrorCategory::MissingCapability`] error.
    pub fn missing_capability(capability: impl Into<String>) -> Self {
        Self::MissingCapability {
            capability: capability.into(),
        }
    }

    /// Creates an [`ErrorCategory::BackendFailure`] error.
    pub fn backend_failure(backend: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::BackendFailure {
            backend: backend.into(),
            detail: detail.into(),
        }
    }

    /// Creates an [`ErrorCategory::ResourceExhausted`] error.
    pub fn resource_exhausted(resource: impl Into<String>) -> Self {
        Self::ResourceExhausted {
            resource: resource.into(),
        }
    }

    /// Creates an [`ErrorCategory::Cancelled`] error.
    pub fn cancelled(detail: impl Into<String>) -> Self {
        Self::Cancelled {
            detail: detail.into(),
        }
    }

    /// Creates an [`ErrorCategory::InternalFault`] error.
    pub fn internal_fault(detail: impl Into<String>) -> Self {
        Self::InternalFault {
            detail: detail.into(),
        }
    }

    /// Returns the high-level category of this error.
    #[must_use]
    pub fn category(&self) -> ErrorCategory {
        match self {
            Self::InvalidId { .. } | Self::InvalidField { .. } | Self::NonFiniteNumber { .. } => {
                ErrorCategory::InvalidInput
            }
            Self::UnsupportedVersion { .. } => ErrorCategory::UnsupportedVersion,
            Self::MissingCapability { .. } => ErrorCategory::MissingCapability,
            Self::BackendFailure { .. } => ErrorCategory::BackendFailure,
            Self::ResourceExhausted { .. } => ErrorCategory::ResourceExhausted,
            Self::Cancelled { .. } => ErrorCategory::Cancelled,
            Self::InternalFault { .. } => ErrorCategory::InternalFault,
        }
    }
}

impl fmt::Display for ContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId { id_kind, reason } => {
                write!(f, "invalid {id_kind} id: {reason}")
            }
            Self::InvalidField { field, reason } => {
                write!(f, "invalid field '{field}': {reason}")
            }
            Self::NonFiniteNumber { field } => {
                write!(f, "field '{field}' must be a finite number")
            }
            Self::UnsupportedVersion {
                contract,
                found,
                supported,
            } => {
                write!(
                    f,
                    "unsupported {contract} version {found}; this build supports version {supported}"
                )
            }
            Self::MissingCapability { capability } => {
                write!(f, "missing capability: {capability}")
            }
            Self::BackendFailure { backend, detail } => {
                write!(f, "backend '{backend}' failure: {detail}")
            }
            Self::ResourceExhausted { resource } => {
                write!(f, "resource exhausted: {resource}")
            }
            Self::Cancelled { detail } => write!(f, "cancelled: {detail}"),
            Self::InternalFault { detail } => write!(f, "internal fault: {detail}"),
        }
    }
}

impl std::error::Error for ContractError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_map_correctly() {
        let cases = vec![
            (
                ContractError::invalid_id("object", "bad"),
                ErrorCategory::InvalidInput,
            ),
            (
                ContractError::invalid_field("f", "bad"),
                ErrorCategory::InvalidInput,
            ),
            (ContractError::non_finite("f"), ErrorCategory::InvalidInput),
            (
                ContractError::unsupported_version("c", 2, 1),
                ErrorCategory::UnsupportedVersion,
            ),
            (
                ContractError::missing_capability("vision"),
                ErrorCategory::MissingCapability,
            ),
            (
                ContractError::backend_failure("blender", "crash"),
                ErrorCategory::BackendFailure,
            ),
            (
                ContractError::resource_exhausted("time"),
                ErrorCategory::ResourceExhausted,
            ),
            (ContractError::cancelled("user"), ErrorCategory::Cancelled),
            (
                ContractError::internal_fault("bug"),
                ErrorCategory::InternalFault,
            ),
        ];
        for (err, expected) in cases {
            assert_eq!(err.category(), expected, "for error: {err}");
        }
    }

    #[test]
    fn error_round_trips_through_json() {
        let errors = vec![
            ContractError::invalid_id("object", "must not be empty"),
            ContractError::invalid_field("arguments", "must be a JSON object"),
            ContractError::non_finite("translation.x"),
            ContractError::unsupported_version("project manifest", 99, 1),
            ContractError::missing_capability("vision"),
            ContractError::backend_failure("blender", "operation failed"),
            ContractError::resource_exhausted("iteration budget"),
            ContractError::cancelled("requested by user"),
            ContractError::internal_fault("unreachable state"),
        ];
        for err in errors {
            let json = serde_json::to_string(&err).expect("serialize");
            let back: ContractError = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(back, err);
            assert!(json.contains("\"category\""));
        }
    }

    #[test]
    fn display_is_non_empty_for_all_variants() {
        let err = ContractError::invalid_field("x", "bad");
        assert!(!err.to_string().is_empty());
    }
}
