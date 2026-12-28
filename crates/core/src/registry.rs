//! Typed operation registry with versioned schemas (LM-004; DESIGN.md 7.2).
//!
//! An [`OperationDefinition`] describes one small, composable operation: a
//! stable name, a schema version, a description, a declarative input schema,
//! expected effects and an idempotence flag. The [`OperationRegistry`] stores
//! definitions keyed by `(name, version)`, validates requests against them
//! and rejects unknown operations, unknown fields and invalid values with
//! structured errors *before* any backend runs, so a rejected request never
//! changes project state.
//!
//! The registry is data-driven: backend-specific (namespaced) extensions can
//! be registered as plain definitions without core importing any adapter
//! code (DESIGN.md 8.1). Capability enforcement against the selected backend
//! happens in [`crate::backend::execute_operation`].

use crate::contracts::{CONTRACT_VERSION, check_contract_version};
use crate::error::ContractError;
use crate::id::validate_token;
use crate::operations::{OperationName, OperationRequest};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The kind of JSON value an input field accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    /// JSON boolean.
    Boolean,
    /// JSON integer (no fractional part).
    Integer,
    /// JSON number (integer or fractional).
    Number,
    /// JSON string.
    String,
}

impl FieldKind {
    /// Lower-case label used in validation messages.
    fn label(self) -> &'static str {
        match self {
            Self::Boolean => "boolean",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::String => "string",
        }
    }

    /// Whether range constraints (`minimum`/`maximum`) apply to this kind.
    fn is_numeric(self) -> bool {
        matches!(self, Self::Integer | Self::Number)
    }
}

/// One typed field of an operation input schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldSpec {
    /// Field name; validated as a token (no whitespace or control
    /// characters).
    pub name: String,
    /// Accepted JSON value kind.
    pub kind: FieldKind,
    /// Whether the request must carry this field.
    pub required: bool,
    /// Human-readable description; must be non-empty.
    pub description: String,
    /// Allowed values for [`FieldKind::String`] fields; empty means
    /// unconstrained. Only string fields may constrain values.
    pub enum_values: Vec<String>,
    /// Inclusive lower bound for numeric fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum: Option<f64>,
    /// Inclusive upper bound for numeric fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum: Option<f64>,
}

impl FieldSpec {
    /// Validation-error kind label for field names.
    pub const KIND: &'static str = "field";

    /// Creates a field spec, validating its base fields. Optional
    /// constraints can be set afterwards with [`Self::with_minimum`],
    /// [`Self::with_maximum`] and [`Self::with_enum_values`]; the enclosing
    /// [`OperationDefinition`] re-validates everything on registration.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidId`] for an invalid `name` or
    /// [`ContractError::InvalidField`] for an empty `description`.
    pub fn try_new(
        name: impl Into<String>,
        kind: FieldKind,
        required: bool,
        description: impl Into<String>,
    ) -> Result<Self, ContractError> {
        let spec = Self {
            name: name.into(),
            kind,
            required,
            description: description.into(),
            enum_values: Vec::new(),
            minimum: None,
            maximum: None,
        };
        spec.validate()?;
        Ok(spec)
    }

    /// Sets an inclusive lower bound (consuming builder).
    #[must_use]
    pub fn with_minimum(mut self, minimum: f64) -> Self {
        self.minimum = Some(minimum);
        self
    }

    /// Sets an inclusive upper bound (consuming builder).
    #[must_use]
    pub fn with_maximum(mut self, maximum: f64) -> Self {
        self.maximum = Some(maximum);
        self
    }

    /// Sets the allowed values for a string field (consuming builder).
    #[must_use]
    pub fn with_enum_values(mut self, values: Vec<String>) -> Self {
        self.enum_values = values;
        self
    }

    /// Re-validates the field spec.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidId`] for an invalid name,
    /// [`ContractError::InvalidField`] for an empty description, enum values
    /// on non-string fields, empty enum values, bounds on non-numeric fields
    /// or a minimum above the maximum.
    pub fn validate(&self) -> Result<(), ContractError> {
        validate_token(Self::KIND, &self.name)?;
        if self.description.is_empty() {
            return Err(ContractError::invalid_field(
                "description",
                "must not be empty",
            ));
        }
        if !self.enum_values.is_empty() {
            if self.kind != FieldKind::String {
                return Err(ContractError::invalid_field(
                    "enum_values",
                    "only string fields may constrain values",
                ));
            }
            if self.enum_values.iter().any(String::is_empty) {
                return Err(ContractError::invalid_field(
                    "enum_values",
                    "must not contain empty values",
                ));
            }
        }
        if self.minimum.is_some() || self.maximum.is_some() {
            if !self.kind.is_numeric() {
                return Err(ContractError::invalid_field(
                    "minimum",
                    "range bounds apply to numeric fields only",
                ));
            }
            if let (Some(minimum), Some(maximum)) = (self.minimum, self.maximum)
                && minimum > maximum
            {
                return Err(ContractError::invalid_field(
                    "minimum",
                    "must not exceed the maximum",
                ));
            }
        }
        Ok(())
    }
}

/// Declarative input schema of an operation (DESIGN.md 7.2: typed inputs,
/// validation rules, rejection of unknown fields).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputSchema {
    /// Declared fields; names must be unique.
    pub fields: Vec<FieldSpec>,
}

impl InputSchema {
    /// Creates a schema, validating every field and name uniqueness.
    ///
    /// # Errors
    ///
    /// Returns a structured error for invalid fields or duplicate names.
    pub fn try_new(fields: Vec<FieldSpec>) -> Result<Self, ContractError> {
        let schema = Self { fields };
        schema.validate()?;
        Ok(schema)
    }

    /// Re-validates the schema.
    ///
    /// # Errors
    ///
    /// Returns a structured error for invalid fields or duplicate names.
    pub fn validate(&self) -> Result<(), ContractError> {
        let mut seen: Vec<&str> = Vec::with_capacity(self.fields.len());
        for field in &self.fields {
            field.validate()?;
            if seen.contains(&field.name.as_str()) {
                return Err(ContractError::invalid_field(
                    "fields",
                    format!("duplicate field '{}'", field.name),
                ));
            }
            seen.push(&field.name);
        }
        Ok(())
    }

    /// Returns the spec for `name`, if declared.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&FieldSpec> {
        self.fields.iter().find(|field| field.name == name)
    }
}

/// Expected effect of an operation on project state (DESIGN.md 7.2:
/// expected effects). Orchestration (LM-005) uses this to decide revision
/// handling; the mock adapter bumps its revision only for
/// [`OperationEffect::MutatesScene`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationEffect {
    /// Reads state without changing it.
    Read,
    /// Changes scene state and produces a new revision.
    MutatesScene,
    /// Produces an artifact (render, export) without changing scene state.
    ProducesArtifact,
}

/// A versioned operation definition (DESIGN.md 7.2).
///
/// Definitions are data: any namespaced extension can be described and
/// registered without core importing adapter code. Nested schema parts
/// ([`InputSchema`], [`FieldSpec`]) carry no contract version of their own;
/// they are validated through the definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationDefinition {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Stable operation name, e.g. `mesh.create_cylinder`.
    pub name: OperationName,
    /// Operation schema version; must be at least 1.
    pub version: u32,
    /// Human-readable description; must be non-empty.
    pub description: String,
    /// Typed input schema; unknown fields in a request are rejected.
    pub input: InputSchema,
    /// Expected effects; must list at least one.
    pub effects: Vec<OperationEffect>,
    /// Whether repeating the operation has no additional effect.
    pub idempotent: bool,
}

impl OperationDefinition {
    /// Creates a definition with the current contract version, validating
    /// all fields.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for a version below 1, an
    /// empty description, an invalid input schema or empty effects.
    pub fn try_new(
        name: OperationName,
        version: u32,
        description: impl Into<String>,
        input: InputSchema,
        effects: Vec<OperationEffect>,
        idempotent: bool,
    ) -> Result<Self, ContractError> {
        let definition = Self {
            contract_version: CONTRACT_VERSION,
            name,
            version,
            description: description.into(),
            input,
            effects,
            idempotent,
        };
        definition.validate()?;
        Ok(definition)
    }

    /// Re-validates the definition, including its input schema.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions, or
    /// [`ContractError::InvalidField`] for a version below 1, an empty
    /// description, invalid schema fields or empty effects.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("operation definition", self.contract_version)?;
        if self.version < 1 {
            return Err(ContractError::invalid_field(
                "version",
                "must be at least 1",
            ));
        }
        if self.description.is_empty() {
            return Err(ContractError::invalid_field(
                "description",
                "must not be empty",
            ));
        }
        self.input.validate()?;
        if self.effects.is_empty() {
            return Err(ContractError::invalid_field(
                "effects",
                "must list at least one expected effect",
            ));
        }
        Ok(())
    }
}

/// Registry of operation definitions keyed by `(name, version)`.
///
/// Validation happens entirely before dispatch: [`Self::resolve`] finds the
/// definition for a request and [`Self::validate_arguments`] checks the
/// arguments against its schema. [`crate::backend::execute_operation`] adds
/// the backend capability check before the adapter is invoked.
#[derive(Debug, Clone, Default)]
pub struct OperationRegistry {
    definitions: BTreeMap<OperationName, BTreeMap<u32, OperationDefinition>>,
}

impl OperationRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a definition.
    ///
    /// # Errors
    ///
    /// Returns a structured error when the definition is invalid or when an
    /// operation with the same name and version is already registered.
    pub fn register(&mut self, definition: OperationDefinition) -> Result<(), ContractError> {
        definition.validate()?;
        let versions = self.definitions.entry(definition.name.clone()).or_default();
        if versions.contains_key(&definition.version) {
            return Err(ContractError::invalid_field(
                "definitions",
                format!(
                    "operation '{}' version {} is already registered",
                    definition.name, definition.version
                ),
            ));
        }
        versions.insert(definition.version, definition);
        Ok(())
    }

    /// Returns the definition for `(name, version)`, if registered.
    #[must_use]
    pub fn get(&self, name: &OperationName, version: u32) -> Option<&OperationDefinition> {
        self.definitions.get(name)?.get(&version)
    }

    /// Returns the registered versions of `name` in ascending order.
    #[must_use]
    pub fn versions(&self, name: &OperationName) -> Vec<u32> {
        self.definitions
            .get(name)
            .map(|versions| versions.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Iterates all registered definitions ordered by name, then version.
    pub fn definitions(&self) -> impl Iterator<Item = &OperationDefinition> {
        self.definitions
            .values()
            .flat_map(|versions| versions.values())
    }

    /// Resolves the definition a request validates against.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] tagged `operation` for an
    /// unknown operation; [`ContractError::InvalidField`] tagged `version`
    /// when the request pins no version but several are registered; or
    /// [`ContractError::UnsupportedVersion`] when the pinned version is not
    /// registered.
    pub fn resolve(
        &self,
        operation: &OperationName,
        version: Option<u32>,
    ) -> Result<&OperationDefinition, ContractError> {
        let versions = self.definitions.get(operation).ok_or_else(|| {
            ContractError::invalid_field("operation", format!("unknown operation '{operation}'"))
        })?;
        match version {
            None if versions.len() == 1 => Ok(versions
                .values()
                .next()
                .expect("registry holds exactly one version")),
            None => {
                let listed: Vec<String> = versions.keys().map(ToString::to_string).collect();
                Err(ContractError::invalid_field(
                    "version",
                    format!(
                        "operation '{operation}' is registered at versions [{}]; pin one explicitly",
                        listed.join(", ")
                    ),
                ))
            }
            Some(requested) => versions.get(&requested).ok_or_else(|| {
                let highest = *versions
                    .keys()
                    .next_back()
                    .expect("registry holds at least one version");
                ContractError::unsupported_version(
                    &format!("operation '{}' version", operation),
                    requested,
                    highest,
                )
            }),
        }
    }

    /// Resolves and fully validates a request: contract version, known
    /// operation, schema version and arguments.
    ///
    /// # Errors
    ///
    /// Returns [`OperationRequest::validate`] errors, [`Self::resolve`]
    /// errors or [`Self::validate_arguments`] errors.
    pub fn validate_request(
        &self,
        request: &OperationRequest,
    ) -> Result<&OperationDefinition, ContractError> {
        request.validate()?;
        let definition = self.resolve(&request.operation, request.version)?;
        self.validate_arguments(definition, &request.arguments)?;
        Ok(definition)
    }

    /// Validates arguments against a definition's input schema.
    ///
    /// Rejects unknown fields, missing required fields, wrong kinds,
    /// enum violations and range violations with field paths relative to
    /// `arguments` (e.g. `arguments.radius_m`).
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `arguments` is not a
    /// JSON object or violates the schema.
    pub fn validate_arguments(
        &self,
        definition: &OperationDefinition,
        arguments: &Value,
    ) -> Result<(), ContractError> {
        let Some(object) = arguments.as_object() else {
            return Err(ContractError::invalid_field(
                "arguments",
                "must be a JSON object",
            ));
        };

        // Reject unknown fields first: they are the schema violation users
        // hit most (typos, stale clients).
        for key in object.keys() {
            if definition.input.field(key).is_none() {
                return Err(ContractError::invalid_field(
                    format!("arguments.{key}"),
                    format!(
                        "unknown field for operation '{}' version {}",
                        definition.name, definition.version
                    ),
                ));
            }
        }

        for spec in &definition.input.fields {
            let path = format!("arguments.{}", spec.name);
            let Some(value) = object.get(&spec.name) else {
                if spec.required {
                    return Err(ContractError::invalid_field(
                        path,
                        "required field is missing",
                    ));
                }
                continue;
            };

            let kind_ok = match spec.kind {
                FieldKind::Boolean => value.is_boolean(),
                FieldKind::Integer => value.as_i64().is_some(),
                FieldKind::Number => value.is_number(),
                FieldKind::String => value.is_string(),
            };
            if !kind_ok {
                return Err(ContractError::invalid_field(
                    path,
                    format!("expected a JSON {}", spec.kind.label()),
                ));
            }

            if spec.kind == FieldKind::String && !spec.enum_values.is_empty() {
                let text = value.as_str().expect("string kind checked above");
                if !spec.enum_values.iter().any(|allowed| allowed == text) {
                    return Err(ContractError::invalid_field(
                        path,
                        format!(
                            "must be one of [{}]",
                            spec.enum_values
                                .iter()
                                .map(String::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    ));
                }
            }

            let number = match spec.kind {
                FieldKind::Number | FieldKind::Integer => value.as_f64(),
                FieldKind::Boolean | FieldKind::String => None,
            };
            if let Some(number) = number {
                if let Some(minimum) = spec.minimum
                    && number < minimum
                {
                    return Err(ContractError::invalid_field(
                        path,
                        format!("must be at least {minimum}"),
                    ));
                }
                if let Some(maximum) = spec.maximum
                    && number > maximum
                {
                    return Err(ContractError::invalid_field(
                        path,
                        format!("must be at most {maximum}"),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Builds a registry with the standard LM-004 operation set:
    /// `scene.describe`, `mesh.create_cylinder`, `view.render` and
    /// `project.export`.
    ///
    /// # Panics
    ///
    /// Panics if a standard definition is invalid; the definitions are
    /// static and validated by unit tests, so this cannot happen.
    #[must_use]
    pub fn standard() -> Self {
        let mut registry = Self::new();
        for definition in standard_definitions() {
            registry
                .register(definition)
                .expect("standard operation definitions are valid");
        }
        registry
    }
}

/// The standard LM-004 operation definitions (DESIGN.md 7.2 examples).
///
/// Names are domain-level and contain no engine names; backend-specific
/// operations arrive as namespaced extension definitions registered by the
/// adapter crate.
#[must_use]
pub fn standard_definitions() -> Vec<OperationDefinition> {
    let describe = OperationDefinition::try_new(
        OperationName::new("scene.describe").expect("static operation name"),
        1,
        "Describes the current scene state.",
        InputSchema::try_new(Vec::new()).expect("static input schema"),
        vec![OperationEffect::Read],
        true,
    )
    .expect("standard definition is valid");

    let create_cylinder = OperationDefinition::try_new(
        OperationName::new("mesh.create_cylinder").expect("static operation name"),
        1,
        "Creates a cylinder mesh object.",
        InputSchema::try_new(vec![
            FieldSpec::try_new(
                "radius_m",
                FieldKind::Number,
                true,
                "Cylinder radius in meters.",
            )
            .expect("static field")
            .with_minimum(0.0),
            FieldSpec::try_new(
                "height_m",
                FieldKind::Number,
                true,
                "Cylinder height in meters.",
            )
            .expect("static field")
            .with_minimum(0.0),
            FieldSpec::try_new(
                "segments",
                FieldKind::Integer,
                true,
                "Number of radial segments.",
            )
            .expect("static field")
            .with_minimum(3.0),
            FieldSpec::try_new(
                "object_id",
                FieldKind::String,
                true,
                "Stable identifier for the created object.",
            )
            .expect("static field"),
        ])
        .expect("static input schema"),
        vec![OperationEffect::MutatesScene],
        false,
    )
    .expect("standard definition is valid");

    let render = OperationDefinition::try_new(
        OperationName::new("view.render").expect("static operation name"),
        1,
        "Renders one view of the scene.",
        InputSchema::try_new(vec![
            FieldSpec::try_new("view", FieldKind::String, true, "View direction.")
                .expect("static field")
                .with_enum_values(
                    [
                        "front",
                        "back",
                        "left",
                        "right",
                        "top",
                        "bottom",
                        "perspective",
                    ]
                    .iter()
                    .map(|value| (*value).to_owned())
                    .collect(),
                ),
            FieldSpec::try_new(
                "width_px",
                FieldKind::Integer,
                true,
                "Image width in pixels.",
            )
            .expect("static field")
            .with_minimum(1.0),
            FieldSpec::try_new(
                "height_px",
                FieldKind::Integer,
                true,
                "Image height in pixels.",
            )
            .expect("static field")
            .with_minimum(1.0),
        ])
        .expect("static input schema"),
        vec![OperationEffect::ProducesArtifact],
        true,
    )
    .expect("standard definition is valid");

    let export = OperationDefinition::try_new(
        OperationName::new("project.export").expect("static operation name"),
        1,
        "Exports the project or scene in a supported format.",
        InputSchema::try_new(vec![
            FieldSpec::try_new(
                "format",
                FieldKind::String,
                true,
                "Export format token; the selected backend decides which formats it supports.",
            )
            .expect("static field"),
        ])
        .expect("static input schema"),
        vec![OperationEffect::ProducesArtifact],
        true,
    )
    .expect("standard definition is valid");

    vec![describe, create_cylinder, render, export]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCategory;
    use serde_json::json;

    fn definition(name: &str, version: u32) -> OperationDefinition {
        OperationDefinition::try_new(
            OperationName::new(name).unwrap(),
            version,
            format!("Definition {name} v{version}"),
            InputSchema::try_new(vec![
                FieldSpec::try_new("radius_m", FieldKind::Number, true, "Radius").unwrap(),
            ])
            .unwrap(),
            vec![OperationEffect::Read],
            true,
        )
        .unwrap()
    }

    fn request(operation: &str, version: Option<u32>, arguments: Value) -> OperationRequest {
        OperationRequest {
            contract_version: CONTRACT_VERSION,
            operation: OperationName::new(operation).unwrap(),
            version,
            arguments,
        }
    }

    #[test]
    fn standard_registry_holds_the_core_operations() {
        let registry = OperationRegistry::standard();
        for name in [
            "scene.describe",
            "mesh.create_cylinder",
            "view.render",
            "project.export",
        ] {
            let name = OperationName::new(name).unwrap();
            assert!(
                registry.get(&name, 1).is_some(),
                "standard registry is missing {name}"
            );
            assert_eq!(registry.versions(&name), vec![1]);
        }
        assert_eq!(registry.definitions().count(), 4);
    }

    #[test]
    fn duplicate_registrations_are_rejected() {
        let mut registry = OperationRegistry::new();
        registry.register(definition("demo.op", 1)).unwrap();
        let err = registry.register(definition("demo.op", 1)).unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "definitions"),
            "unexpected error: {err:?}"
        );
        // A different version of the same operation is fine.
        registry.register(definition("demo.op", 2)).unwrap();
    }

    #[test]
    fn unknown_operations_and_versions_are_rejected_with_structured_errors() {
        let mut registry = OperationRegistry::new();
        registry.register(definition("demo.op", 1)).unwrap();

        let err = registry
            .resolve(&OperationName::new("no.such_op").unwrap(), None)
            .unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "operation"),
            "unexpected error: {err:?}"
        );

        // Pinned but unregistered version -> UnsupportedVersion.
        let err = registry
            .resolve(&OperationName::new("demo.op").unwrap(), Some(7))
            .unwrap_err();
        assert_eq!(err.category(), ErrorCategory::UnsupportedVersion);
        match err {
            ContractError::UnsupportedVersion {
                found, supported, ..
            } => {
                assert_eq!(found, 7);
                assert_eq!(supported, 1);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn unpinned_versions_are_ambiguous_when_several_are_registered() {
        let mut registry = OperationRegistry::new();
        registry.register(definition("demo.op", 1)).unwrap();
        registry.register(definition("demo.op", 2)).unwrap();

        let err = registry
            .resolve(&OperationName::new("demo.op").unwrap(), None)
            .unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "version"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn versioned_schemas_select_the_pinned_version() {
        let mut registry = OperationRegistry::new();
        let mut v1 = definition("demo.op", 1);
        v1.input = InputSchema::try_new(vec![
            FieldSpec::try_new("segments", FieldKind::Integer, true, "Segments")
                .unwrap()
                .with_minimum(3.0),
        ])
        .unwrap();
        let mut v2 = definition("demo.op", 2);
        v2.input = InputSchema::try_new(vec![
            FieldSpec::try_new("segments", FieldKind::Integer, true, "Segments")
                .unwrap()
                .with_minimum(4.0),
        ])
        .unwrap();
        registry.register(v1).unwrap();
        registry.register(v2).unwrap();

        // Pinned v1 accepts 3 segments; pinned v2 rejects them.
        let ok = request("demo.op", Some(1), json!({ "segments": 3 }));
        registry.validate_request(&ok).unwrap();
        let stale = request("demo.op", Some(2), json!({ "segments": 3 }));
        let err = registry.validate_request(&stale).unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "arguments.segments"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn arguments_reject_unknown_fields_and_missing_required() {
        let registry = OperationRegistry::new();
        let definition = definition("demo.op", 1); // requires radius_m

        let err = registry
            .validate_arguments(&definition, &json!({ "radius_m": 1.0, "bogus": true }))
            .unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "arguments.bogus"),
            "unexpected error: {err:?}"
        );

        let err = registry
            .validate_arguments(&definition, &json!({}))
            .unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "arguments.radius_m"),
            "unexpected error: {err:?}"
        );

        let err = registry
            .validate_arguments(&definition, &json!(42))
            .unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "arguments"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn arguments_enforce_kinds_enums_and_ranges() {
        let registry = OperationRegistry::new();
        let mut spec = FieldSpec::try_new("view", FieldKind::String, true, "View").unwrap();
        spec.enum_values = vec!["front".into(), "top".into()];
        let mut count = FieldSpec::try_new("count", FieldKind::Integer, true, "Count").unwrap();
        count.minimum = Some(1.0);
        count.maximum = Some(10.0);
        let definition = OperationDefinition::try_new(
            OperationName::new("demo.op").unwrap(),
            1,
            "Demo",
            InputSchema::try_new(vec![spec, count]).unwrap(),
            vec![OperationEffect::Read],
            true,
        )
        .unwrap();

        registry
            .validate_arguments(&definition, &json!({ "view": "front", "count": 4 }))
            .unwrap();

        // Enum violation.
        let err = registry
            .validate_arguments(&definition, &json!({ "view": "sideways", "count": 4 }))
            .unwrap_err();
        assert!(matches!(
            err,
            ContractError::InvalidField { ref field, .. } if field == "arguments.view"
        ));

        // Range violations.
        let err = registry
            .validate_arguments(&definition, &json!({ "view": "top", "count": 0 }))
            .unwrap_err();
        assert!(matches!(
            err,
            ContractError::InvalidField { ref field, .. } if field == "arguments.count"
        ));
        let err = registry
            .validate_arguments(&definition, &json!({ "view": "top", "count": 11 }))
            .unwrap_err();
        assert!(matches!(
            err,
            ContractError::InvalidField { ref field, .. } if field == "arguments.count"
        ));

        // Kind violations: fractional integer, wrong string type.
        let err = registry
            .validate_arguments(&definition, &json!({ "view": "top", "count": 2.5 }))
            .unwrap_err();
        assert!(matches!(
            err,
            ContractError::InvalidField { ref field, .. } if field == "arguments.count"
        ));
        let err = registry
            .validate_arguments(&definition, &json!({ "view": 7, "count": 2 }))
            .unwrap_err();
        assert!(matches!(
            err,
            ContractError::InvalidField { ref field, .. } if field == "arguments.view"
        ));
    }

    #[test]
    fn definitions_validate_their_schema_and_effects() {
        // Version must be at least 1.
        let mut bad = definition("demo.op", 1);
        bad.version = 0;
        assert!(bad.validate().is_err());

        // Effects must not be empty.
        let mut bad = definition("demo.op", 1);
        bad.effects.clear();
        assert!(bad.validate().is_err());

        // Duplicate field names are rejected.
        let duplicated = InputSchema::try_new(vec![
            FieldSpec::try_new("x", FieldKind::Number, true, "First").unwrap(),
            FieldSpec::try_new("x", FieldKind::Number, false, "Second").unwrap(),
        ]);
        assert!(duplicated.is_err());

        // Enum values on non-string fields and inverted ranges are rejected.
        let mut spec = FieldSpec::try_new("n", FieldKind::Number, true, "N").unwrap();
        spec.enum_values = vec!["1".into()];
        assert!(spec.validate().is_err());
        let spec = FieldSpec::try_new("n", FieldKind::Number, true, "N")
            .unwrap()
            .with_minimum(5.0)
            .with_maximum(1.0);
        assert!(spec.validate().is_err());
        let spec = FieldSpec::try_new("s", FieldKind::String, true, "S")
            .unwrap()
            .with_minimum(0.0);
        assert!(spec.validate().is_err());

        // Stale contract versions are rejected.
        let mut stale = definition("demo.op", 1);
        stale.contract_version = CONTRACT_VERSION + 1;
        let err = stale.validate().unwrap_err();
        assert_eq!(err.category(), ErrorCategory::UnsupportedVersion);
    }
}
