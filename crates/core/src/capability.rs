//! Capability descriptors for backends and operations (LM-002; DESIGN.md 4,
//! 11.4).
//!
//! A [`BackendDescriptor`] advertises which operations a modeling backend can
//! execute and under which contract versions.

use crate::contracts::{CONTRACT_VERSION, check_contract_version};
use crate::error::ContractError;
use crate::id::validate_token;
use crate::operations::OperationName;
use serde::{Deserialize, Serialize};

/// Describes one operation a backend can execute, with its contract version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationCapability {
    /// Operation this capability covers.
    pub operation: OperationName,
    /// Operation contract version supported; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Human-readable description; must be non-empty.
    pub description: String,
    /// Whether repeating the operation has no additional effect.
    pub idempotent: bool,
}

impl OperationCapability {
    /// Creates a capability for the current contract version.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `description` is empty.
    pub fn try_new(
        operation: OperationName,
        description: impl Into<String>,
        idempotent: bool,
    ) -> Result<Self, ContractError> {
        let capability = Self {
            operation,
            contract_version: CONTRACT_VERSION,
            description: description.into(),
            idempotent,
        };
        capability.validate()?;
        Ok(capability)
    }

    /// Re-validates the capability, including its contract version.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] or
    /// [`ContractError::InvalidField`] for invalid fields.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("operation capability", self.contract_version)?;
        if self.description.is_empty() {
            return Err(ContractError::invalid_field(
                "description",
                "must not be empty",
            ));
        }
        Ok(())
    }
}

/// Describes a modeling backend and the operations it supports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackendDescriptor {
    /// Stable backend identifier token, e.g. `blender`.
    pub backend_id: String,
    /// Human-readable backend name; must be non-empty.
    pub display_name: String,
    /// Backend version string, e.g. `4.2`; must be non-empty.
    pub backend_version: String,
    /// Operations this backend can execute; operation names must be unique.
    pub capabilities: Vec<OperationCapability>,
}

impl BackendDescriptor {
    /// Creates a descriptor, validating all fields.
    ///
    /// # Errors
    ///
    /// Returns a structured error for invalid identifiers, empty names or
    /// duplicate capability operations.
    pub fn try_new(
        backend_id: impl Into<String>,
        display_name: impl Into<String>,
        backend_version: impl Into<String>,
        capabilities: Vec<OperationCapability>,
    ) -> Result<Self, ContractError> {
        let descriptor = Self {
            backend_id: backend_id.into(),
            display_name: display_name.into(),
            backend_version: backend_version.into(),
            capabilities,
        };
        descriptor.validate()?;
        Ok(descriptor)
    }

    /// Re-validates the descriptor, including every capability.
    ///
    /// # Errors
    ///
    /// Returns a structured error for invalid identifiers, empty names,
    /// invalid capabilities or duplicate operation names.
    pub fn validate(&self) -> Result<(), ContractError> {
        validate_token("backend", &self.backend_id)?;
        if self.display_name.is_empty() {
            return Err(ContractError::invalid_field(
                "display_name",
                "must not be empty",
            ));
        }
        if self.backend_version.is_empty() {
            return Err(ContractError::invalid_field(
                "backend_version",
                "must not be empty",
            ));
        }

        let mut seen: Vec<&str> = Vec::with_capacity(self.capabilities.len());
        for capability in &self.capabilities {
            capability.validate()?;
            if seen.contains(&capability.operation.as_str()) {
                return Err(ContractError::invalid_field(
                    "capabilities",
                    format!("duplicate operation '{}'", capability.operation),
                ));
            }
            seen.push(capability.operation.as_str());
        }
        Ok(())
    }

    /// Returns whether this backend advertises a capability for `operation`.
    ///
    /// Used by the operation dispatch layer to reject requests the backend
    /// does not support with [`ContractError::MissingCapability`] before the
    /// adapter is invoked (DESIGN.md 8.1).
    #[must_use]
    pub fn supports(&self, operation: &OperationName) -> bool {
        self.capabilities
            .iter()
            .any(|capability| &capability.operation == operation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCategory;

    fn capability(operation: &str) -> OperationCapability {
        OperationCapability::try_new(
            OperationName::new(operation).unwrap(),
            format!("Executes {operation}"),
            false,
        )
        .unwrap()
    }

    #[test]
    fn descriptor_round_trips_and_validates() {
        let descriptor = BackendDescriptor::try_new(
            "blender",
            "Blender",
            "4.2",
            vec![
                capability("mesh.extrude_face"),
                OperationCapability::try_new(
                    OperationName::new("scene.describe").unwrap(),
                    "Describes the current scene",
                    true,
                )
                .unwrap(),
            ],
        )
        .unwrap();
        descriptor.validate().unwrap();

        let json = serde_json::to_value(&descriptor).unwrap();
        let back: BackendDescriptor = serde_json::from_value(json).unwrap();
        assert_eq!(back, descriptor);
    }

    #[test]
    fn duplicate_operations_are_rejected() {
        let descriptor = BackendDescriptor {
            backend_id: "blender".into(),
            display_name: "Blender".into(),
            backend_version: "4.2".into(),
            capabilities: vec![
                capability("mesh.extrude_face"),
                capability("mesh.extrude_face"),
            ],
        };
        let err = descriptor.validate().unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "capabilities"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn invalid_fields_are_rejected() {
        assert!(BackendDescriptor::try_new("", "Blender", "4.2", vec![]).is_err());
        assert!(BackendDescriptor::try_new("has space", "Blender", "4.2", vec![]).is_err());
        assert!(BackendDescriptor::try_new("blender", "", "4.2", vec![]).is_err());
        assert!(BackendDescriptor::try_new("blender", "Blender", "", vec![]).is_err());
    }

    #[test]
    fn capability_version_and_description_are_validated() {
        assert!(
            OperationCapability::try_new(OperationName::new("op").unwrap(), "", false).is_err()
        );

        let stale = OperationCapability {
            contract_version: CONTRACT_VERSION + 1,
            ..capability("op")
        };
        let err = stale.validate().unwrap_err();
        assert_eq!(err.category(), ErrorCategory::UnsupportedVersion);
    }

    #[test]
    fn descriptor_reports_supported_operations() {
        let descriptor = BackendDescriptor::try_new(
            "mock",
            "Mock backend",
            "0.1.0",
            vec![capability("scene.describe")],
        )
        .unwrap();

        assert!(descriptor.supports(&OperationName::new("scene.describe").unwrap()));
        assert!(!descriptor.supports(&OperationName::new("mesh.create_cylinder").unwrap()));
    }
}
