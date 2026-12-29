//! Model provider contracts (LM-011; DESIGN.md 5.2, 13).
//!
//! This module defines the provider-independent contract every model
//! provider adapter implements and every consumer (CLI, orchestration, vision
//! service) depends on:
//!
//! - **Normalized requests**: [`ProviderRequest`] carries roles, text and
//!   image parts, tool schemas and generation limits (DESIGN.md 5.2:
//!   "Normalize requests into roles, text, image references, tool schemas,
//!   and generation limits"). Provider-specific wire formats stay in
//!   adapters.
//! - **Normalized responses**: [`ProviderResponse`] carries text, tool
//!   calls, finish reason and usage. Tool-call arguments are validated
//!   against the offered [`ToolSchema`] by adapters, because model output is
//!   untrusted (DESIGN.md 13.1) and must be checked locally "even if the
//!   provider claims to enforce it" (DESIGN.md 5.2).
//! - **Capability descriptors**: [`ProviderCapabilities`] with the explicit
//!   [`CapabilityState`] machine `Unavailable` / `Configured` / `Verified`.
//!   Protocol compatibility alone does not guarantee vision or structured
//!   tool calls (DESIGN.md 5.2), so features start unavailable or merely
//!   configured and are verified by [`ProviderAdapter::probe`].
//! - **Structured failures**: [`ProviderFailure`] with typed kinds
//!   (transport, timeout, cancellation, HTTP status classes, malformed
//!   payloads, schema mismatches, unsupported features, …) and a mapping
//!   onto the single [`ContractError`] taxonomy (DESIGN.md 11.4).
//!
//! The types here are internal service contracts, like LM-005's
//! [`crate::run::PlannedAction`]: they are not persisted or exchanged
//! documents, carry no `contract_version` and need no standalone fixtures
//! (`docs/contract-compatibility.md` §7). The exchanged wire format is
//! OpenAI's, defined by the endpoint, and lives in the adapter crates.
//!
//! Cancellation reuses [`crate::backend::CancellationToken`]: adapters must
//! check it before sending and while waiting for the exchange, returning
//! [`ProviderFailureKind::Cancelled`] when it fires.

use crate::backend::CancellationToken;
use crate::error::ContractError;
use crate::id::validate_token;
use serde_json::Value;
use std::fmt;

/// Hard cap on a single in-memory image payload, in bytes.
///
/// Adapters enforce their own (smaller, configurable) cap before building a
/// request; this constant is the fail-safe ceiling for the in-memory type
/// (DESIGN.md 13.3: "Limit request sizes").
pub const MAX_PROVIDER_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// Maximum nesting depth accepted for [`SchemaField`] trees.
///
/// Enforced at construction; validation recursion is bounded by the schema
/// depth, so untrusted values cannot drive unbounded recursion.
pub const MAX_SCHEMA_DEPTH: usize = 32;

/// Raster media types accepted for [`ProviderImage`] (DESIGN.md 6.1:
/// "common raster images").
pub const KNOWN_IMAGE_MEDIA_TYPES: [&str; 4] =
    ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// The conversation role of a [`ProviderMessage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderRole {
    /// System-level instructions.
    System,
    /// User input (text and/or images).
    User,
    /// Prior assistant output (conversation history).
    Assistant,
    /// Result of a tool call.
    Tool,
}

/// An image payload for a request part.
///
/// Validated on construction: the media type must be one of
/// [`KNOWN_IMAGE_MEDIA_TYPES`], the data must be non-empty and within
/// [`MAX_PROVIDER_IMAGE_BYTES`]. Adapters additionally enforce their
/// configurable cap and encode the payload for the wire (e.g. `data:` URLs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderImage {
    /// Normalized (lower-case, trimmed) media type, e.g. `"image/png"`.
    pub media_type: String,
    /// Raw image bytes.
    pub data: Vec<u8>,
}

impl ProviderImage {
    /// Creates and validates an image payload.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for unknown media types,
    /// empty data or data above [`MAX_PROVIDER_IMAGE_BYTES`].
    pub fn try_new(media_type: impl Into<String>, data: Vec<u8>) -> Result<Self, ContractError> {
        let media_type = media_type.into().trim().to_ascii_lowercase();
        if !KNOWN_IMAGE_MEDIA_TYPES.contains(&media_type.as_str()) {
            return Err(ContractError::invalid_field(
                "media_type",
                format!(
                    "unsupported image media type '{media_type}'; supported: {}",
                    KNOWN_IMAGE_MEDIA_TYPES.join(", ")
                ),
            ));
        }
        if data.is_empty() {
            return Err(ContractError::invalid_field(
                "data",
                "image payload must not be empty",
            ));
        }
        if data.len() > MAX_PROVIDER_IMAGE_BYTES {
            return Err(ContractError::invalid_field(
                "data",
                format!(
                    "image payload of {} bytes exceeds the hard cap of {MAX_PROVIDER_IMAGE_BYTES} bytes",
                    data.len()
                ),
            ));
        }
        Ok(Self { media_type, data })
    }
}

/// One part of a [`ProviderMessage`]: text or an image.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentPart {
    /// Text content; must not be empty.
    Text(String),
    /// Image content.
    Image(ProviderImage),
}

/// A message in a provider request: a role plus non-empty content parts.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderMessage {
    /// Conversation role.
    pub role: ProviderRole,
    /// Content parts; at least one, text parts non-empty.
    pub parts: Vec<ContentPart>,
    /// Identifier of the tool call this message answers. Wire protocols
    /// require it on [`ProviderRole::Tool`] messages to correlate results;
    /// it is `None` for all other roles.
    pub tool_call_id: Option<String>,
}

impl ProviderMessage {
    /// Creates and validates a message for a non-tool role.
    ///
    /// Tool results must be created with [`Self::tool_result`], which
    /// carries the tool-call correlation id the wire protocol requires.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for [`ProviderRole::Tool`],
    /// empty part lists or empty text parts.
    pub fn try_new(role: ProviderRole, parts: Vec<ContentPart>) -> Result<Self, ContractError> {
        if role == ProviderRole::Tool {
            return Err(ContractError::invalid_field(
                "role",
                "tool messages must be created with ProviderMessage::tool_result",
            ));
        }
        Self::validate_parts(&parts)?;
        Ok(Self {
            role,
            parts,
            tool_call_id: None,
        })
    }

    /// Creates a tool-result message answering the tool call `tool_call_id`.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty correlation id,
    /// empty part lists or empty text parts.
    pub fn tool_result(
        tool_call_id: impl Into<String>,
        parts: Vec<ContentPart>,
    ) -> Result<Self, ContractError> {
        let tool_call_id = tool_call_id.into();
        if tool_call_id.is_empty() {
            return Err(ContractError::invalid_field(
                "tool_call_id",
                "tool messages must reference a tool call",
            ));
        }
        Self::validate_parts(&parts)?;
        Ok(Self {
            role: ProviderRole::Tool,
            parts,
            tool_call_id: Some(tool_call_id),
        })
    }

    fn validate_parts(parts: &[ContentPart]) -> Result<(), ContractError> {
        if parts.is_empty() {
            return Err(ContractError::invalid_field(
                "parts",
                "message must contain at least one content part",
            ));
        }
        for (index, part) in parts.iter().enumerate() {
            if let ContentPart::Text(text) = part
                && text.is_empty()
            {
                return Err(ContractError::invalid_field(
                    format!("parts[{index}].text"),
                    "text parts must not be empty",
                ));
            }
        }
        Ok(())
    }
}

/// Generation limits applied to a request (DESIGN.md 5.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GenerationLimits {
    /// Maximum number of tokens to generate; must be positive when set.
    pub max_output_tokens: Option<u32>,
    /// Sampling temperature in `0.0 ..= 2.0`; must be finite when set.
    pub temperature: Option<f64>,
}

impl GenerationLimits {
    /// Creates and validates generation limits.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for zero token limits or
    /// temperatures that are non-finite or outside `0.0 ..= 2.0`.
    pub fn try_new(
        max_output_tokens: Option<u32>,
        temperature: Option<f64>,
    ) -> Result<Self, ContractError> {
        if max_output_tokens == Some(0) {
            return Err(ContractError::invalid_field(
                "max_output_tokens",
                "must be positive when set",
            ));
        }
        if let Some(temperature) = temperature {
            if !temperature.is_finite() {
                return Err(ContractError::non_finite("temperature"));
            }
            if !(0.0..=2.0).contains(&temperature) {
                return Err(ContractError::invalid_field(
                    "temperature",
                    format!("must be within 0.0 ..= 2.0, got {temperature}"),
                ));
            }
        }
        Ok(Self {
            max_output_tokens,
            temperature,
        })
    }
}

/// The kind of JSON value a [`SchemaField`] accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SchemaKind {
    /// JSON boolean.
    Boolean,
    /// JSON integer (no fractional part).
    Integer,
    /// JSON number (integer or fractional).
    Number,
    /// JSON string.
    String,
    /// JSON array of values matching [`SchemaField::items`].
    Array,
    /// JSON object whose members match [`SchemaField::fields`]; unknown
    /// members are rejected (fail-closed, strict structured output).
    Object,
}

impl SchemaKind {
    /// Lower-case label used in validation messages.
    fn label(self) -> &'static str {
        match self {
            Self::Boolean => "boolean",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::String => "string",
            Self::Array => "array",
            Self::Object => "object",
        }
    }

    /// Whether range constraints (`minimum`/`maximum`) apply to this kind.
    fn is_numeric(self) -> bool {
        matches!(self, Self::Integer | Self::Number)
    }
}

/// One field of a [`ResponseSchema`] or tool parameter schema.
///
/// Constructed through the kind-specific constructors so that children are
/// validated with the parent and nesting depth stays within
/// [`MAX_SCHEMA_DEPTH`].
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaField {
    /// Field name (identifier token: non-empty, no whitespace or control
    /// characters, at most 128 characters).
    pub name: String,
    /// Accepted JSON value kind.
    pub kind: SchemaKind,
    /// Whether the field must be present in objects.
    pub required: bool,
    /// Human-readable description; carried into generated wire schemas.
    pub description: String,
    /// Allowed values; only for [`SchemaKind::String`], empty when unset.
    pub enum_values: Vec<String>,
    /// Inclusive lower bound; only for numeric kinds.
    pub minimum: Option<f64>,
    /// Inclusive upper bound; only for numeric kinds.
    pub maximum: Option<f64>,
    /// Element schema; only for [`SchemaKind::Array`].
    pub items: Option<Box<SchemaField>>,
    /// Member schemas; only for [`SchemaKind::Object`].
    pub fields: Option<Vec<SchemaField>>,
}

impl SchemaField {
    fn base(name: &str, kind: SchemaKind, required: bool) -> Result<Self, ContractError> {
        validate_token("schema field", name)?;
        Ok(Self {
            name: name.to_owned(),
            kind,
            required,
            description: String::new(),
            enum_values: Vec::new(),
            minimum: None,
            maximum: None,
            items: None,
            fields: None,
        })
    }

    /// Creates a scalar field.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidId`] for invalid names.
    pub fn scalar(name: &str, kind: SchemaKind, required: bool) -> Result<Self, ContractError> {
        Self::base(name, kind, required)
    }

    /// Creates an array field whose elements must match `item`.
    ///
    /// # Errors
    ///
    /// Propagates the item's validation errors and reports nesting that
    /// exceeds [`MAX_SCHEMA_DEPTH`].
    pub fn array(name: &str, required: bool, item: Self) -> Result<Self, ContractError> {
        let mut field = Self::base(name, SchemaKind::Array, required)?;
        field.items = Some(Box::new(item));
        field.validate_nested(1)?;
        Ok(field)
    }

    /// Creates an object field whose members must match `fields`.
    ///
    /// # Errors
    ///
    /// Propagates member validation errors (including duplicate member
    /// names) and reports nesting that exceeds [`MAX_SCHEMA_DEPTH`].
    pub fn object(name: &str, required: bool, fields: Vec<Self>) -> Result<Self, ContractError> {
        let mut field = Self::base(name, SchemaKind::Object, required)?;
        let mut seen: Vec<&str> = Vec::with_capacity(fields.len());
        for member in &fields {
            if seen.contains(&member.name.as_str()) {
                return Err(ContractError::invalid_field(
                    format!("{}.{}", field.name, member.name),
                    "duplicate field name",
                ));
            }
            seen.push(&member.name);
        }
        field.fields = Some(fields);
        field.validate_nested(1)?;
        Ok(field)
    }

    /// Sets the human-readable description.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Restricts a string field to `values`.
    ///
    /// # Panics
    ///
    /// Panics when the field is not a string kind or contains an empty
    /// value; build-time API misuse is a programming error, and `validate()`
    /// re-checks the constraint for mutated values.
    #[must_use]
    pub fn with_enum(mut self, values: Vec<String>) -> Self {
        assert!(
            self.kind == SchemaKind::String,
            "enum_values apply to string fields only"
        );
        assert!(
            !values.iter().any(String::is_empty),
            "enum_values must not contain empty values"
        );
        self.enum_values = values;
        self
    }

    /// Sets inclusive numeric bounds on a numeric field.
    ///
    /// # Panics
    ///
    /// Panics when the field is not numeric or `minimum > maximum`; build-
    /// time API misuse is a programming error, and `validate()` re-checks
    /// the constraint for mutated values.
    #[must_use]
    pub fn with_bounds(mut self, minimum: Option<f64>, maximum: Option<f64>) -> Self {
        assert!(
            self.kind.is_numeric(),
            "bounds apply to numeric fields only"
        );
        assert!(
            !(minimum.is_some() && maximum.is_some() && minimum.unwrap() > maximum.unwrap()),
            "minimum must not exceed maximum"
        );
        self.minimum = minimum;
        self.maximum = maximum;
        self
    }

    /// Re-validates the field, its name and its whole subtree.
    ///
    /// # Errors
    ///
    /// Returns structured errors for invalid names, enum values on non-
    /// string fields, bounds on non-numeric fields, inverted or non-finite
    /// bounds, missing children for array/object kinds, duplicate member
    /// names and excessive nesting.
    pub fn validate(&self) -> Result<(), ContractError> {
        self.validate_nested(0)
    }

    fn validate_nested(&self, depth: usize) -> Result<(), ContractError> {
        if depth > MAX_SCHEMA_DEPTH {
            return Err(ContractError::invalid_field(
                "schema",
                format!("schema nesting exceeds the maximum depth of {MAX_SCHEMA_DEPTH}"),
            ));
        }
        validate_token("schema field", &self.name)?;
        if !self.enum_values.is_empty() {
            if self.kind != SchemaKind::String {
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
            for bound in [self.minimum, self.maximum].into_iter().flatten() {
                if !bound.is_finite() {
                    return Err(ContractError::invalid_field(
                        "bounds",
                        "range bounds must be finite",
                    ));
                }
            }
            if let (Some(minimum), Some(maximum)) = (self.minimum, self.maximum)
                && minimum > maximum
            {
                return Err(ContractError::invalid_field(
                    "minimum",
                    format!("minimum {minimum} exceeds maximum {maximum}"),
                ));
            }
        }
        match self.kind {
            SchemaKind::Array => {
                let item = self.items.as_ref().ok_or_else(|| {
                    ContractError::invalid_field("items", "array fields require an item schema")
                })?;
                item.validate_nested(depth + 1)?;
            }
            SchemaKind::Object => {
                let fields = self.fields.as_ref().ok_or_else(|| {
                    ContractError::invalid_field("fields", "object fields require member schemas")
                })?;
                let mut seen: Vec<&str> = Vec::with_capacity(fields.len());
                for member in fields {
                    if seen.contains(&member.name.as_str()) {
                        return Err(ContractError::invalid_field(
                            format!("{}.{}", self.name, member.name),
                            "duplicate field name",
                        ));
                    }
                    seen.push(&member.name);
                    member.validate_nested(depth + 1)?;
                }
            }
            SchemaKind::Boolean | SchemaKind::Integer | SchemaKind::Number | SchemaKind::String => {
                if self.items.is_some() || self.fields.is_some() {
                    return Err(ContractError::invalid_field(
                        "items",
                        format!(
                            "scalar fields (kind '{}') must not carry children",
                            self.kind.label()
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Validates one JSON value against this field.
    ///
    /// `path` prefixes the reported field path (relative to the enclosing
    /// document). Unknown object members are rejected; integers must not
    /// carry a fractional part.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] (category `invalid_input`)
    /// when the value does not match the declared schema.
    pub fn validate_value(&self, value: &Value, path: &str) -> Result<(), ContractError> {
        let field = |reason: String| ContractError::invalid_field(path.to_owned(), reason);
        match self.kind {
            SchemaKind::Boolean => {
                if !value.is_boolean() {
                    return Err(field(format!(
                        "expected boolean, got {}",
                        value_kind(value)
                    )));
                }
            }
            SchemaKind::Integer => {
                if !(value.is_i64() || value.is_u64()) {
                    return Err(field(format!(
                        "expected integer, got {}",
                        value_kind(value)
                    )));
                }
            }
            SchemaKind::Number => {
                if !value.is_number() {
                    return Err(field(format!("expected number, got {}", value_kind(value))));
                }
                let number = value
                    .as_f64()
                    .ok_or_else(|| field("number is not representable as f64".to_owned()))?;
                if !number.is_finite() {
                    return Err(field("number must be finite".to_owned()));
                }
                if let Some(minimum) = self.minimum
                    && number < minimum
                {
                    return Err(field(format!("must be >= {minimum}, got {number}")));
                }
                if let Some(maximum) = self.maximum
                    && number > maximum
                {
                    return Err(field(format!("must be <= {maximum}, got {number}")));
                }
            }
            SchemaKind::String => {
                let text = value
                    .as_str()
                    .ok_or_else(|| field(format!("expected string, got {}", value_kind(value))))?;
                if !self.enum_values.is_empty() && !self.enum_values.iter().any(|v| v == text) {
                    return Err(field(format!(
                        "'{text}' is not one of the allowed values: {}",
                        self.enum_values.join(", ")
                    )));
                }
            }
            SchemaKind::Array => {
                let items = value
                    .as_array()
                    .ok_or_else(|| field(format!("expected array, got {}", value_kind(value))))?;
                let item = self
                    .items
                    .as_ref()
                    .ok_or_else(|| field("array fields require an item schema".to_owned()))?;
                for (index, element) in items.iter().enumerate() {
                    item.validate_value(element, &format!("{path}[{index}]"))?;
                }
            }
            SchemaKind::Object => {
                let object = value
                    .as_object()
                    .ok_or_else(|| field(format!("expected object, got {}", value_kind(value))))?;
                let members = self
                    .fields
                    .as_ref()
                    .ok_or_else(|| field("object fields require member schemas".to_owned()))?;
                for member in members {
                    match object.get(&member.name) {
                        Some(member_value) => member
                            .validate_value(member_value, &format!("{}.{}", path, member.name))?,
                        None if member.required => {
                            return Err(field(format!("missing required field '{}'", member.name)));
                        }
                        None => {}
                    }
                }
                for key in object.keys() {
                    if !members.iter().any(|member| &member.name == key) {
                        return Err(field(format!(
                            "unknown field '{key}'; additional properties are not allowed"
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Names a JSON value's kind for validation messages.
fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) => {
            if number.is_i64() || number.is_u64() {
                "integer"
            } else {
                "number"
            }
        }
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// A named structured-output schema: an object with declared members.
///
/// Adapters request it from endpoints that support structured output and
/// validate responses locally regardless (DESIGN.md 5.2).
#[derive(Debug, Clone, PartialEq)]
pub struct ResponseSchema {
    /// Schema name (identifier token); carried into wire requests.
    pub name: String,
    /// Object members; at least one, names unique.
    pub fields: Vec<SchemaField>,
}

impl ResponseSchema {
    /// Creates and validates a response schema.
    ///
    /// # Errors
    ///
    /// Returns structured errors for invalid names, empty member lists,
    /// duplicate names or invalid members.
    pub fn try_new(
        name: impl Into<String>,
        fields: Vec<SchemaField>,
    ) -> Result<Self, ContractError> {
        let name = name.into();
        validate_token("response schema", &name)?;
        if fields.is_empty() {
            return Err(ContractError::invalid_field(
                "fields",
                "response schema must declare at least one field",
            ));
        }
        let mut seen: Vec<&str> = Vec::with_capacity(fields.len());
        for field in &fields {
            field.validate()?;
            if seen.contains(&field.name.as_str()) {
                return Err(ContractError::invalid_field(
                    "fields",
                    format!("duplicate field '{}'", field.name),
                ));
            }
            seen.push(&field.name);
        }
        Ok(Self { name, fields })
    }

    /// Re-validates the schema and every member.
    ///
    /// # Errors
    ///
    /// As [`Self::try_new`].
    pub fn validate(&self) -> Result<(), ContractError> {
        validate_token("response schema", &self.name)?;
        if self.fields.is_empty() {
            return Err(ContractError::invalid_field(
                "fields",
                "response schema must declare at least one field",
            ));
        }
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

    /// Validates a JSON value (the parsed structured response) against the
    /// schema's object members.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when the value is not an
    /// object or any member violates the schema.
    pub fn validate_value(&self, value: &Value) -> Result<(), ContractError> {
        self.validate()?;
        let object = value.as_object().ok_or_else(|| {
            ContractError::invalid_field("$", format!("expected object, got {}", value_kind(value)))
        })?;
        for field in &self.fields {
            match object.get(&field.name) {
                Some(member) => {
                    field.validate_value(member, &field.name)?;
                }
                None if field.required => {
                    return Err(ContractError::invalid_field(
                        field.name.clone(),
                        "missing required field",
                    ));
                }
                None => {}
            }
        }
        for key in object.keys() {
            if !self.fields.iter().any(|field| &field.name == key) {
                return Err(ContractError::invalid_field(
                    "$",
                    format!("unknown field '{key}'; additional properties are not allowed"),
                ));
            }
        }
        Ok(())
    }
}

/// A tool a provider may call, with its validated parameter schema.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSchema {
    /// Tool name (identifier token); unique within a request.
    pub name: String,
    /// Human-readable description; must not be empty.
    pub description: String,
    /// Parameter schema (object shape of the tool's `arguments`).
    pub parameters: ResponseSchema,
}

impl ToolSchema {
    /// Creates and validates a tool schema.
    ///
    /// # Errors
    ///
    /// Returns structured errors for invalid names or empty descriptions.
    pub fn try_new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: ResponseSchema,
    ) -> Result<Self, ContractError> {
        let name = name.into();
        let description = description.into();
        validate_token("tool", &name)?;
        if description.is_empty() {
            return Err(ContractError::invalid_field(
                "description",
                "must not be empty",
            ));
        }
        parameters.validate()?;
        Ok(Self {
            name,
            description,
            parameters,
        })
    }
}

/// A normalized provider request (DESIGN.md 5.2).
///
/// Adapters re-validate defensively before sending (DESIGN.md 13.1:
/// "Validate schemas, sizes, paths, and capabilities before acting").
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderRequest {
    /// Conversation messages; at least one.
    pub messages: Vec<ProviderMessage>,
    /// Generation limits.
    pub limits: GenerationLimits,
    /// Tools offered to the provider; names unique. Empty when no tools.
    pub tools: Vec<ToolSchema>,
    /// Structured-output schema requested when the endpoint supports it.
    pub response_schema: Option<ResponseSchema>,
}

impl ProviderRequest {
    /// Creates and validates a request with the given messages and limits.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for empty message lists.
    pub fn try_new(
        messages: Vec<ProviderMessage>,
        limits: GenerationLimits,
    ) -> Result<Self, ContractError> {
        if messages.is_empty() {
            return Err(ContractError::invalid_field(
                "messages",
                "request must contain at least one message",
            ));
        }
        Ok(Self {
            messages,
            limits,
            tools: Vec::new(),
            response_schema: None,
        })
    }

    /// Re-validates the whole request, including tools and schema.
    ///
    /// # Errors
    ///
    /// Returns structured errors for empty messages, duplicate tool names or
    /// invalid tools/schemas.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.messages.is_empty() {
            return Err(ContractError::invalid_field(
                "messages",
                "request must contain at least one message",
            ));
        }
        let mut seen: Vec<&str> = Vec::with_capacity(self.tools.len());
        for tool in &self.tools {
            validate_token("tool", &tool.name)?;
            if tool.description.is_empty() {
                return Err(ContractError::invalid_field(
                    "description",
                    "must not be empty",
                ));
            }
            if seen.contains(&tool.name.as_str()) {
                return Err(ContractError::invalid_field(
                    "tools",
                    format!("duplicate tool '{}'", tool.name),
                ));
            }
            seen.push(&tool.name);
            tool.parameters.validate()?;
        }
        if let Some(schema) = &self.response_schema {
            schema.validate()?;
        }
        Ok(())
    }
}

/// Why a provider stopped generating (normalized finish reasons).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishReason {
    /// Natural stop (wire token `stop`).
    Stop,
    /// Length limit reached (wire token `length`).
    Length,
    /// The provider emitted tool calls (wire token `tool_calls`).
    ToolCalls,
    /// Content filter intervened (wire token `content_filter`).
    ContentFilter,
    /// Any other wire token, preserved verbatim.
    Other(String),
}

/// Token usage reported by the provider; all fields optional because local
/// endpoints vary in what they report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProviderUsage {
    /// Prompt tokens consumed, when reported.
    pub prompt_tokens: Option<u64>,
    /// Completion tokens generated, when reported.
    pub completion_tokens: Option<u64>,
    /// Total tokens, when reported.
    pub total_tokens: Option<u64>,
}

/// A tool call emitted by the provider.
///
/// Adapters validate `arguments` against the offered [`ToolSchema`] before
/// returning the response (DESIGN.md 5.2: validate every returned operation
/// against the local schema).
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderToolCall {
    /// Provider-assigned call id (may be empty when the endpoint omits it).
    pub id: String,
    /// Name of the offered tool that was called.
    pub name: String,
    /// Raw arguments; validated against the tool's parameter schema.
    pub arguments: Value,
}

/// A normalized provider response.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderResponse {
    /// Generated text; `None` when the provider emitted only tool calls or
    /// the endpoint returned `null` content.
    pub text: Option<String>,
    /// Tool calls emitted by the provider (validated arguments).
    pub tool_calls: Vec<ProviderToolCall>,
    /// Why generation stopped.
    pub finish_reason: FinishReason,
    /// Token usage, when reported.
    pub usage: Option<ProviderUsage>,
    /// Model identifier echoed by the endpoint, when reported. It may
    /// differ from the requested model; callers record it as provenance.
    pub model: Option<String>,
}

impl ProviderResponse {
    /// Whether the response carries at least one tool call.
    #[must_use]
    pub fn has_tool_calls(&self) -> bool {
        !self.tool_calls.is_empty()
    }
}

/// Verification state of one provider capability.
///
/// The explicit distinction between [`CapabilityState::Configured`] and
/// [`CapabilityState::Verified`] is required by DESIGN.md 5.2 ("Protocol
/// compatibility alone does not guarantee vision or structured tool calls")
/// and documented in `docs/provider-contract.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CapabilityState {
    /// Not supported: undeclared, probe-rejected, or endpoint-rejected at
    /// runtime. Requests needing the capability are refused with
    /// [`crate::error::ErrorCategory::MissingCapability`].
    Unavailable,
    /// Declared by configuration but not yet verified by a probe.
    Configured,
    /// Verified by an explicit probe request to the configured endpoint.
    Verified,
}

/// The capability descriptor of one provider (DESIGN.md 5.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCapabilities {
    /// Image input support state.
    pub image_input: CapabilityState,
    /// Tool-call support state.
    pub tool_calls: CapabilityState,
    /// Structured-output (`response_format`) support state.
    pub structured_output: CapabilityState,
    /// Streaming support state. LM-011 adapters do not implement streaming;
    /// the field exists so the descriptor covers the DESIGN.md 5.2
    /// enumeration and stays `Unavailable` until a streaming adapter lands.
    pub streaming: CapabilityState,
    /// Declared context window in tokens, when known. Not probed.
    pub context_limit_tokens: Option<u64>,
    /// Image media types the endpoint accepts (subset of
    /// [`KNOWN_IMAGE_MEDIA_TYPES`]); empty when not declared.
    pub supported_image_formats: Vec<String>,
}

impl ProviderCapabilities {
    /// Creates a descriptor with every capability [`CapabilityState::Unavailable`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            image_input: CapabilityState::Unavailable,
            tool_calls: CapabilityState::Unavailable,
            structured_output: CapabilityState::Unavailable,
            streaming: CapabilityState::Unavailable,
            context_limit_tokens: None,
            supported_image_formats: Vec::new(),
        }
    }

    /// Creates a descriptor from configuration declarations: declared
    /// features start [`CapabilityState::Configured`], undeclared features
    /// start [`CapabilityState::Unavailable`]. Streaming is never declared
    /// available in LM-011 (no adapter implements it).
    #[must_use]
    pub fn from_declared(
        image_input: bool,
        tool_calls: bool,
        structured_output: bool,
        context_limit_tokens: Option<u64>,
        supported_image_formats: Vec<String>,
    ) -> Self {
        let declared = |yes: bool| {
            if yes {
                CapabilityState::Configured
            } else {
                CapabilityState::Unavailable
            }
        };
        Self {
            image_input: declared(image_input),
            tool_calls: declared(tool_calls),
            structured_output: declared(structured_output),
            streaming: CapabilityState::Unavailable,
            context_limit_tokens,
            supported_image_formats,
        }
    }

    /// Whether image-input requests may be sent (state is not
    /// [`CapabilityState::Unavailable`]).
    #[must_use]
    pub fn image_input_available(&self) -> bool {
        self.image_input != CapabilityState::Unavailable
    }

    /// Whether tool-call requests may be sent.
    #[must_use]
    pub fn tool_calls_available(&self) -> bool {
        self.tool_calls != CapabilityState::Unavailable
    }

    /// Whether structured-output requests may be sent.
    #[must_use]
    pub fn structured_output_available(&self) -> bool {
        self.structured_output != CapabilityState::Unavailable
    }
}

impl Default for ProviderCapabilities {
    fn default() -> Self {
        Self::new()
    }
}

/// The kind of a structured provider failure.
///
/// Kinds are mapped onto the [`ContractError`] taxonomy by
/// [`ProviderFailure::contract_error`] (DESIGN.md 11.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderFailureKind {
    /// The request failed local validation before being sent.
    InvalidRequest,
    /// The connection or transport failed (refused, DNS, IO).
    Transport,
    /// A configured timeout fired.
    Timeout,
    /// The cancellation token fired before or during the exchange.
    Cancelled,
    /// A non-2xx HTTP response that is not auth, rate-limit or server class.
    Http,
    /// The endpoint reported an authentication or authorization failure.
    Auth,
    /// The endpoint rate-limited the request.
    RateLimited,
    /// The endpoint reported a server-side failure (5xx).
    Server,
    /// A 2xx response could not be parsed or had an unexpected shape.
    Malformed,
    /// Parsed content failed local schema validation (untrusted output).
    SchemaMismatch,
    /// The endpoint reported that a feature is unsupported.
    Unsupported,
    /// An internal adapter fault (e.g. worker thread spawn failure).
    Internal,
}

impl ProviderFailureKind {
    /// Lower-case label used in messages and details.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Transport => "transport",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Http => "http",
            Self::Auth => "auth",
            Self::RateLimited => "rate_limited",
            Self::Server => "server",
            Self::Malformed => "malformed",
            Self::SchemaMismatch => "schema_mismatch",
            Self::Unsupported => "unsupported",
            Self::Internal => "internal",
        }
    }
}

/// A structured provider failure (DESIGN.md 5.2 "errors", 11.4).
///
/// `detail` must never contain credentials: adapters pass every
/// wire-derived string through a redaction scrubber before constructing a
/// failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderFailure {
    /// Failure kind.
    pub kind: ProviderFailureKind,
    /// Human-readable detail (redacted; never contains credentials).
    pub detail: String,
    /// HTTP status, when the failure originated from a response.
    pub status: Option<u16>,
    /// Whether retrying the same request could plausibly succeed.
    pub retryable: bool,
}

impl ProviderFailure {
    /// Creates a failure with explicit fields.
    #[must_use]
    pub fn new(
        kind: ProviderFailureKind,
        detail: impl Into<String>,
        status: Option<u16>,
        retryable: bool,
    ) -> Self {
        Self {
            kind,
            detail: detail.into(),
            status,
            retryable,
        }
    }

    /// Transport failure (connection refused, DNS, IO). Retryable.
    #[must_use]
    pub fn transport(detail: impl Into<String>) -> Self {
        Self::new(ProviderFailureKind::Transport, detail, None, true)
    }

    /// Timeout failure. Retryable.
    #[must_use]
    pub fn timeout(detail: impl Into<String>) -> Self {
        Self::new(ProviderFailureKind::Timeout, detail, None, true)
    }

    /// Cancellation failure. Not retryable.
    #[must_use]
    pub fn cancelled(detail: impl Into<String>) -> Self {
        Self::new(ProviderFailureKind::Cancelled, detail, None, false)
    }

    /// Classifies a non-2xx HTTP response: 401/403 become [`Auth`], 429
    /// [`RateLimited`], 5xx [`Server`], anything else [`Http`]. Retriable
    /// for 408, 425, 429 and 5xx.
    #[must_use]
    pub fn http(status: u16, detail: impl Into<String>) -> Self {
        let kind = match status {
            401 | 403 => ProviderFailureKind::Auth,
            429 => ProviderFailureKind::RateLimited,
            500..=599 => ProviderFailureKind::Server,
            _ => ProviderFailureKind::Http,
        };
        let retryable = matches!(status, 408 | 425 | 429 | 500..=599);
        Self::new(kind, detail, Some(status), retryable)
    }

    /// Malformed 2xx payload. Not retryable.
    #[must_use]
    pub fn malformed(detail: impl Into<String>) -> Self {
        Self::new(ProviderFailureKind::Malformed, detail, None, false)
    }

    /// Parsed content failed local schema validation. Not retryable.
    #[must_use]
    pub fn schema_mismatch(detail: impl Into<String>) -> Self {
        Self::new(ProviderFailureKind::SchemaMismatch, detail, None, false)
    }

    /// The endpoint reported an unsupported feature. Not retryable.
    #[must_use]
    pub fn unsupported(detail: impl Into<String>) -> Self {
        Self::new(ProviderFailureKind::Unsupported, detail, None, false)
    }

    /// The request failed local validation. Not retryable.
    #[must_use]
    pub fn invalid_request(detail: impl Into<String>) -> Self {
        Self::new(ProviderFailureKind::InvalidRequest, detail, None, false)
    }

    /// An internal adapter fault. Not retryable.
    #[must_use]
    pub fn internal(detail: impl Into<String>) -> Self {
        Self::new(ProviderFailureKind::Internal, detail, None, false)
    }

    /// Maps this failure onto the shared [`ContractError`] taxonomy.
    ///
    /// Category mapping (DESIGN.md 11.4):
    /// - `InvalidRequest`, `SchemaMismatch` → `InvalidInput` (untrusted or
    ///   invalid content; DESIGN.md 13.1).
    /// - `Timeout` → `ResourceExhausted` (time is the exhausted resource).
    /// - `Cancelled` → `Cancelled`.
    /// - `Unsupported` → `MissingCapability`.
    /// - `Internal` → `InternalFault`.
    /// - `Transport`, `Http`, `Auth`, `RateLimited`, `Server`, `Malformed` →
    ///   `BackendFailure` (the remote interaction failed; the detail carries
    ///   the nuance).
    #[must_use]
    pub fn contract_error(&self) -> ContractError {
        match self.kind {
            ProviderFailureKind::InvalidRequest | ProviderFailureKind::SchemaMismatch => {
                ContractError::invalid_field("provider response", self.detail.clone())
            }
            ProviderFailureKind::Timeout => ContractError::resource_exhausted(self.detail.clone()),
            ProviderFailureKind::Cancelled => ContractError::cancelled(self.detail.clone()),
            ProviderFailureKind::Unsupported => {
                ContractError::missing_capability(self.detail.clone())
            }
            ProviderFailureKind::Internal => ContractError::internal_fault(self.detail.clone()),
            ProviderFailureKind::Transport
            | ProviderFailureKind::Http
            | ProviderFailureKind::Auth
            | ProviderFailureKind::RateLimited
            | ProviderFailureKind::Server
            | ProviderFailureKind::Malformed => {
                let backend = match self.status {
                    Some(status) => format!("provider (HTTP {status})"),
                    None => "provider".to_owned(),
                };
                ContractError::backend_failure(backend, self.detail.clone())
            }
        }
    }
}

/// Converts a local contract validation error into a provider failure.
///
/// Contract errors are always local validation problems, so they map to
/// [`ProviderFailureKind::InvalidRequest`] (not retryable).
impl From<ContractError> for ProviderFailure {
    fn from(error: ContractError) -> Self {
        Self::invalid_request(error.to_string())
    }
}

impl fmt::Display for ProviderFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(status) => write!(
                f,
                "provider {} failure (HTTP {status}{}): {}",
                self.kind.label(),
                if self.retryable { ", retryable" } else { "" },
                self.detail
            ),
            None => write!(
                f,
                "provider {} failure{}: {}",
                self.kind.label(),
                if self.retryable { " (retryable)" } else { "" },
                self.detail
            ),
        }
    }
}

impl std::error::Error for ProviderFailure {}

/// The capability a probe step verifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderCapabilityId {
    /// Baseline text inference (the provider is reachable and generates).
    Baseline,
    /// Image input.
    ImageInput,
    /// Tool calls.
    ToolCalls,
    /// Structured output (`response_format`).
    StructuredOutput,
    /// Streaming (never verified in LM-011; no adapter implements it).
    Streaming,
}

impl ProviderCapabilityId {
    /// Stable label used in probe reports.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::ImageInput => "image_input",
            Self::ToolCalls => "tool_calls",
            Self::StructuredOutput => "structured_output",
            Self::Streaming => "streaming",
        }
    }
}

/// The outcome of one probe step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityProbeOutcome {
    /// Capability that was probed.
    pub capability: ProviderCapabilityId,
    /// Resulting state: [`CapabilityState::Verified`],
    /// [`CapabilityState::Unavailable`], or — when the probe was
    /// inconclusive (transport, timeout, rate-limit or server error) —
    /// the unchanged [`CapabilityState::Configured`].
    pub state: CapabilityState,
    /// Human-readable reason (redacted; never contains credentials).
    pub detail: String,
}

/// The result of [`ProviderAdapter::probe`]: the resolved capability
/// descriptor plus one outcome per probe step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProbeReport {
    /// Capabilities after the probe.
    pub capabilities: ProviderCapabilities,
    /// Per-step outcomes, in probe order.
    pub outcomes: Vec<CapabilityProbeOutcome>,
}

/// Identity of a provider adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDescriptor {
    /// Stable machine id, e.g. `"openai-compatible"`.
    pub provider_id: String,
    /// Human-readable name.
    pub display_name: String,
    /// Wire protocol label, e.g. `"chat-completions"`.
    pub protocol: String,
}

impl ProviderDescriptor {
    /// Creates and validates a descriptor.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidId`] for empty fields.
    pub fn try_new(
        provider_id: impl Into<String>,
        display_name: impl Into<String>,
        protocol: impl Into<String>,
    ) -> Result<Self, ContractError> {
        let descriptor = Self {
            provider_id: provider_id.into(),
            display_name: display_name.into(),
            protocol: protocol.into(),
        };
        descriptor.validate()?;
        Ok(descriptor)
    }

    /// Re-validates the descriptor fields.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidId`] for empty fields; the provider
    /// id and protocol must be tokens (no whitespace), while the display
    /// name may contain spaces but no control characters.
    pub fn validate(&self) -> Result<(), ContractError> {
        validate_token("provider id", &self.provider_id)?;
        validate_token("provider protocol", &self.protocol)?;
        if self.display_name.is_empty() {
            return Err(ContractError::invalid_id(
                "provider name",
                "must not be empty",
            ));
        }
        if self.display_name.chars().any(char::is_control) {
            return Err(ContractError::invalid_id(
                "provider name",
                "must not contain control characters",
            ));
        }
        Ok(())
    }
}

/// The shared contract every model provider adapter implements
/// (DESIGN.md 5.2: "Providers expose capability discovery, inference,
/// cancellation or timeout behavior, structured response support, and
/// errors").
///
/// Adapters live outside core (the OpenAI-compatible adapter:
/// `libremodeler-providers`), so core never imports adapter code — the same
/// boundary as the backend contract (ADR 0005).
pub trait ProviderAdapter: Send + Sync {
    /// Returns the adapter's identity.
    fn descriptor(&self) -> ProviderDescriptor;

    /// Returns the current capability snapshot.
    ///
    /// States evolve: declared features start [`CapabilityState::Configured`],
    /// probes verify or downgrade, and runtime evidence of an unsupported
    /// feature downgrades the cached state.
    fn capabilities(&self) -> ProviderCapabilities;

    /// Explicitly verifies capabilities against the configured endpoint
    /// (DESIGN.md 5.2: "Discover or test capabilities with an explicit
    /// probe").
    ///
    /// The baseline text probe is mandatory; its failure makes the provider
    /// unusable and is returned as an error. Per-feature probes never fail
    /// the report: a rejected feature is recorded as
    /// [`CapabilityState::Unavailable`] with a reason.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderFailure`] when the endpoint is unreachable, times
    /// out, is cancelled, or the baseline response is unusable.
    fn probe(&self) -> Result<ProviderProbeReport, ProviderFailure>;

    /// Runs one inference exchange.
    ///
    /// Adapters must:
    /// - validate the request locally before sending ([`ProviderRequest::validate`]);
    /// - refuse requests needing a [`CapabilityState::Unavailable`] capability
    ///   with [`ProviderFailureKind::Unsupported`];
    /// - check `cancellation` before sending and while waiting, returning
    ///   [`ProviderFailureKind::Cancelled`] when it fires;
    /// - parse and validate the response locally, including tool-call
    ///   arguments against the offered tool schemas;
    /// - redact credentials from every failure detail.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderFailure`] for every failure class; see
    /// [`ProviderFailureKind`].
    fn complete(
        &self,
        request: &ProviderRequest,
        cancellation: &CancellationToken,
    ) -> Result<ProviderResponse, ProviderFailure>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCategory;

    fn png_bytes() -> Vec<u8> {
        vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
    }

    #[test]
    fn image_accepts_known_media_types() {
        for media_type in KNOWN_IMAGE_MEDIA_TYPES {
            let image = ProviderImage::try_new(media_type, png_bytes()).unwrap();
            assert_eq!(image.media_type, media_type);
        }
    }

    #[test]
    fn image_normalizes_media_type() {
        let image = ProviderImage::try_new(" IMAGE/PNG ", png_bytes()).unwrap();
        assert_eq!(image.media_type, "image/png");
    }

    #[test]
    fn image_rejects_unknown_media_type() {
        let err = ProviderImage::try_new("image/tiff", png_bytes()).unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(err.to_string().contains("image/tiff"));
    }

    #[test]
    fn image_rejects_empty_data() {
        let err = ProviderImage::try_new("image/png", Vec::new()).unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
    }

    #[test]
    fn image_rejects_oversized_data() {
        let data = vec![0u8; MAX_PROVIDER_IMAGE_BYTES + 1];
        let err = ProviderImage::try_new("image/png", data).unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(err.to_string().contains("hard cap"));
    }

    #[test]
    fn message_requires_parts_and_non_empty_text() {
        let err = ProviderMessage::try_new(ProviderRole::User, Vec::new()).unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);

        let err =
            ProviderMessage::try_new(ProviderRole::User, vec![ContentPart::Text(String::new())])
                .unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);

        let message = ProviderMessage::try_new(
            ProviderRole::User,
            vec![
                ContentPart::Text("describe".into()),
                ContentPart::Image(ProviderImage::try_new("image/png", png_bytes()).unwrap()),
            ],
        )
        .unwrap();
        assert_eq!(message.parts.len(), 2);
        assert_eq!(message.tool_call_id, None);
    }

    #[test]
    fn tool_messages_require_correlation_id() {
        // try_new refuses the Tool role; tool_result carries the id.
        let err =
            ProviderMessage::try_new(ProviderRole::Tool, vec![ContentPart::Text("done".into())])
                .unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(err.to_string().contains("tool_result"));

        assert!(ProviderMessage::tool_result("", vec![ContentPart::Text("x".into())]).is_err());

        let message =
            ProviderMessage::tool_result("call_1", vec![ContentPart::Text("cube created".into())])
                .unwrap();
        assert_eq!(message.role, ProviderRole::Tool);
        assert_eq!(message.tool_call_id.as_deref(), Some("call_1"));
    }

    #[test]
    fn generation_limits_validation() {
        GenerationLimits::try_new(Some(256), Some(0.7)).unwrap();
        GenerationLimits::try_new(None, None).unwrap();

        assert_eq!(
            GenerationLimits::try_new(Some(0), None)
                .unwrap_err()
                .category(),
            ErrorCategory::InvalidInput
        );
        assert_eq!(
            GenerationLimits::try_new(None, Some(f64::NAN))
                .unwrap_err()
                .category(),
            ErrorCategory::InvalidInput
        );
        assert_eq!(
            GenerationLimits::try_new(None, Some(2.5))
                .unwrap_err()
                .category(),
            ErrorCategory::InvalidInput
        );
    }

    #[test]
    fn schema_field_names_validated() {
        assert!(SchemaField::scalar("", SchemaKind::String, true).is_err());
        assert!(SchemaField::scalar("has space", SchemaKind::String, true).is_err());
        assert!(SchemaField::scalar("tab\tname", SchemaKind::String, true).is_err());
        let long = "x".repeat(129);
        assert!(SchemaField::scalar(&long, SchemaKind::String, true).is_err());
        SchemaField::scalar("ok_name-1", SchemaKind::String, true).unwrap();
    }

    #[test]
    fn schema_field_rejects_constraint_misuse_on_validate() {
        // Public fields allow mutation after construction; validate() must
        // re-check every invariant.
        let mut field = SchemaField::scalar("count", SchemaKind::Integer, true).unwrap();
        field.enum_values = vec!["one".into()];
        let err = field.validate().unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);

        let mut field = SchemaField::scalar("name", SchemaKind::String, true).unwrap();
        field.minimum = Some(0.0);
        assert!(field.validate().is_err());

        let mut field = SchemaField::scalar("count", SchemaKind::Integer, true).unwrap();
        field.minimum = Some(5.0);
        field.maximum = Some(1.0);
        assert!(field.validate().is_err());

        let mut field = SchemaField::scalar("count", SchemaKind::Integer, true).unwrap();
        field.minimum = Some(f64::NAN);
        assert!(field.validate().is_err());

        let mut field = SchemaField::array(
            "list",
            true,
            SchemaField::scalar("x", SchemaKind::Integer, false).unwrap(),
        )
        .unwrap();
        field.items = None;
        assert!(field.validate().is_err());
    }

    #[test]
    fn schema_field_rejects_duplicate_members() {
        let fields = vec![
            SchemaField::scalar("a", SchemaKind::String, true).unwrap(),
            SchemaField::scalar("a", SchemaKind::String, false).unwrap(),
        ];
        assert!(SchemaField::object("root", true, fields).is_err());
    }

    #[test]
    fn schema_nesting_depth_is_bounded() {
        // Moderate nesting succeeds.
        let mut field = SchemaField::scalar("leaf", SchemaKind::String, false).unwrap();
        for _ in 0..10 {
            field = SchemaField::object("wrap", true, vec![field]).unwrap();
        }
        field.validate().unwrap();

        // Nesting beyond the bound fails at construction.
        let mut chain = SchemaField::scalar("leaf", SchemaKind::String, false).unwrap();
        let mut failed = false;
        for _ in 0..(MAX_SCHEMA_DEPTH + 2) {
            match SchemaField::object("wrap", true, vec![chain]) {
                Ok(next) => chain = next,
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
        assert!(failed, "deep schema nesting must be rejected");
    }

    #[test]
    fn schema_field_validates_json_values() {
        let field = SchemaField::object(
            "plan",
            true,
            vec![
                SchemaField::scalar("summary", SchemaKind::String, true)
                    .unwrap()
                    .with_description("one line"),
                SchemaField::scalar("confidence", SchemaKind::Number, true)
                    .unwrap()
                    .with_bounds(Some(0.0), Some(1.0)),
                SchemaField::array(
                    "steps",
                    false,
                    SchemaField::scalar("step", SchemaKind::String, true).unwrap(),
                )
                .unwrap(),
            ],
        )
        .unwrap();

        let good = serde_json::json!({
            "summary": "make a cube",
            "confidence": 0.5,
            "steps": ["create cube", "scale"],
        });
        field.validate_value(&good, "$").unwrap();

        // Wrong scalar type.
        let bad = serde_json::json!({"summary": 3, "confidence": 0.5});
        assert_eq!(
            field.validate_value(&bad, "$").unwrap_err().category(),
            ErrorCategory::InvalidInput
        );

        // Numeric bounds.
        let bad = serde_json::json!({"summary": "x", "confidence": 1.5});
        let err = field.validate_value(&bad, "$").unwrap_err();
        assert!(err.to_string().contains("<= 1"));

        // Array element type and indexed path.
        let bad = serde_json::json!({"summary": "x", "confidence": 0.5, "steps": [1]});
        let err = field.validate_value(&bad, "$").unwrap_err();
        assert!(err.to_string().contains("steps[0]"));

        // Unknown member rejected (strict structured output).
        let bad = serde_json::json!({"summary": "x", "confidence": 0.5, "extra": true});
        let err = field.validate_value(&bad, "$").unwrap_err();
        assert!(err.to_string().contains("unknown field 'extra'"));

        // Missing required member.
        let bad = serde_json::json!({"confidence": 0.5});
        let err = field.validate_value(&bad, "$").unwrap_err();
        assert!(err.to_string().contains("summary"));
    }

    #[test]
    fn integer_kind_rejects_fractions() {
        let field = SchemaField::scalar("count", SchemaKind::Integer, true).unwrap();
        field.validate_value(&serde_json::json!(3), "$").unwrap();
        assert!(field.validate_value(&serde_json::json!(3.5), "$").is_err());
        assert!(field.validate_value(&serde_json::json!("3"), "$").is_err());
    }

    #[test]
    fn string_enum_validation() {
        let field = SchemaField::scalar("verdict", SchemaKind::String, true)
            .unwrap()
            .with_enum(vec!["pass".into(), "fail".into()]);
        field.validate().unwrap();
        field
            .validate_value(&serde_json::json!("pass"), "$")
            .unwrap();
        let err = field
            .validate_value(&serde_json::json!("maybe"), "$")
            .unwrap_err();
        assert!(err.to_string().contains("pass"));
    }

    #[test]
    #[should_panic(expected = "string fields only")]
    fn with_enum_panics_on_non_string() {
        let _ = SchemaField::scalar("n", SchemaKind::Number, true)
            .unwrap()
            .with_enum(vec!["a".into()]);
    }

    #[test]
    #[should_panic(expected = "numeric fields only")]
    fn with_bounds_panics_on_non_numeric() {
        let _ = SchemaField::scalar("s", SchemaKind::String, true)
            .unwrap()
            .with_bounds(Some(0.0), None);
    }

    #[test]
    fn response_schema_validation() {
        let schema = ResponseSchema::try_new(
            "analysis",
            vec![SchemaField::scalar("result", SchemaKind::String, true).unwrap()],
        )
        .unwrap();
        schema.validate().unwrap();

        assert!(ResponseSchema::try_new("", vec![]).is_err());
        assert!(ResponseSchema::try_new("schema", vec![]).is_err());
        assert!(
            ResponseSchema::try_new(
                "schema",
                vec![
                    SchemaField::scalar("a", SchemaKind::String, true).unwrap(),
                    SchemaField::scalar("a", SchemaKind::String, true).unwrap(),
                ]
            )
            .is_err()
        );

        schema
            .validate_value(&serde_json::json!({"result": "ok"}))
            .unwrap();
        assert!(schema.validate_value(&serde_json::json!([])).is_err());
        assert!(
            schema
                .validate_value(&serde_json::json!({"result": "ok", "extra": 1}))
                .is_err()
        );
        assert!(schema.validate_value(&serde_json::json!({})).is_err());
    }

    #[test]
    fn tool_schema_validation() {
        let params = ResponseSchema::try_new(
            "params",
            vec![SchemaField::scalar("size", SchemaKind::Integer, false).unwrap()],
        )
        .unwrap();
        ToolSchema::try_new("create_cube", "Create a cube", params.clone()).unwrap();
        assert!(ToolSchema::try_new("", "desc", params.clone()).is_err());
        assert!(ToolSchema::try_new("tool name", "desc", params.clone()).is_err());
        assert!(ToolSchema::try_new("tool", "", params).is_err());
    }

    #[test]
    fn request_validation() {
        let limits = GenerationLimits::try_new(Some(64), None).unwrap();
        let messages = vec![
            ProviderMessage::try_new(ProviderRole::User, vec![ContentPart::Text("hi".into())])
                .unwrap(),
        ];

        assert!(ProviderRequest::try_new(Vec::new(), limits).is_err());

        let mut request = ProviderRequest::try_new(messages.clone(), limits).unwrap();
        request.validate().unwrap();

        let tool_a = ToolSchema::try_new(
            "tool",
            "a",
            ResponseSchema::try_new(
                "p",
                vec![SchemaField::scalar("x", SchemaKind::String, false).unwrap()],
            )
            .unwrap(),
        )
        .unwrap();
        let tool_b = ToolSchema::try_new(
            "tool",
            "b",
            ResponseSchema::try_new(
                "p",
                vec![SchemaField::scalar("y", SchemaKind::String, false).unwrap()],
            )
            .unwrap(),
        )
        .unwrap();
        request.tools = vec![tool_a, tool_b];
        let err = request.validate().unwrap_err();
        assert!(err.to_string().contains("duplicate tool"));
    }

    #[test]
    fn failure_http_classification() {
        assert_eq!(
            ProviderFailure::http(401, "x").kind,
            ProviderFailureKind::Auth
        );
        assert_eq!(
            ProviderFailure::http(403, "x").kind,
            ProviderFailureKind::Auth
        );
        assert_eq!(
            ProviderFailure::http(429, "x").kind,
            ProviderFailureKind::RateLimited
        );
        assert_eq!(
            ProviderFailure::http(503, "x").kind,
            ProviderFailureKind::Server
        );
        assert_eq!(
            ProviderFailure::http(404, "x").kind,
            ProviderFailureKind::Http
        );
        assert_eq!(
            ProviderFailure::http(400, "x").kind,
            ProviderFailureKind::Http
        );

        assert!(!ProviderFailure::http(404, "x").retryable);
        assert!(ProviderFailure::http(429, "x").retryable);
        assert!(ProviderFailure::http(500, "x").retryable);
        assert!(!ProviderFailure::http(401, "x").retryable);
    }

    #[test]
    fn failure_maps_onto_contract_categories() {
        let cases: Vec<(ProviderFailure, ErrorCategory)> = vec![
            (
                ProviderFailure::invalid_request("x"),
                ErrorCategory::InvalidInput,
            ),
            (
                ProviderFailure::schema_mismatch("x"),
                ErrorCategory::InvalidInput,
            ),
            (
                ProviderFailure::timeout("x"),
                ErrorCategory::ResourceExhausted,
            ),
            (ProviderFailure::cancelled("x"), ErrorCategory::Cancelled),
            (
                ProviderFailure::unsupported("x"),
                ErrorCategory::MissingCapability,
            ),
            (ProviderFailure::internal("x"), ErrorCategory::InternalFault),
            (
                ProviderFailure::transport("x"),
                ErrorCategory::BackendFailure,
            ),
            (
                ProviderFailure::malformed("x"),
                ErrorCategory::BackendFailure,
            ),
            (
                ProviderFailure::http(500, "x"),
                ErrorCategory::BackendFailure,
            ),
            (
                ProviderFailure::http(401, "x"),
                ErrorCategory::BackendFailure,
            ),
        ];
        for (failure, expected) in cases {
            assert_eq!(failure.contract_error().category(), expected);
        }

        // Status-carrying failures name the status in the detail.
        let failure = ProviderFailure::http(503, "unavailable");
        let contract = failure.contract_error();
        assert!(contract.to_string().contains("503"));
    }

    #[test]
    fn capabilities_default_and_declared() {
        let caps = ProviderCapabilities::new();
        assert_eq!(caps.image_input, CapabilityState::Unavailable);
        assert_eq!(caps.streaming, CapabilityState::Unavailable);
        assert!(!caps.image_input_available());
        assert!(!caps.tool_calls_available());
        assert!(!caps.structured_output_available());
        assert_eq!(caps, ProviderCapabilities::default());

        let declared = ProviderCapabilities::from_declared(
            true,
            false,
            true,
            Some(8192),
            vec!["image/png".into()],
        );
        assert_eq!(declared.image_input, CapabilityState::Configured);
        assert_eq!(declared.tool_calls, CapabilityState::Unavailable);
        assert_eq!(declared.structured_output, CapabilityState::Configured);
        assert_eq!(declared.streaming, CapabilityState::Unavailable);
        assert_eq!(declared.context_limit_tokens, Some(8192));
        assert!(declared.image_input_available());
        assert!(!declared.tool_calls_available());
    }

    #[test]
    fn descriptor_validation() {
        ProviderDescriptor::try_new("openai-compatible", "OpenAI-compatible", "chat-completions")
            .unwrap();
        assert!(ProviderDescriptor::try_new("", "name", "protocol").is_err());
        assert!(ProviderDescriptor::try_new("id", "", "protocol").is_err());
        assert!(ProviderDescriptor::try_new("id", "name", "").is_err());
        // The display name is human-readable: spaces are allowed, control
        // characters are not. The id and protocol remain strict tokens.
        ProviderDescriptor::try_new(
            "openai-compatible",
            "OpenAI-compatible endpoint",
            "chat-completions",
        )
        .unwrap();
        assert!(ProviderDescriptor::try_new("id", "na\nme", "protocol").is_err());
        assert!(ProviderDescriptor::try_new("id with space", "name", "protocol").is_err());
    }

    #[test]
    fn probe_report_types_compare() {
        let outcome = CapabilityProbeOutcome {
            capability: ProviderCapabilityId::Baseline,
            state: CapabilityState::Verified,
            detail: "ok".into(),
        };
        assert_eq!(outcome.capability.label(), "baseline");
        assert_eq!(ProviderCapabilityId::Streaming.label(), "streaming");
        let report = ProviderProbeReport {
            capabilities: ProviderCapabilities::new(),
            outcomes: vec![outcome],
        };
        assert_eq!(report.outcomes.len(), 1);
    }

    #[test]
    fn response_helpers() {
        let response = ProviderResponse {
            text: None,
            tool_calls: vec![],
            finish_reason: FinishReason::Stop,
            usage: None,
            model: None,
        };
        assert!(!response.has_tool_calls());

        let with_call = ProviderResponse {
            tool_calls: vec![ProviderToolCall {
                id: "c1".into(),
                name: "create_cube".into(),
                arguments: serde_json::json!({}),
            }],
            ..response.clone()
        };
        assert!(with_call.has_tool_calls());
        assert_eq!(response.finish_reason, FinishReason::Stop);
    }
}
