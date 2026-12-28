//! Typed operation requests, results and measurements (LM-002; DESIGN.md 7,
//! 11.4).
//!
//! Operations are the composable unit of work: a request names an operation
//! and carries JSON arguments; a result carries status, output, a structured
//! error, evidence references and measurements.
//!
//! LM-004 extended the shapes additively within contract v1 (optional fields
//! are omitted when unset, so earlier documents stay canonical):
//! `OperationRequest.version` pins the operation schema version,
//! `OperationResult.revision` records the resulting revision and
//! `Measurement.synthetic` labels synthetic measurements (DESIGN.md 7.2).

use crate::contracts::{CONTRACT_VERSION, check_contract_version};
use crate::error::ContractError;
use crate::evidence::EvidenceRef;
use crate::id::{RevisionId, validate_token};
use serde::{Deserialize, Serialize};
use std::fmt;

/// The name of an operation, e.g. `mesh.extrude_face`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct OperationName(String);

impl OperationName {
    /// Validation-error kind label for operation names.
    pub const KIND: &'static str = "operation";

    /// Creates a validated operation name.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidId`] tagged with [`Self::KIND`] when
    /// `value` violates the token rules: non-empty, at most 128 characters,
    /// no whitespace or control characters.
    pub fn new(value: impl Into<String>) -> Result<Self, ContractError> {
        let value = value.into();
        validate_token(Self::KIND, &value)?;
        Ok(Self(value))
    }

    /// Returns the name as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for OperationName {
    type Error = ContractError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl fmt::Display for OperationName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Lifecycle status of an operation request or recorded action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    /// Accepted and waiting to execute.
    Queued,
    /// Currently executing.
    Running,
    /// Completed successfully.
    Succeeded,
    /// Completed with a failure.
    Failed,
    /// Cancelled before completion.
    Cancelled,
}

/// A numeric measurement recorded with an operation result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Measurement {
    /// Measurement label, e.g. `volume`. Must be non-empty.
    pub name: String,
    /// Measured value; must be finite.
    pub value: f64,
    /// Unit of the value, e.g. `m^3`. Free-form but must be non-empty.
    pub unit: String,
    /// Provenance label: `Some(true)` marks the measurement as synthetic
    /// (e.g. produced by a mock backend). Unset means not labeled. LM-004
    /// scope boundaries require mock measurements to carry this label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthetic: Option<bool>,
}

impl Measurement {
    /// Creates a measurement, validating its fields.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for empty `name` or `unit`, or
    /// [`ContractError::NonFiniteNumber`] for a non-finite `value`.
    pub fn try_new(
        name: impl Into<String>,
        value: f64,
        unit: impl Into<String>,
    ) -> Result<Self, ContractError> {
        let measurement = Self {
            name: name.into(),
            value,
            unit: unit.into(),
            synthetic: None,
        };
        measurement.validate()?;
        Ok(measurement)
    }

    /// Re-validates the measurement.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] or
    /// [`ContractError::NonFiniteNumber`] for invalid fields.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.name.is_empty() {
            return Err(ContractError::invalid_field("name", "must not be empty"));
        }
        if self.unit.is_empty() {
            return Err(ContractError::invalid_field("unit", "must not be empty"));
        }
        if !self.value.is_finite() {
            return Err(ContractError::non_finite("value"));
        }
        Ok(())
    }
}

/// A typed request to execute one operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationRequest {
    /// Contract version this request was written with; must equal
    /// [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Operation to execute.
    pub operation: OperationName,
    /// Operation schema version to validate against. `None` resolves to the
    /// single registered version of the operation; when a registry holds
    /// several versions of one operation, requests must pin one explicitly
    /// (DESIGN.md 7.2 carries `"version"` in the illustrative request).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// Operation arguments; must be a JSON object.
    pub arguments: serde_json::Value,
}

impl OperationRequest {
    /// Creates a request with the current contract version and no pinned
    /// operation version, validating the arguments.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `arguments` is not a JSON
    /// object.
    pub fn try_new(
        operation: OperationName,
        arguments: serde_json::Value,
    ) -> Result<Self, ContractError> {
        let request = Self {
            contract_version: CONTRACT_VERSION,
            operation,
            version: None,
            arguments,
        };
        request.validate()?;
        Ok(request)
    }

    /// Re-validates the request, including its contract version.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for versions other than
    /// [`CONTRACT_VERSION`], or [`ContractError::InvalidField`] when
    /// `arguments` is not a JSON object.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("operation request", self.contract_version)?;
        if !self.arguments.is_object() {
            return Err(ContractError::invalid_field(
                "arguments",
                "must be a JSON object",
            ));
        }
        Ok(())
    }
}

/// The typed result of executing an operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationResult {
    /// Operation that was executed.
    pub operation: OperationName,
    /// Final status.
    pub status: OperationStatus,
    /// Result payload; present for successful operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<serde_json::Value>,
    /// Revision produced by the operation, or the revision it observed for
    /// read-only operations. `None` when the operation failed or produced no
    /// revision (DESIGN.md 7.2: results carry the resulting revision).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<RevisionId>,
    /// Structured failure; only set when `status` is
    /// [`OperationStatus::Failed`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ContractError>,
    /// Evidence produced or inspected by the operation.
    pub evidence: Vec<EvidenceRef>,
    /// Numeric measurements recorded by the operation.
    pub measurements: Vec<Measurement>,
}

impl OperationResult {
    /// Re-validates the result, including status/error consistency and all
    /// nested evidence and measurements.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when the status/error pairing
    /// is inconsistent or a nested field is invalid.
    pub fn validate(&self) -> Result<(), ContractError> {
        match self.status {
            OperationStatus::Failed => {
                if self.error.is_none() {
                    return Err(ContractError::invalid_field(
                        "error",
                        "failed results must carry a structured error",
                    ));
                }
            }
            OperationStatus::Queued
            | OperationStatus::Running
            | OperationStatus::Succeeded
            | OperationStatus::Cancelled => {
                if self.error.is_some() {
                    return Err(ContractError::invalid_field(
                        "error",
                        "only failed results may carry an error",
                    ));
                }
            }
        }
        for measurement in &self.measurements {
            measurement.validate()?;
        }
        for evidence in &self.evidence {
            evidence.validate()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCategory;
    use serde_json::json;

    #[test]
    fn operation_names_are_validated_and_round_trip() {
        let name = OperationName::new("mesh.extrude_face").expect("valid name");
        assert_eq!(name.as_str(), "mesh.extrude_face");
        assert_eq!(name.to_string(), "mesh.extrude_face");

        let json = serde_json::to_string(&name).expect("serialize");
        assert_eq!(json, "\"mesh.extrude_face\"");
        let back: OperationName = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, name);

        let err = OperationName::new("").unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        match err {
            ContractError::InvalidId { id_kind, .. } => assert_eq!(id_kind, "operation"),
            other => panic!("unexpected variant: {other:?}"),
        }
        assert!(serde_json::from_str::<OperationName>("\"has space\"").is_err());
    }

    #[test]
    fn requests_validate_version_and_arguments() {
        let operation = OperationName::new("mesh.extrude_face").unwrap();
        let request =
            OperationRequest::try_new(operation.clone(), json!({ "distance_m": 0.015 })).unwrap();
        request.validate().unwrap();

        // Non-object arguments are rejected with a structured error.
        let err = OperationRequest::try_new(operation.clone(), json!(42)).unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "arguments"),
            "unexpected error: {err:?}"
        );

        // Unsupported versions are rejected.
        let stale = OperationRequest {
            contract_version: CONTRACT_VERSION + 1,
            operation,
            version: None,
            arguments: json!({}),
        };
        let err = stale.validate().unwrap_err();
        assert!(
            matches!(
                err,
                ContractError::UnsupportedVersion {
                    found,
                    supported,
                    ..
                } if found == CONTRACT_VERSION + 1 && supported == CONTRACT_VERSION
            ),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn results_enforce_status_error_consistency() {
        let operation = OperationName::new("mesh.boolean_union").unwrap();
        let mut result = OperationResult {
            operation,
            status: OperationStatus::Failed,
            output: None,
            revision: None,
            error: None,
            evidence: vec![],
            measurements: vec![],
        };

        let err = result.validate().unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "error"),
            "unexpected error: {err:?}"
        );

        result.error = Some(ContractError::backend_failure("blender", "empty result"));
        result.validate().unwrap();

        result.status = OperationStatus::Succeeded;
        let err = result.validate().unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "error"),
            "unexpected error: {err:?}"
        );

        result.error = None;
        result.validate().unwrap();
    }

    #[test]
    fn measurements_validate_fields_and_round_trip() {
        let measurement = Measurement::try_new("volume", 0.0021, "m^3").unwrap();
        let json = serde_json::to_value(&measurement).unwrap();
        let back: Measurement = serde_json::from_value(json).unwrap();
        assert_eq!(back, measurement);

        assert!(Measurement::try_new("", 1.0, "m").is_err());
        assert!(Measurement::try_new("m", 1.0, "").is_err());
        assert!(matches!(
            Measurement::try_new("m", f64::NAN, "m"),
            Err(ContractError::NonFiniteNumber { .. })
        ));

        // Deserialization bypasses the constructor; validate() catches it.
        let literal = Measurement {
            name: "m".into(),
            value: f64::INFINITY,
            unit: "m".into(),
            synthetic: None,
        };
        assert!(matches!(
            literal.validate(),
            Err(ContractError::NonFiniteNumber { .. })
        ));
    }

    #[test]
    fn additive_lm004_fields_round_trip() {
        // Synthetic measurements carry the provenance label; unset labels are
        // omitted from the wire form (v1-compatible additive fields).
        let plain = Measurement::try_new("volume", 1.0, "m^3").unwrap();
        let json = serde_json::to_value(&plain).unwrap();
        assert!(json.get("synthetic").is_none());

        let mut synthetic = plain.clone();
        synthetic.synthetic = Some(true);
        let json = serde_json::to_value(&synthetic).unwrap();
        assert_eq!(json["synthetic"], serde_json::json!(true));
        let back: Measurement = serde_json::from_value(json).unwrap();
        assert_eq!(back.synthetic, Some(true));

        // Requests may pin an operation schema version; the field is omitted
        // when unset.
        let operation = OperationName::new("mesh.create_cylinder").unwrap();
        let unpinned = OperationRequest::try_new(operation.clone(), json!({})).unwrap();
        assert!(unpinned.version.is_none());
        assert!(
            serde_json::to_value(&unpinned)
                .unwrap()
                .get("version")
                .is_none()
        );

        let pinned = OperationRequest {
            version: Some(2),
            ..unpinned
        };
        let json = serde_json::to_value(&pinned).unwrap();
        assert_eq!(json["version"], serde_json::json!(2));
        let back: OperationRequest = serde_json::from_value(json).unwrap();
        assert_eq!(back.version, Some(2));
        back.validate().unwrap();

        // Results may carry the resulting revision.
        let mut result = OperationResult {
            operation,
            status: OperationStatus::Succeeded,
            output: None,
            revision: None,
            error: None,
            evidence: vec![],
            measurements: vec![],
        };
        assert!(
            serde_json::to_value(&result)
                .unwrap()
                .get("revision")
                .is_none()
        );
        result.revision = Some(RevisionId::new("rev-000001").unwrap());
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["revision"], serde_json::json!("rev-000001"));
        let back: OperationResult = serde_json::from_value(json).unwrap();
        assert_eq!(back.revision.expect("revision").as_str(), "rev-000001");
        result.validate().unwrap();
    }
}
