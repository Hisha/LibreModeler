//! LM-012: the visual observation service (DESIGN.md 5.1, 6, 10).
//!
//! Grounds model observations in references and generated render images:
//!
//! - **Same contract for both arrangements** (DESIGN.md 5.1): a native
//!   multimodal provider or a separately configured vision provider — the
//!   [`VisualObservationService`] holds an [`Arc<dyn ProviderAdapter>`], so
//!   the caller's wiring choice is invisible to the observation path.
//! - **Actual images with identifiers and view metadata** (DESIGN.md 6.1,
//!   6.3): image bytes are loaded from disk, SHA-256 verified against the
//!   declared checksum and sent as provider image parts, each labelled with
//!   its id, role, view, checksum and declared dimensions.
//! - **Validated structured observations** (DESIGN.md 5.2): a fixed response
//!   schema is attached when the provider supports structured output; local
//!   validation always runs regardless, including image-id membership
//!   against the supplied set.
//! - **Provenance retained** (DESIGN.md 6.3): the report records, per image,
//!   exactly what was sent, plus provider provenance (descriptor, echoed
//!   model, capability states, finish reason).
//! - **Honest outcomes** (DESIGN.md 10.2): missing, incompatible or
//!   insufficient images — and providers without image input — yield
//!   [`ObservationOutcome::Inconclusive`], never a pass. Confidence is a
//!   qualitative enum ([`ObservationConfidence`]), never a measurement
//!   (DESIGN.md 6.3).
//!
//! Scope boundary (LM-012): no universal reconstruction or guaranteed image
//! similarity. This service reports grounded observations; acceptance
//! decisions and geometry measurements live elsewhere (DESIGN.md 6.3, 10.2).

use crate::backend::{CancellationToken, RenderView};
use crate::error::ContractError;
use crate::evidence::{validate_relative_path, validate_sha256};
use crate::id::ImageId;
use crate::provider::{
    CapabilityState, ContentPart, FinishReason, GenerationLimits, KNOWN_IMAGE_MEDIA_TYPES,
    MAX_PROVIDER_IMAGE_BYTES, ProviderAdapter, ProviderFailure, ProviderImage, ProviderMessage,
    ProviderRequest, ProviderResponse, ProviderRole, ResponseSchema, SchemaField, SchemaKind,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;

/// The name of the structured-output schema observation requests carry.
pub const OBSERVATION_SCHEMA_NAME: &str = "visual_observation";

/// The system instructions sent with every observation request.
///
/// The exact JSON shape is spelled out here even when structured output is
/// available: endpoints without `response_format` support must still be
/// able to produce schema-conforming content, and the instructions encode
/// the DESIGN.md 6.3 ground rules (region in words, confidence qualitative,
/// no dimensional claims without scale).
const SYSTEM_INSTRUCTIONS: &str = "\
You are the visual observation service of LibreModeler, an autonomous CAD \
modeling workflow. You are shown images — user-provided reference material \
and/or generated inspection renders — each introduced by a label with its \
identifier, role, view, SHA-256 checksum and declared dimensions. Compare \
the images as the task directs and report grounded observations.\n\n\
Rules:\n\
- Every observation references exactly one supplied image by its identifier \
in \"image_id\". For a comparison between two images, use the render's \
identifier and describe the difference against the reference.\n\
- \"region\": where in that image the finding applies, described in words \
(e.g. \"upper-left quadrant\"). Never invent pixel coordinates or \
measurements you cannot see.\n\
- \"discrepancy\": what differs or what you observed, concretely.\n\
- \"uncertainty\": what cannot be determined from these images (occluded \
surfaces, absent scale, ambiguous shapes). State it explicitly even when \
nothing is uncertain.\n\
- \"confidence\": exactly one of \"low\", \"medium\", \"high\". It is \
qualitative guidance, NOT a measurement, and must never be presented as \
one.\n\
- \"suggested_action\": a bounded next step grounded in the observed \
discrepancy; omit the field when you have none.\n\
- Do not infer absolute dimensions from images without scale; geometry \
measurements take precedence for dimensional claims.\n\
- If the images show no discrepancy relevant to the task, return an empty \
\"observations\" list.\n\n\
Respond with a single JSON object, no surrounding text, shaped exactly:\n\
{\"observations\": [{\"image_id\": \"...\", \"region\": \"...\", \
\"discrepancy\": \"...\", \"uncertainty\": \"...\", \
\"confidence\": \"low|medium|high\", \"suggested_action\": \"...\"}]}\n";

// ---------------------------------------------------------------------------
// Input contract
// ---------------------------------------------------------------------------

/// The role an image plays in an observation set (DESIGN.md 6.1, 6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationImageRole {
    /// User-provided reference material.
    Reference,
    /// A generated inspection render.
    Render,
}

impl ObservationImageRole {
    /// Lower-case wire/report token (`reference`, `render`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reference => "reference",
            Self::Render => "render",
        }
    }
}

/// The qualitative confidence of an observation.
///
/// Explicitly **not** a measurement (DESIGN.md 6.3: "Avoid treating a
/// vision model's numeric confidence as a calibrated measurement"): the
/// contract has no numeric confidence field anywhere, and the response
/// schema enforces this enum as the only accepted values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationConfidence {
    /// Weak grounding; treat as a hint only.
    Low,
    /// Reasonably grounded.
    Medium,
    /// Strongly grounded in the visible evidence.
    High,
}

impl ObservationConfidence {
    /// The accepted wire tokens, in schema order.
    pub const VALUES: [&'static str; 3] = ["low", "medium", "high"];

    /// Parses a wire token (`low`, `medium`, `high`); `None` otherwise.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    /// The canonical wire token.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// One image declared for observation: identity, provenance metadata and
/// the project-relative path its bytes are loaded from.
///
/// The declared `sha256` is verified against the actual file at observation
/// time (DESIGN.md 6.1 reference-record fields: ID, source, checksum, media
/// type, dimensions, optional view label). Declared dimensions are metadata
/// — the service does not decode images or measure dimensions; geometry
/// measurements take precedence for dimensional claims (DESIGN.md 6.3).
#[derive(Debug, Clone, PartialEq)]
pub struct ObservationImage {
    /// Identifier observations reference (DESIGN.md 6.3).
    pub image_id: ImageId,
    /// Whether this is reference material or a generated render.
    pub role: ObservationImageRole,
    /// View label, when known (DESIGN.md 6.1: "optional view label").
    pub view: Option<RenderView>,
    /// Project-relative path of the image file.
    pub path: String,
    /// Expected SHA-256 of the file (64 lowercase hex characters).
    pub sha256: String,
    /// Normalized raster media type (one of
    /// [`KNOWN_IMAGE_MEDIA_TYPES`](crate::provider::KNOWN_IMAGE_MEDIA_TYPES)).
    pub media_type: String,
    /// Declared width in pixels; `None` when unknown (DESIGN.md 6.1:
    /// "Record whether a dimension is explicit, inferred, or unknown").
    pub width_px: Option<u32>,
    /// Declared height in pixels; `None` when unknown.
    pub height_px: Option<u32>,
}

impl ObservationImage {
    /// Creates and validates an image declaration.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for unknown media types,
    /// invalid paths, invalid checksums, half-specified or zero dimensions.
    #[allow(clippy::too_many_arguments)]
    pub fn try_new(
        image_id: ImageId,
        role: ObservationImageRole,
        view: Option<RenderView>,
        path: impl Into<String>,
        sha256: impl Into<String>,
        media_type: impl Into<String>,
        width_px: Option<u32>,
        height_px: Option<u32>,
    ) -> Result<Self, ContractError> {
        let path = path.into();
        validate_relative_path(&path)?;
        let sha256 = sha256.into();
        validate_sha256(&sha256)?;
        let media_type: String = media_type.into();
        let media_type = media_type.trim().to_ascii_lowercase();
        if !KNOWN_IMAGE_MEDIA_TYPES.contains(&media_type.as_str()) {
            return Err(ContractError::invalid_field(
                "media_type",
                format!(
                    "unsupported image media type '{media_type}'; supported: {}",
                    KNOWN_IMAGE_MEDIA_TYPES.join(", ")
                ),
            ));
        }
        match (width_px, height_px) {
            (Some(0), _) | (_, Some(0)) => {
                return Err(ContractError::invalid_field(
                    "width_px",
                    "declared dimensions must be at least 1 when present",
                ));
            }
            (Some(_), None) | (None, Some(_)) => {
                return Err(ContractError::invalid_field(
                    "width_px",
                    "width and height must be declared together or not at all",
                ));
            }
            (None, None) | (Some(_), Some(_)) => {}
        }
        Ok(Self {
            image_id,
            role,
            view,
            path,
            sha256,
            media_type,
            width_px,
            height_px,
        })
    }

    /// Re-validates the declaration.
    ///
    /// # Errors
    ///
    /// As [`Self::try_new`].
    pub fn validate(&self) -> Result<(), ContractError> {
        Self::try_new(
            self.image_id.clone(),
            self.role,
            self.view,
            self.path.clone(),
            self.sha256.clone(),
            self.media_type.clone(),
            self.width_px,
            self.height_px,
        )
        .map(|_| ())
    }
}

/// A request to observe one or more images against a task.
///
/// An empty `images` list is accepted at construction and yields
/// [`ObservationOutcome::Inconclusive`] with
/// [`InconclusiveReason::InsufficientImages`] at observation time (the set
/// may be empty because an upstream step produced nothing).
#[derive(Debug, Clone, PartialEq)]
pub struct ObservationRequest {
    /// Images to observe; identifiers unique.
    pub images: Vec<ObservationImage>,
    /// Roles that must be present among the *usable* images for the
    /// observation to be meaningful (e.g. a reference/render comparison);
    /// empty means no role requirement.
    pub required_roles: Vec<ObservationImageRole>,
    /// The question or comparison the observations must serve; must not be
    /// empty.
    pub task: String,
    /// Token budget for the observation exchange; at least 1.
    pub max_output_tokens: u32,
}

impl ObservationRequest {
    /// Creates and validates an observation request.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidId`] for duplicate image identifiers
    /// and [`ContractError::InvalidField`] for an empty task or a zero token
    /// budget.
    pub fn try_new(
        images: Vec<ObservationImage>,
        required_roles: Vec<ObservationImageRole>,
        task: impl Into<String>,
        max_output_tokens: u32,
    ) -> Result<Self, ContractError> {
        let task = task.into();
        if task.trim().is_empty() {
            return Err(ContractError::invalid_field("task", "must not be empty"));
        }
        if max_output_tokens == 0 {
            return Err(ContractError::invalid_field(
                "max_output_tokens",
                "must be at least 1",
            ));
        }
        let mut seen: Vec<&str> = Vec::with_capacity(images.len());
        for image in &images {
            if seen.contains(&image.image_id.as_str()) {
                return Err(ContractError::invalid_id(
                    "image",
                    format!("duplicate image id '{}'", image.image_id),
                ));
            }
            seen.push(image.image_id.as_str());
        }
        // Deduplicate required roles, preserving order.
        let required_roles: Vec<ObservationImageRole> = {
            let mut deduped: Vec<ObservationImageRole> = Vec::with_capacity(required_roles.len());
            for role in required_roles {
                if !deduped.contains(&role) {
                    deduped.push(role);
                }
            }
            deduped
        };
        Ok(Self {
            images,
            required_roles,
            task,
            max_output_tokens,
        })
    }

    /// Re-validates the whole request, including every image declaration.
    ///
    /// # Errors
    ///
    /// As [`Self::try_new`], plus per-image validation errors.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.task.trim().is_empty() {
            return Err(ContractError::invalid_field("task", "must not be empty"));
        }
        if self.max_output_tokens == 0 {
            return Err(ContractError::invalid_field(
                "max_output_tokens",
                "must be at least 1",
            ));
        }
        let mut seen: Vec<&str> = Vec::with_capacity(self.images.len());
        for image in &self.images {
            image.validate()?;
            if seen.contains(&image.image_id.as_str()) {
                return Err(ContractError::invalid_id(
                    "image",
                    format!("duplicate image id '{}'", image.image_id),
                ));
            }
            seen.push(image.image_id.as_str());
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Output contract
// ---------------------------------------------------------------------------

/// One validated visual observation (DESIGN.md 6.3: "identify the reference
/// and render IDs, relevant view or region, discrepancy, confidence or
/// uncertainty, and suggested correction when available").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualObservation {
    /// The supplied image this observation is about.
    pub image_id: ImageId,
    /// Where in the image the finding applies, in words.
    pub region: String,
    /// What differs or what was observed, concretely.
    pub discrepancy: String,
    /// What cannot be determined from the images (explicit uncertainty).
    pub uncertainty: String,
    /// Qualitative confidence — never a measurement.
    pub confidence: ObservationConfidence,
    /// A bounded suggested next step, when the provider offers one.
    pub suggested_action: Option<String>,
}

/// Provenance of one supplied image: what was declared and what was
/// actually sent (DESIGN.md 6.3, 10.4: record inputs and results).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageProvenance {
    /// The image identifier.
    pub image_id: ImageId,
    /// Reference or render.
    pub role: ObservationImageRole,
    /// View label, when declared.
    pub view: Option<RenderView>,
    /// Project-relative path the bytes were loaded from.
    pub path: String,
    /// Declared SHA-256 (verified against the actual bytes).
    pub sha256: String,
    /// Media type sent.
    pub media_type: String,
    /// Declared width in pixels, when known.
    pub width_px: Option<u32>,
    /// Declared height in pixels, when known.
    pub height_px: Option<u32>,
    /// Bytes actually sent to the provider.
    pub bytes_sent: usize,
}

/// Provider provenance for an observation report (DESIGN.md 10.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservationProviderInfo {
    /// Adapter provider id (e.g. `"openai-compatible"`).
    pub provider_id: String,
    /// Adapter display name.
    pub display_name: String,
    /// Wire protocol label.
    pub protocol: String,
    /// Model identifier echoed by the endpoint, when reported; may differ
    /// from the requested model.
    pub model_echo: Option<String>,
    /// Image-input capability state at observation time (`unavailable`,
    /// `configured` or `verified`).
    pub image_input: String,
    /// Structured-output capability state at observation time.
    pub structured_output: String,
    /// Whether the response schema was attached to the request.
    pub structured_output_requested: bool,
    /// Normalized finish reason of the observation exchange.
    pub finish_reason: String,
}

/// A successful observation outcome: validated observations plus full
/// provenance of the images and the provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservationReport {
    /// The task the observations serve.
    pub task: String,
    /// One entry per supplied image, in request order.
    pub images: Vec<ImageProvenance>,
    /// Validated observations (possibly empty: the provider reported no
    /// discrepancy for the task).
    pub observations: Vec<VisualObservation>,
    /// Provider provenance.
    pub provider: ObservationProviderInfo,
}

/// Why an observation could not be established. Every reason is an honest
/// "no evidence" verdict — never a pass (DESIGN.md 10.2: "A required
/// inconclusive check prevents an automatic pass").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InconclusiveReason {
    /// A declared image file is missing or unreadable.
    MissingImages,
    /// An image is incompatible: checksum mismatch, unsupported media type,
    /// empty or oversized payload, or the path resolves outside the image
    /// directory.
    IncompatibleImages,
    /// The image set cannot support the requested observation: no images,
    /// or a required role is absent among the usable images.
    InsufficientImages,
    /// The configured provider has no image input ([`CapabilityState::Unavailable`]);
    /// a text-only provider can never yield visual acceptance (A3).
    ProviderWithoutImageInput,
    /// The provider answered, but the response cannot be trusted: no
    /// content, unparseable, schema-invalid, or referencing an image that
    /// was not supplied.
    UnreliableResponse,
}

/// An inconclusive observation with its reason.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InconclusiveObservation {
    /// Why the observation could not be established.
    pub reason: InconclusiveReason,
    /// Human-readable detail (no credentials).
    pub detail: String,
}

/// The outcome of one observation attempt.
#[derive(Debug, Clone, PartialEq)]
pub enum ObservationOutcome {
    /// The provider inspected the supplied images and returned
    /// schema-valid observations tied to them.
    Observed(Box<ObservationReport>),
    /// Observation could not be established; this is never a pass.
    Inconclusive(InconclusiveObservation),
}

impl ObservationOutcome {
    /// Whether the observation is inconclusive.
    #[must_use]
    pub fn is_inconclusive(&self) -> bool {
        matches!(self, Self::Inconclusive(_))
    }

    /// The inconclusive reason, when the outcome is inconclusive.
    #[must_use]
    pub fn inconclusive_reason(&self) -> Option<InconclusiveReason> {
        match self {
            Self::Inconclusive(inconclusive) => Some(inconclusive.reason),
            Self::Observed(_) => None,
        }
    }
}

/// Why an observation attempt failed before (or beyond) producing an
/// outcome. Distinct from [`ObservationOutcome::Inconclusive`], which
/// describes the evidence state.
#[derive(Debug)]
pub enum ObservationError {
    /// The exchange with the provider failed (transport, timeout,
    /// cancellation, HTTP, auth, rate limit, server, malformed or internal).
    Provider(ProviderFailure),
    /// The observation could not be set up (e.g. the image directory is not
    /// accessible, or a request bypassing construction is invalid).
    Setup(ContractError),
}

impl fmt::Display for ObservationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider(failure) => write!(f, "observation exchange failed: {failure}"),
            Self::Setup(error) => write!(f, "observation setup failed: {error}"),
        }
    }
}

impl std::error::Error for ObservationError {}

impl From<ProviderFailure> for ObservationError {
    fn from(failure: ProviderFailure) -> Self {
        Self::Provider(failure)
    }
}

// ---------------------------------------------------------------------------
// Schema and prompt construction
// ---------------------------------------------------------------------------

/// Builds the structured-output schema every observation response must
/// conform to (strict: unknown fields rejected by
/// [`ResponseSchema::validate_value`]).
#[must_use]
pub fn observation_schema() -> ResponseSchema {
    let observation = SchemaField::object(
        "observation",
        true,
        vec![
            SchemaField::scalar("image_id", SchemaKind::String, true)
                .expect("valid field name")
                .with_description("identifier of one of the supplied images, exactly as labelled"),
            SchemaField::scalar("region", SchemaKind::String, true)
                .expect("valid field name")
                .with_description("where in the image the finding applies, in words"),
            SchemaField::scalar("discrepancy", SchemaKind::String, true)
                .expect("valid field name")
                .with_description("what differs or what was observed, concretely"),
            SchemaField::scalar("uncertainty", SchemaKind::String, true)
                .expect("valid field name")
                .with_description("what cannot be determined from these images"),
            SchemaField::scalar("confidence", SchemaKind::String, true)
                .expect("valid field name")
                .with_description(
                    "qualitative confidence; not a measurement and must not \
                     be presented as one",
                )
                .with_enum(
                    ObservationConfidence::VALUES
                        .iter()
                        .map(|value| (*value).to_owned())
                        .collect(),
                ),
            SchemaField::scalar("suggested_action", SchemaKind::String, false)
                .expect("valid field name")
                .with_description(
                    "a bounded suggested next step grounded in the \
                     discrepancy; omit when none",
                ),
        ],
    )
    .expect("observation schema member is valid by construction");
    ResponseSchema::try_new(
        OBSERVATION_SCHEMA_NAME,
        vec![
            SchemaField::array("observations", true, observation)
                .expect("observation schema is valid by construction"),
        ],
    )
    .expect("observation schema is valid by construction")
}

/// The label introduced before each image part in a user message.
pub(crate) fn image_label(image: &ObservationImage) -> String {
    let view = image
        .view
        .map(|view| {
            serde_json::to_value(view)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_else(|| "unknown".to_owned())
        })
        .unwrap_or_else(|| "unlabelled".to_owned());
    let dimensions = match (image.width_px, image.height_px) {
        (Some(width), Some(height)) => format!("{width}x{height}"),
        _ => "unknown".to_owned(),
    };
    format!(
        "Image id=\"{}\" role={} view={} sha256={} media={} declared_size={}",
        image.image_id,
        image.role.as_str(),
        view,
        image.sha256,
        image.media_type,
        dimensions
    )
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn capability_state_label(state: CapabilityState) -> &'static str {
    match state {
        CapabilityState::Unavailable => "unavailable",
        CapabilityState::Configured => "configured",
        CapabilityState::Verified => "verified",
    }
}

pub(crate) fn finish_reason_token(reason: &FinishReason) -> String {
    match reason {
        FinishReason::Stop => "stop".to_owned(),
        FinishReason::Length => "length".to_owned(),
        FinishReason::ToolCalls => "tool_calls".to_owned(),
        FinishReason::ContentFilter => "content_filter".to_owned(),
        FinishReason::Other(token) => token.clone(),
    }
}

// ---------------------------------------------------------------------------
// The service
// ---------------------------------------------------------------------------

/// One image loaded from disk and verified for sending.
struct LoadedImage {
    spec: ObservationImage,
    payload: ProviderImage,
}

/// Why loading a declared image failed.
///
/// Shared by the visual observation service (LM-012) and the planning
/// service (LM-013), which map the two classes onto their own outcome or
/// error types.
pub(crate) enum ImageLoadError {
    /// The file does not exist, cannot be resolved or cannot be read.
    Missing(String),
    /// The file exists but is unusable: resolves outside the image
    /// directory, is not a regular file, exceeds the hard cap, is empty,
    /// fails the declared checksum or is rejected as a provider image.
    Incompatible(String),
}

/// Loads one declared image from `base_dir`, verifying path containment,
/// size, checksum and media type.
///
/// Trust boundary (DESIGN.md 13.1): the image must live under the
/// caller-provided directory, even across symlinks. The metadata size
/// check precedes the read so an oversized file is never loaded. Shared
/// by [`VisualObservationService`] and the LM-013 planning service; the
/// failure messages are part of the observable contract both services
/// document.
pub(crate) fn load_image_payload(
    spec: &ObservationImage,
    base_dir: &Path,
) -> Result<ProviderImage, ImageLoadError> {
    let candidate = base_dir.join(&spec.path);
    let resolved = match fs::canonicalize(&candidate) {
        Ok(path) => path,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(ImageLoadError::Missing(format!(
                "image '{}' does not exist (path '{}' under the \
                 image directory)",
                spec.image_id, spec.path
            )));
        }
        Err(error) => {
            return Err(ImageLoadError::Missing(format!(
                "image '{}' cannot be resolved (path '{}'): {error}",
                spec.image_id, spec.path
            )));
        }
    };
    if !resolved.starts_with(base_dir) {
        return Err(ImageLoadError::Incompatible(format!(
            "image '{}' resolves outside the image directory",
            spec.image_id
        )));
    }
    let metadata = fs::metadata(&resolved).map_err(|error| {
        ImageLoadError::Incompatible(format!(
            "image '{}' cannot be inspected: {error}",
            spec.image_id
        ))
    })?;
    if !metadata.is_file() {
        return Err(ImageLoadError::Incompatible(format!(
            "image '{}' is not a regular file",
            spec.image_id
        )));
    }
    if metadata.len() > MAX_PROVIDER_IMAGE_BYTES as u64 {
        return Err(ImageLoadError::Incompatible(format!(
            "image '{}' of {} bytes exceeds the hard cap of \
             {MAX_PROVIDER_IMAGE_BYTES} bytes",
            spec.image_id,
            metadata.len()
        )));
    }
    let bytes = fs::read(&resolved).map_err(|error| {
        ImageLoadError::Missing(format!(
            "image '{}' exists but cannot be read: {error}",
            spec.image_id
        ))
    })?;
    if bytes.is_empty() {
        return Err(ImageLoadError::Incompatible(format!(
            "image '{}' is empty",
            spec.image_id
        )));
    }
    let actual = sha256_hex(&bytes);
    if actual != spec.sha256 {
        return Err(ImageLoadError::Incompatible(format!(
            "checksum mismatch for image '{}': declared {}, actual {}",
            spec.image_id, spec.sha256, actual
        )));
    }
    ProviderImage::try_new(spec.media_type.clone(), bytes).map_err(|error| {
        ImageLoadError::Incompatible(format!("image '{}' rejected: {error}", spec.image_id))
    })
}

/// The visual observation service (DESIGN.md 5.1, 6).
///
/// Works with any [`ProviderAdapter`]: the native multimodal planning
/// provider or a separately configured vision provider — the arrangement is
/// a wiring choice of the caller and invisible to the contract (R001).
#[derive(Clone)]
pub struct VisualObservationService {
    adapter: Arc<dyn ProviderAdapter>,
}

impl VisualObservationService {
    /// Creates a service around a provider adapter.
    #[must_use]
    pub fn new(adapter: Arc<dyn ProviderAdapter>) -> Self {
        Self { adapter }
    }

    /// The adapter observations are sent through.
    #[must_use]
    pub fn adapter(&self) -> &dyn ProviderAdapter {
        self.adapter.as_ref()
    }

    /// Observes the requested images and returns grounded observations or
    /// an honest inconclusive outcome.
    ///
    /// Failure classes:
    /// - [`ObservationError::Provider`] — the exchange itself failed
    ///   (transport, timeout, cancellation, HTTP status, malformed
    ///   envelope); the caller may retry.
    /// - [`ObservationError::Setup`] — the image directory or request state
    ///   is invalid; no evidence was produced.
    /// - [`ObservationOutcome::Inconclusive`] — the evidence state itself:
    ///   images missing/incompatible/insufficient, the provider has no
    ///   image input, or the response cannot be trusted. Never a pass.
    ///
    /// # Errors
    ///
    /// As described above.
    pub fn observe(
        &self,
        request: &ObservationRequest,
        base_dir: &Path,
        cancellation: &CancellationToken,
    ) -> Result<ObservationOutcome, ObservationError> {
        // Defensive re-validation: request fields are public, so callers
        // can bypass construction (LM-011 pattern: validate before acting).
        request.validate().map_err(ObservationError::Setup)?;

        // A3: a text-only provider can never yield visual acceptance. The
        // check precedes any filesystem access or exchange.
        let capabilities = self.adapter.capabilities();
        if !capabilities.image_input_available() {
            return Ok(ObservationOutcome::Inconclusive(InconclusiveObservation {
                reason: InconclusiveReason::ProviderWithoutImageInput,
                detail: "the configured provider has no image input, so \
                             visual observation cannot be established; this \
                             is never a pass (DESIGN.md 5.1, 10.2)"
                    .into(),
            }));
        }

        if request.images.is_empty() {
            return Ok(inconclusive(
                InconclusiveReason::InsufficientImages,
                "no images were supplied for observation",
            ));
        }

        // Load and verify every declared image before any exchange: a
        // partial set would silently weaken the observation.
        let base_dir = fs::canonicalize(base_dir).map_err(|error| {
            ObservationError::Setup(ContractError::invalid_field(
                "base_dir",
                format!(
                    "image directory '{}' is not accessible: {error}",
                    base_dir.display()
                ),
            ))
        })?;
        let mut loaded: Vec<LoadedImage> = Vec::with_capacity(request.images.len());
        for spec in &request.images {
            match self.load_image(spec, &base_dir) {
                Ok(loaded_image) => loaded.push(loaded_image),
                Err(outcome) => return Ok(outcome),
            }
        }

        // Role sufficiency among the *usable* images.
        for role in &request.required_roles {
            if !loaded.iter().any(|image| image.spec.role == *role) {
                return Ok(inconclusive(
                    InconclusiveReason::InsufficientImages,
                    format!(
                        "the observation requires a {} image, but no supplied \
                         image has that role",
                        role.as_str()
                    ),
                ));
            }
        }

        // Build the request: system instructions, then the task, then each
        // image introduced by its label. The response schema is attached
        // only when the structured-output capability allows it (LM-011
        // gate); the prompt spells out the JSON shape regardless, so
        // endpoints without `response_format` still work.
        let structured_output = capabilities.structured_output_available();
        let mut parts = vec![ContentPart::Text(format!(
            "Observe the following {} image(s).\n\nTask: {}\n",
            loaded.len(),
            request.task.trim()
        ))];
        for image in &loaded {
            parts.push(ContentPart::Text(image_label(&image.spec)));
            parts.push(ContentPart::Image(image.payload.clone()));
        }
        parts.push(ContentPart::Text(
            "Report the visual observations for this task now, following \
             the output format exactly."
                .to_owned(),
        ));
        let mut provider_request = ProviderRequest::try_new(
            vec![
                ProviderMessage::try_new(
                    ProviderRole::System,
                    vec![ContentPart::Text(SYSTEM_INSTRUCTIONS.to_owned())],
                )
                .map_err(ObservationError::Setup)?,
                ProviderMessage::try_new(ProviderRole::User, parts)
                    .map_err(ObservationError::Setup)?,
            ],
            GenerationLimits::try_new(Some(request.max_output_tokens), None)
                .map_err(ObservationError::Setup)?,
        )
        .map_err(ObservationError::Setup)?;
        if structured_output {
            provider_request.response_schema = Some(observation_schema());
        }

        // The exchange. Cancellation is the adapter's contract (checked
        // before sending and while waiting); failures propagate unchanged.
        let response = self
            .adapter
            .complete(&provider_request, cancellation)
            .map_err(ObservationError::Provider)?;

        // Parse and validate locally, always (DESIGN.md 5.2).
        let outcome = self.parse_response(&response, &loaded);

        // Record provenance with the post-exchange capability states
        // (runtime downgrades during the exchange are reflected).
        let outcome = match outcome {
            Ok(observations) => {
                let descriptor = self.adapter.descriptor();
                let after = self.adapter.capabilities();
                ObservationOutcome::Observed(Box::new(ObservationReport {
                    task: request.task.clone(),
                    images: loaded
                        .iter()
                        .map(|image| ImageProvenance {
                            image_id: image.spec.image_id.clone(),
                            role: image.spec.role,
                            view: image.spec.view,
                            path: image.spec.path.clone(),
                            sha256: image.spec.sha256.clone(),
                            media_type: image.spec.media_type.clone(),
                            width_px: image.spec.width_px,
                            height_px: image.spec.height_px,
                            bytes_sent: image.payload.data.len(),
                        })
                        .collect(),
                    observations,
                    provider: ObservationProviderInfo {
                        provider_id: descriptor.provider_id.clone(),
                        display_name: descriptor.display_name.clone(),
                        protocol: descriptor.protocol.clone(),
                        model_echo: response.model.clone(),
                        image_input: capability_state_label(after.image_input).to_owned(),
                        structured_output: capability_state_label(after.structured_output)
                            .to_owned(),
                        structured_output_requested: structured_output,
                        finish_reason: finish_reason_token(&response.finish_reason),
                    },
                }))
            }
            Err(detail) => inconclusive(InconclusiveReason::UnreliableResponse, detail),
        };
        Ok(outcome)
    }

    /// Loads one declared image, verifying path containment, size,
    /// checksum and media type.
    fn load_image(
        &self,
        spec: &ObservationImage,
        base_dir: &Path,
    ) -> Result<LoadedImage, ObservationOutcome> {
        let payload = load_image_payload(spec, base_dir).map_err(|error| {
            let (reason, detail) = match error {
                ImageLoadError::Missing(detail) => (InconclusiveReason::MissingImages, detail),
                ImageLoadError::Incompatible(detail) => {
                    (InconclusiveReason::IncompatibleImages, detail)
                }
            };
            inconclusive(reason, detail)
        })?;
        Ok(LoadedImage {
            spec: spec.clone(),
            payload,
        })
    }

    /// Parses the provider response and validates it locally against the
    /// observation schema, image-id membership and non-empty content rules.
    ///
    /// Returns the validated observations, or a detail string explaining
    /// why the response cannot be trusted.
    fn parse_response(
        &self,
        response: &ProviderResponse,
        loaded: &[LoadedImage],
    ) -> Result<Vec<VisualObservation>, String> {
        let text = response
            .text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| {
                "the provider returned no content for the observation request".to_owned()
            })?;
        let parsed: Value = serde_json::from_str(text)
            .map_err(|error| format!("the provider response is not valid JSON: {error}"))?;
        observation_schema()
            .validate_value(&parsed)
            .map_err(|error| {
                format!("the provider response violates the observation schema: {error}")
            })?;
        let array = parsed
            .get("observations")
            .and_then(Value::as_array)
            .ok_or_else(|| "the observation response has no 'observations' array".to_owned())?;
        let supplied: Vec<&str> = loaded
            .iter()
            .map(|image| image.spec.image_id.as_str())
            .collect();
        let mut observations = Vec::with_capacity(array.len());
        for (index, element) in array.iter().enumerate() {
            let path = format!("observations[{index}]");
            let image_id = element
                .get("image_id")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{path}.image_id is not a string"))?;
            let image_id = ImageId::new(image_id)
                .map_err(|error| format!("{path}.image_id is not a valid identifier: {error}"))?;
            if !supplied.contains(&image_id.as_str()) {
                return Err(format!(
                    "{path}.image_id '{image_id}' does not match any supplied image"
                ));
            }
            let confidence = element
                .get("confidence")
                .and_then(Value::as_str)
                .and_then(ObservationConfidence::parse)
                .ok_or_else(|| format!("{path}.confidence is not one of low/medium/high"))?;
            observations.push(VisualObservation {
                image_id,
                region: required_text(element, "region", &path)?,
                discrepancy: required_text(element, "discrepancy", &path)?,
                uncertainty: required_text(element, "uncertainty", &path)?,
                confidence,
                suggested_action: match element.get("suggested_action") {
                    None => None,
                    Some(value) => Some(
                        value
                            .as_str()
                            .ok_or_else(|| format!("{path}.suggested_action is not a string"))?
                            .to_owned(),
                    ),
                },
            });
        }
        Ok(observations)
    }
}

/// A required, non-empty, trimmed text field of one observation object.
fn required_text(element: &Value, field: &str, path: &str) -> Result<String, String> {
    let raw = element
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{path}.{field} is not a string"))?;
    if raw.trim().is_empty() {
        return Err(format!("{path}.{field} must not be empty"));
    }
    Ok(raw.trim().to_owned())
}

fn inconclusive(reason: InconclusiveReason, detail: impl Into<String>) -> ObservationOutcome {
    ObservationOutcome::Inconclusive(InconclusiveObservation {
        reason,
        detail: detail.into(),
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{ProviderCapabilities, ProviderDescriptor, ProviderProbeReport};
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // -- test harness -------------------------------------------------------

    /// A unique temporary directory, removed on drop.
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let count = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir()
                .join(format!("lm012-vision-{}-{count}-{tag}", std::process::id()));
            fs::create_dir_all(&path).expect("temp dir must be created");
            Self { path }
        }

        fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.path.join(name);
            fs::write(&path, bytes).expect("temp file must be written");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// What a [`MockAdapter`] does on `complete`.
    enum MockReply {
        /// Returns the given assistant text.
        Text(String),
        /// Returns no content at all.
        NoContent,
        /// Fails with the given provider failure.
        Fail(ProviderFailure),
    }

    /// A minimal in-process adapter: captures requests, returns canned
    /// replies. Used to exercise the observation contract without any
    /// transport (the real adapter + wire format are covered by the
    /// providers crate integration tests).
    struct MockAdapter {
        caps: ProviderCapabilities,
        reply: MockReply,
        captured: Mutex<Option<ProviderRequest>>,
        calls: AtomicUsize,
    }

    impl MockAdapter {
        fn new(caps: ProviderCapabilities, reply: MockReply) -> Self {
            Self {
                caps,
                reply,
                captured: Mutex::new(None),
                calls: AtomicUsize::new(0),
            }
        }

        fn captured(&self) -> Option<ProviderRequest> {
            self.captured.lock().expect("capture lock").clone()
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl ProviderAdapter for MockAdapter {
        fn descriptor(&self) -> ProviderDescriptor {
            ProviderDescriptor::try_new("mock-vision", "Mock Vision Provider", "mock")
                .expect("valid descriptor")
        }

        fn capabilities(&self) -> ProviderCapabilities {
            self.caps.clone()
        }

        fn probe(&self) -> Result<ProviderProbeReport, ProviderFailure> {
            // The service never probes; the LM-011 adapter owns probing.
            Err(ProviderFailure::internal(
                "probe is not used in vision tests",
            ))
        }

        fn complete(
            &self,
            request: &ProviderRequest,
            _cancellation: &CancellationToken,
        ) -> Result<ProviderResponse, ProviderFailure> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.captured.lock().expect("capture lock") = Some(request.clone());
            match &self.reply {
                MockReply::Text(text) => Ok(ProviderResponse {
                    text: Some(text.clone()),
                    tool_calls: Vec::new(),
                    finish_reason: FinishReason::Stop,
                    usage: None,
                    model: Some("mock-model-echo".to_owned()),
                }),
                MockReply::NoContent => Ok(ProviderResponse {
                    text: None,
                    tool_calls: Vec::new(),
                    finish_reason: FinishReason::Stop,
                    usage: None,
                    model: None,
                }),
                MockReply::Fail(failure) => Err(failure.clone()),
            }
        }
    }

    fn caps(image_input: bool, structured_output: bool) -> ProviderCapabilities {
        ProviderCapabilities::from_declared(
            image_input,
            false,
            structured_output,
            None,
            vec!["image/png".to_owned()],
        )
    }

    const IMAGE_BYTES: &[u8] = b"lm012-fake-image-bytes-for-vision-tests";

    fn spec(id: &str, role: ObservationImageRole, path: &str, bytes: &[u8]) -> ObservationImage {
        ObservationImage::try_new(
            ImageId::new(id).expect("valid image id"),
            role,
            Some(RenderView::Front),
            path,
            sha256_hex(bytes),
            "image/png",
            Some(64),
            Some(32),
        )
        .expect("valid spec")
    }

    fn request_with(images: Vec<ObservationImage>) -> ObservationRequest {
        ObservationRequest::try_new(
            images,
            Vec::new(),
            "Compare the images and report discrepancies.",
            256,
        )
        .expect("valid request")
    }

    fn observation_json(id: &str) -> String {
        serde_json::json!({
            "observations": [{
                "image_id": id,
                "region": "upper-left quadrant",
                "discrepancy": "the red block sits higher than in the reference",
                "uncertainty": "the exact offset cannot be measured from the image",
                "confidence": "high",
                "suggested_action": "re-render with the documented framing"
            }]
        })
        .to_string()
    }

    fn observe_with(
        caps: ProviderCapabilities,
        reply: MockReply,
        request: &ObservationRequest,
        base_dir: &Path,
    ) -> Result<ObservationOutcome, ObservationError> {
        let adapter = Arc::new(MockAdapter::new(caps, reply));
        let service = VisualObservationService::new(adapter);
        service.observe(request, base_dir, &CancellationToken::new())
    }

    // -- schema and confidence ----------------------------------------------

    #[test]
    fn observation_schema_is_valid_and_strict() {
        let schema = observation_schema();
        assert_eq!(schema.name, OBSERVATION_SCHEMA_NAME);
        schema.validate().expect("schema must be valid");

        let valid = serde_json::json!({
            "observations": [{
                "image_id": "plate-front",
                "region": "upper-left",
                "discrepancy": "block moved",
                "uncertainty": "offset unknown",
                "confidence": "medium"
            }]
        });
        schema
            .validate_value(&valid)
            .expect("valid document must pass");

        // Unknown top-level field: strict rejection.
        let mut unknown = valid.clone();
        unknown["extra"] = serde_json::json!(1);
        assert!(schema.validate_value(&unknown).is_err());

        // Missing required member.
        let mut missing = serde_json::json!({"observations": []});
        assert!(schema.validate_value(&missing).is_ok()); // empty list is fine
        missing = serde_json::json!({});
        assert!(schema.validate_value(&missing).is_err());

        // Invalid confidence value: enum enforced by the schema.
        let mut bad_confidence = valid.clone();
        bad_confidence["observations"][0]["confidence"] = serde_json::json!("certain");
        assert!(schema.validate_value(&bad_confidence).is_err());
    }

    #[test]
    fn confidence_round_trips_and_rejects_unknown_values() {
        for value in ObservationConfidence::VALUES {
            let parsed = ObservationConfidence::parse(value).expect("known value");
            assert_eq!(parsed.as_str(), value);
        }
        assert!(ObservationConfidence::parse("certain").is_none());
        assert!(ObservationConfidence::parse("").is_none());
        // Ordering is ordinal guidance, not a measurement.
        assert!(ObservationConfidence::Low < ObservationConfidence::High);
    }

    // -- input validation ----------------------------------------------------

    #[test]
    fn image_spec_rejects_bad_declarations() {
        let id = || ImageId::new("img").unwrap();
        // Unknown media type.
        assert!(
            ObservationImage::try_new(
                id(),
                ObservationImageRole::Reference,
                None,
                "a.png",
                sha256_hex(b"x"),
                "image/tiff",
                None,
                None
            )
            .is_err()
        );
        // Absolute and escaping paths.
        for path in ["/etc/passwd", "../escape.png", "a//b.png", "a\\b.png"] {
            assert!(
                ObservationImage::try_new(
                    id(),
                    ObservationImageRole::Reference,
                    None,
                    path,
                    sha256_hex(b"x"),
                    "image/png",
                    None,
                    None
                )
                .is_err(),
                "path '{path}' must be rejected"
            );
        }
        // Bad checksum.
        assert!(
            ObservationImage::try_new(
                id(),
                ObservationImageRole::Reference,
                None,
                "a.png",
                "not-a-sha",
                "image/png",
                None,
                None
            )
            .is_err()
        );
        // Half-specified and zero dimensions.
        assert!(
            ObservationImage::try_new(
                id(),
                ObservationImageRole::Reference,
                None,
                "a.png",
                sha256_hex(b"x"),
                "image/png",
                Some(10),
                None
            )
            .is_err()
        );
        assert!(
            ObservationImage::try_new(
                id(),
                ObservationImageRole::Reference,
                None,
                "a.png",
                sha256_hex(b"x"),
                "image/png",
                Some(0),
                Some(10)
            )
            .is_err()
        );
    }

    #[test]
    fn request_rejects_bad_construction() {
        let image_a = spec(
            "img-a",
            ObservationImageRole::Reference,
            "a.png",
            IMAGE_BYTES,
        );
        // Duplicate image ids.
        assert!(
            ObservationRequest::try_new(vec![image_a.clone(), image_a], Vec::new(), "task", 64)
                .is_err()
        );
        // Empty task, zero budget.
        assert!(ObservationRequest::try_new(vec![], Vec::new(), "   ", 64).is_err());
        assert!(ObservationRequest::try_new(vec![], Vec::new(), "task", 0).is_err());
        // Empty image lists are accepted (runtime InsufficientImages).
        assert!(ObservationRequest::try_new(vec![], Vec::new(), "task", 64).is_ok());
    }

    // -- the happy path: images sent, observations validated ----------------

    #[test]
    fn observe_sends_actual_images_with_labels_and_provenance() {
        let dir = TempDir::new("sent");
        dir.write("ref.png", IMAGE_BYTES);
        dir.write("render.png", IMAGE_BYTES);
        let request = request_with(vec![
            spec(
                "ref-id",
                ObservationImageRole::Reference,
                "ref.png",
                IMAGE_BYTES,
            ),
            spec(
                "render-id",
                ObservationImageRole::Render,
                "render.png",
                IMAGE_BYTES,
            ),
        ]);

        let outcome = observe_with(
            caps(true, true),
            MockReply::Text(observation_json("render-id")),
            &request,
            &dir.path,
        )
        .expect("setup must succeed");

        let ObservationOutcome::Observed(report) = &outcome else {
            panic!("expected Observed, got {outcome:?}");
        };
        // Provenance: both images, in request order, with verified bytes.
        assert_eq!(report.images.len(), 2);
        assert_eq!(report.images[0].image_id.as_str(), "ref-id");
        assert_eq!(report.images[0].role, ObservationImageRole::Reference);
        assert_eq!(report.images[0].view, Some(RenderView::Front));
        assert_eq!(report.images[0].sha256, sha256_hex(IMAGE_BYTES));
        assert_eq!(report.images[0].bytes_sent, IMAGE_BYTES.len());
        assert_eq!(report.images[1].image_id.as_str(), "render-id");
        assert_eq!(report.images[1].role, ObservationImageRole::Render);
        // Provider provenance.
        assert_eq!(report.provider.provider_id, "mock-vision");
        assert_eq!(
            report.provider.model_echo.as_deref(),
            Some("mock-model-echo")
        );
        assert_eq!(report.provider.image_input, "configured");
        assert_eq!(report.provider.structured_output, "configured");
        assert!(report.provider.structured_output_requested);
        assert_eq!(report.provider.finish_reason, "stop");
        // The validated observation.
        assert_eq!(report.observations.len(), 1);
        let observation = &report.observations[0];
        assert_eq!(observation.image_id.as_str(), "render-id");
        assert_eq!(observation.region, "upper-left quadrant");
        assert_eq!(observation.confidence, ObservationConfidence::High);
        assert!(observation.suggested_action.is_some());

        // The request the adapter received: actual image bytes, labels,
        // schema attached.
        let captured = {
            // Re-run against a fresh mock to capture (the helper above
            // does not expose the adapter; capture via a dedicated run).
            let adapter = Arc::new(MockAdapter::new(
                caps(true, true),
                MockReply::Text(observation_json("render-id")),
            ));
            let service = VisualObservationService::new(adapter.clone());
            service
                .observe(&request, &dir.path, &CancellationToken::new())
                .expect("setup must succeed");
            adapter.captured().expect("request must be captured")
        };
        assert_eq!(captured.messages.len(), 2);
        assert_eq!(captured.messages[0].role, ProviderRole::System);
        // System instructions spell out the JSON shape (prompt fallback).
        let system_text = match &captured.messages[0].parts[0] {
            ContentPart::Text(text) => text.clone(),
            other => panic!("system message must be text, got {other:?}"),
        };
        assert!(system_text.contains("\"observations\""));
        assert!(system_text.contains("NOT a measurement"));
        assert!(captured.response_schema.is_some());
        // User message: intro + task, then label + image per image, closing.
        let user = &captured.messages[1];
        assert_eq!(user.role, ProviderRole::User);
        let image_parts: Vec<&crate::provider::ProviderImage> = user
            .parts
            .iter()
            .filter_map(|part| match part {
                ContentPart::Image(image) => Some(image),
                ContentPart::Text(_) => None,
            })
            .collect();
        assert_eq!(image_parts.len(), 2);
        for image in &image_parts {
            assert_eq!(image.data, IMAGE_BYTES);
            assert_eq!(image.media_type, "image/png");
        }
        let labels: Vec<String> = user
            .parts
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text(text) => Some(text.clone()),
                ContentPart::Image(_) => None,
            })
            .collect();
        let joined = labels.join("\n");
        assert!(
            joined.contains("id=\"ref-id\""),
            "missing ref label: {joined}"
        );
        assert!(joined.contains("id=\"render-id\""), "missing render label");
        assert!(joined.contains("role=reference"));
        assert!(joined.contains("role=render"));
        assert!(joined.contains("view=front"));
        assert!(joined.contains(&sha256_hex(IMAGE_BYTES)));
        assert!(joined.contains("declared_size=64x32"));
        assert!(
            joined.contains("Compare the images"),
            "task must be present"
        );
    }

    #[test]
    fn observe_omits_schema_when_structured_output_unavailable() {
        let dir = TempDir::new("no-schema");
        dir.write("a.png", IMAGE_BYTES);
        let request = request_with(vec![spec(
            "a",
            ObservationImageRole::Reference,
            "a.png",
            IMAGE_BYTES,
        )]);

        let adapter = Arc::new(MockAdapter::new(
            caps(true, false),
            MockReply::Text(observation_json("a")),
        ));
        let service = VisualObservationService::new(adapter.clone());
        let outcome = service
            .observe(&request, &dir.path, &CancellationToken::new())
            .expect("setup must succeed");
        assert!(!outcome.is_inconclusive());

        let captured = adapter.captured().expect("request captured");
        assert!(captured.response_schema.is_none());
        // The prompt still spells out the JSON shape (fallback path).
        let system_text = match &captured.messages[0].parts[0] {
            ContentPart::Text(text) => text.clone(),
            other => panic!("system message must be text, got {other:?}"),
        };
        assert!(system_text.contains("\"observations\""));
    }

    #[test]
    fn observe_empty_observations_list_is_valid() {
        let dir = TempDir::new("empty-list");
        dir.write("a.png", IMAGE_BYTES);
        let request = request_with(vec![spec(
            "a",
            ObservationImageRole::Reference,
            "a.png",
            IMAGE_BYTES,
        )]);

        let outcome = observe_with(
            caps(true, true),
            MockReply::Text(r#"{"observations": []}"#.to_owned()),
            &request,
            &dir.path,
        )
        .expect("setup must succeed");
        let ObservationOutcome::Observed(report) = &outcome else {
            panic!("expected Observed, got {outcome:?}");
        };
        assert!(report.observations.is_empty());
    }

    // -- unreliable responses -------------------------------------------------

    #[test]
    fn observe_rejects_untrustworthy_responses() {
        let dir = TempDir::new("unreliable");
        dir.write("a.png", IMAGE_BYTES);
        let request = request_with(vec![spec(
            "a",
            ObservationImageRole::Reference,
            "a.png",
            IMAGE_BYTES,
        )]);

        let unknown_id = observation_json("does-not-exist");
        let cases: Vec<(&str, &str)> = vec![
            ("not json at all", "not valid JSON"),
            (
                r#"{"observations": "nope"}"#,
                "violates the observation schema",
            ),
            (r#"{}"#, "violates the observation schema"),
            (
                r#"{"observations": [{"image_id": "a", "region": "r", "discrepancy": "d"}]}"#,
                "violates the observation schema",
            ),
            // Unknown image id (membership beyond the schema).
            (&unknown_id, "does not match any supplied image"),
            // Empty required text.
            (
                r#"{"observations": [{"image_id": "a", "region": "  ", "discrepancy": "d", "uncertainty": "u", "confidence": "low"}]}"#,
                "must not be empty",
            ),
        ];
        for (body, expected_fragment) in cases {
            let outcome = observe_with(
                caps(true, true),
                MockReply::Text(body.to_owned()),
                &request,
                &dir.path,
            )
            .expect("setup must succeed");
            let ObservationOutcome::Inconclusive(inconclusive) = &outcome else {
                panic!("expected Inconclusive for {body:?}, got {outcome:?}");
            };
            assert_eq!(inconclusive.reason, InconclusiveReason::UnreliableResponse);
            assert!(
                inconclusive.detail.contains(expected_fragment),
                "detail '{}' lacks fragment '{expected_fragment}' (body {body:?})",
                inconclusive.detail
            );
        }
    }

    #[test]
    fn observe_rejects_missing_content() {
        let dir = TempDir::new("no-content");
        dir.write("a.png", IMAGE_BYTES);
        let request = request_with(vec![spec(
            "a",
            ObservationImageRole::Reference,
            "a.png",
            IMAGE_BYTES,
        )]);

        let outcome = observe_with(caps(true, true), MockReply::NoContent, &request, &dir.path)
            .expect("setup must succeed");
        assert_eq!(
            outcome.inconclusive_reason(),
            Some(InconclusiveReason::UnreliableResponse)
        );
    }

    // -- inconclusive evidence states (R004) ---------------------------------

    #[test]
    fn observe_missing_image_file_is_inconclusive() {
        let dir = TempDir::new("missing");
        let request = request_with(vec![spec(
            "a",
            ObservationImageRole::Reference,
            "absent.png",
            IMAGE_BYTES,
        )]);

        let adapter = Arc::new(MockAdapter::new(
            caps(true, true),
            MockReply::Text(observation_json("a")),
        ));
        let service = VisualObservationService::new(adapter.clone());
        let outcome = service
            .observe(&request, &dir.path, &CancellationToken::new())
            .expect("setup must succeed");
        assert_eq!(
            outcome.inconclusive_reason(),
            Some(InconclusiveReason::MissingImages)
        );
        // No exchange happened: the missing image is caught before sending.
        assert_eq!(adapter.call_count(), 0);
    }

    #[test]
    fn observe_checksum_mismatch_is_incompatible() {
        let dir = TempDir::new("checksum");
        dir.write("a.png", IMAGE_BYTES);
        let mut declared = spec("a", ObservationImageRole::Reference, "a.png", IMAGE_BYTES);
        declared.sha256 = "0".repeat(64); // valid format, wrong value
        let request = request_with(vec![declared]);

        let outcome = observe_with(
            caps(true, true),
            MockReply::Text(observation_json("a")),
            &request,
            &dir.path,
        )
        .expect("setup must succeed");
        assert_eq!(
            outcome.inconclusive_reason(),
            Some(InconclusiveReason::IncompatibleImages)
        );
    }

    #[test]
    fn observe_empty_file_is_incompatible() {
        let dir = TempDir::new("empty-file");
        dir.write("a.png", b"");
        let mut declared = spec("a", ObservationImageRole::Reference, "a.png", IMAGE_BYTES);
        declared.sha256 = sha256_hex(b""); // checksum would match; emptiness must be caught
        let request = request_with(vec![declared]);

        let outcome = observe_with(
            caps(true, true),
            MockReply::Text(observation_json("a")),
            &request,
            &dir.path,
        )
        .expect("setup must succeed");
        let ObservationOutcome::Inconclusive(inconclusive) = &outcome else {
            panic!("expected Inconclusive, got {outcome:?}");
        };
        assert_eq!(inconclusive.reason, InconclusiveReason::IncompatibleImages);
        assert!(inconclusive.detail.contains("empty"));
    }

    #[test]
    fn observe_oversized_image_is_incompatible_without_reading() {
        let dir = TempDir::new("oversized");
        // Sparse file above the hard cap: metadata check must reject it
        // before any read.
        let path = dir.path.join("big.png");
        let file = fs::File::create(&path).expect("file must be created");
        file.set_len(MAX_PROVIDER_IMAGE_BYTES as u64 + 1)
            .expect("sparse extension");
        let declared = spec("big", ObservationImageRole::Render, "big.png", IMAGE_BYTES);

        let outcome = observe_with(
            caps(true, true),
            MockReply::Text(observation_json("big")),
            &request_with(vec![declared]),
            &dir.path,
        )
        .expect("setup must succeed");
        let ObservationOutcome::Inconclusive(inconclusive) = &outcome else {
            panic!("expected Inconclusive, got {outcome:?}");
        };
        assert_eq!(inconclusive.reason, InconclusiveReason::IncompatibleImages);
        assert!(inconclusive.detail.contains("exceeds the hard cap"));
    }

    #[cfg(unix)]
    #[test]
    fn observe_path_escape_via_symlink_is_incompatible() {
        let dir = TempDir::new("escape");
        // A file outside the image directory ...
        let outside = std::env::temp_dir().join(format!(
            "lm012-vision-outside-{}-{}.png",
            std::process::id(),
            "escape"
        ));
        fs::write(&outside, IMAGE_BYTES).expect("outside file");
        // ... linked from inside it.
        std::os::unix::fs::symlink(&outside, dir.path.join("linked.png"))
            .expect("symlink must be created");
        let declared = spec(
            "linked",
            ObservationImageRole::Render,
            "linked.png",
            IMAGE_BYTES,
        );

        let outcome = observe_with(
            caps(true, true),
            MockReply::Text(observation_json("linked")),
            &request_with(vec![declared]),
            &dir.path,
        )
        .expect("setup must succeed");
        let _ = fs::remove_file(&outside);
        let ObservationOutcome::Inconclusive(inconclusive) = &outcome else {
            panic!("expected Inconclusive, got {outcome:?}");
        };
        assert_eq!(inconclusive.reason, InconclusiveReason::IncompatibleImages);
        assert!(inconclusive.detail.contains("outside the image directory"));
    }

    #[test]
    fn observe_insufficient_images() {
        let dir = TempDir::new("insufficient");
        dir.write("ref.png", IMAGE_BYTES);

        // No images at all.
        let outcome = observe_with(
            caps(true, true),
            MockReply::Text(r#"{"observations": []}"#.to_owned()),
            &request_with(vec![]),
            &dir.path,
        )
        .expect("setup must succeed");
        assert_eq!(
            outcome.inconclusive_reason(),
            Some(InconclusiveReason::InsufficientImages)
        );

        // Required role absent among the usable images.
        let request = ObservationRequest::try_new(
            vec![spec(
                "ref",
                ObservationImageRole::Reference,
                "ref.png",
                IMAGE_BYTES,
            )],
            vec![
                ObservationImageRole::Reference,
                ObservationImageRole::Render,
            ],
            "Compare the reference with the render.",
            256,
        )
        .expect("valid request");
        let outcome = observe_with(
            caps(true, true),
            MockReply::Text(r#"{"observations": []}"#.to_owned()),
            &request,
            &dir.path,
        )
        .expect("setup must succeed");
        assert_eq!(
            outcome.inconclusive_reason(),
            Some(InconclusiveReason::InsufficientImages)
        );
    }

    // -- A3: text-only providers can never pass -------------------------------

    #[test]
    fn observe_text_only_provider_is_inconclusive_without_exchange() {
        let dir = TempDir::new("text-only");
        dir.write("a.png", IMAGE_BYTES);
        let request = request_with(vec![spec(
            "a",
            ObservationImageRole::Reference,
            "a.png",
            IMAGE_BYTES,
        )]);

        let adapter = Arc::new(MockAdapter::new(
            caps(false, false),
            MockReply::Text(observation_json("a")),
        ));
        let service = VisualObservationService::new(adapter.clone());
        let outcome = service
            .observe(&request, &dir.path, &CancellationToken::new())
            .expect("setup must succeed");

        let ObservationOutcome::Inconclusive(inconclusive) = &outcome else {
            panic!("a text-only provider must never yield Observed, got {outcome:?}");
        };
        assert_eq!(
            inconclusive.reason,
            InconclusiveReason::ProviderWithoutImageInput
        );
        // No exchange, no filesystem access beyond the capability check.
        assert_eq!(adapter.call_count(), 0);
    }

    #[test]
    fn observe_text_only_check_precedes_image_loading() {
        // Even with missing images, the text-only verdict comes first: the
        // capability gate must not depend on filesystem state.
        let dir = TempDir::new("text-only-order");
        let request = request_with(vec![spec(
            "a",
            ObservationImageRole::Reference,
            "absent.png",
            IMAGE_BYTES,
        )]);
        let outcome = observe_with(
            caps(false, true),
            MockReply::Text(observation_json("a")),
            &request,
            &dir.path,
        )
        .expect("setup must succeed");
        assert_eq!(
            outcome.inconclusive_reason(),
            Some(InconclusiveReason::ProviderWithoutImageInput)
        );
    }

    // -- error channels --------------------------------------------------------

    #[test]
    fn observe_propagates_provider_failures() {
        let dir = TempDir::new("failure");
        dir.write("a.png", IMAGE_BYTES);
        let request = request_with(vec![spec(
            "a",
            ObservationImageRole::Reference,
            "a.png",
            IMAGE_BYTES,
        )]);

        let error = observe_with(
            caps(true, true),
            MockReply::Fail(ProviderFailure::timeout("simulated timeout")),
            &request,
            &dir.path,
        )
        .expect_err("the exchange failure must propagate");
        match error {
            ObservationError::Provider(failure) => {
                assert_eq!(failure.kind, crate::provider::ProviderFailureKind::Timeout);
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn observe_missing_base_dir_is_setup_error() {
        let dir = TempDir::new("no-basedir");
        let absent = dir.path.join("absent-dir");
        let request = request_with(vec![spec(
            "a",
            ObservationImageRole::Reference,
            "a.png",
            IMAGE_BYTES,
        )]);
        let error = observe_with(
            caps(true, true),
            MockReply::Text(observation_json("a")),
            &request,
            &absent,
        )
        .expect_err("a missing image directory must be a setup error");
        assert!(matches!(error, ObservationError::Setup(_)));
    }

    #[test]
    fn observe_revalidates_bypassed_requests() {
        // Public fields allow bypassing construction; observe must
        // re-validate defensively (LM-011 pattern).
        let dir = TempDir::new("bypass");
        dir.write("a.png", IMAGE_BYTES);
        let bypassed = ObservationRequest {
            images: vec![
                spec("dup", ObservationImageRole::Reference, "a.png", IMAGE_BYTES),
                spec("dup", ObservationImageRole::Render, "a.png", IMAGE_BYTES),
            ],
            required_roles: Vec::new(),
            task: "task".to_owned(),
            max_output_tokens: 64,
        };
        let error = observe_with(
            caps(true, true),
            MockReply::Text(observation_json("dup")),
            &bypassed,
            &dir.path,
        )
        .expect_err("duplicate ids must be caught by re-validation");
        assert!(matches!(error, ObservationError::Setup(_)));
    }

    // -- helpers ----------------------------------------------------------------

    #[test]
    fn labels_and_tokens_are_stable() {
        assert_eq!(ObservationImageRole::Reference.as_str(), "reference");
        assert_eq!(ObservationImageRole::Render.as_str(), "render");
        assert_eq!(
            capability_state_label(CapabilityState::Verified),
            "verified"
        );
        assert_eq!(
            finish_reason_token(&FinishReason::Other("weird".to_owned())),
            "weird"
        );
        assert_eq!(finish_reason_token(&FinishReason::Length), "length");
    }
}
