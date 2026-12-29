//! The OpenAI-compatible provider adapter (LM-011; DESIGN.md 5.2, 13).
//!
//! [`OpenAiCompatibleAdapter`] implements the core [`ProviderAdapter`]
//! contract over any local endpoint speaking the OpenAI chat-completions
//! wire format. Responsibilities:
//!
//! - local validation and capability gating before any bytes are sent;
//! - timeouts and cancellation delegated to [`Transport`];
//! - fail-closed response parsing with local schema validation of
//!   tool-call arguments and structured content;
//! - an explicit [`probe`](ProviderAdapter::probe) that turns declared
//!   [`CapabilityState::Configured`] features into `Verified` or
//!   `Unavailable` outcomes, and runtime evidence that downgrades a cached
//!   capability;
//! - credential redaction on every wire-derived detail.

use crate::config::ProviderConfig;
use crate::transport::{ExchangeOutcome, Transport};
use crate::wire;
use libremodeler_core::backend::CancellationToken;
use libremodeler_core::provider::{
    CapabilityProbeOutcome, CapabilityState, ContentPart, GenerationLimits, ProviderAdapter,
    ProviderCapabilities, ProviderCapabilityId, ProviderDescriptor, ProviderFailure,
    ProviderFailureKind, ProviderMessage, ProviderProbeReport, ProviderRequest, ProviderResponse,
    ProviderRole, ResponseSchema, SchemaField, SchemaKind,
};
use std::sync::{Mutex, MutexGuard};

/// The probe baseline prompt: small, deterministic, cheap.
const PROBE_PROMPT: &str = "Reply with exactly: ok";
/// The image probe prompt (1x1 PNG payload).
const IMAGE_PROBE_PROMPT: &str = "What is shown in this image? Answer with a single word.";
/// The tool probe prompt: an explicit instruction to call the offered tool.
const TOOL_PROBE_PROMPT: &str = "Call the report_color tool with the color red.";
/// The structured-output probe prompt.
const STRUCTURED_PROBE_PROMPT: &str = "Return a JSON object whose verdict field is \"pass\".";
/// Token limit for probe requests (probes are minimal exchanges).
const PROBE_MAX_TOKENS: u32 = 64;

/// A 1x1 transparent PNG used by the image-input probe.
const PROBE_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// The adapter identity.
fn descriptor() -> Result<ProviderDescriptor, ProviderFailure> {
    ProviderDescriptor::try_new(
        "openai-compatible",
        "OpenAI-compatible endpoint",
        "chat-completions",
    )
    .map_err(|error| ProviderFailure::invalid_request(error.to_string()))
}

/// A configured OpenAI-compatible provider adapter.
///
/// Create with [`OpenAiCompatibleAdapter::new`] (or
/// [`ProviderConfig::from_env`] + `new`), verify with
/// [`ProviderAdapter::probe`], then use [`ProviderAdapter::complete`].
pub struct OpenAiCompatibleAdapter {
    descriptor: ProviderDescriptor,
    config: ProviderConfig,
    transport: Transport,
    capabilities: Mutex<ProviderCapabilities>,
}

impl OpenAiCompatibleAdapter {
    /// Creates an adapter from validated configuration.
    ///
    /// # Errors
    ///
    /// Returns a [`ProviderFailure`] when the descriptor is invalid or the
    /// derived chat URL cannot be parsed.
    pub fn new(config: ProviderConfig) -> Result<Self, ProviderFailure> {
        let descriptor = descriptor()?;
        let transport = Transport::new(&config)?;
        let capabilities = config.declared_capabilities();
        Ok(Self {
            descriptor,
            config,
            transport,
            capabilities: Mutex::new(capabilities),
        })
    }

    /// The configured endpoint's base URL (diagnostics).
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.config.base_url
    }

    /// The configured model identifier (diagnostics).
    #[must_use]
    pub fn model(&self) -> &str {
        &self.config.model
    }

    fn caps(&self) -> MutexGuard<'_, ProviderCapabilities> {
        // A poisoned mutex means another thread panicked while updating
        // capability state; the data is still structurally valid, so
        // recovery is safe here (fail-closed elsewhere, recoverable here).
        self.capabilities
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Validates the request locally and gates it against the current
    /// capability states. Returns which features the request uses so the
    /// failure handler can downgrade the right capability on runtime
    /// evidence.
    fn gate(&self, request: &ProviderRequest) -> Result<FeatureUsage, ProviderFailure> {
        request
            .validate()
            .map_err(|error| ProviderFailure::invalid_request(error.to_string()))?;
        let caps = self.caps();
        let mut usage = FeatureUsage::default();
        for message in &request.messages {
            for part in &message.parts {
                if let ContentPart::Image(image) = part {
                    usage.image = true;
                    if !caps.image_input_available() {
                        return Err(ProviderFailure::unsupported(
                            "image input is not available for the configured provider",
                        ));
                    }
                    if !caps.supported_image_formats.is_empty()
                        && !caps.supported_image_formats.contains(&image.media_type)
                    {
                        return Err(ProviderFailure::unsupported(format!(
                            "image media type '{}' is not declared for this provider",
                            image.media_type
                        )));
                    }
                    if image.data.len() > self.config.max_image_bytes {
                        return Err(ProviderFailure::invalid_request(format!(
                            "image payload of {} bytes exceeds the configured cap of {} bytes",
                            image.data.len(),
                            self.config.max_image_bytes
                        )));
                    }
                }
            }
        }
        if !request.tools.is_empty() {
            usage.tools = true;
            if !caps.tool_calls_available() {
                return Err(ProviderFailure::unsupported(
                    "tool calls are not available for the configured provider",
                ));
            }
        }
        if request.response_schema.is_some() {
            usage.structured = true;
            if !caps.structured_output_available() {
                return Err(ProviderFailure::unsupported(
                    "structured output is not available for the configured provider",
                ));
            }
        }
        Ok(usage)
    }

    /// Sends one already-built request and parses the normalized response.
    fn exchange(
        &self,
        request: &ProviderRequest,
        usage: &FeatureUsage,
        cancellation: &CancellationToken,
    ) -> Result<ProviderResponse, ProviderFailure> {
        let body = wire::build_request(&self.config.model, request);
        let body_text = serde_json::to_string(&body).map_err(|error| {
            ProviderFailure::internal(format!("request serialization failed: {error}"))
        })?;
        let outcome = self.transport.post(&body_text, cancellation)?;
        self.classify(outcome, request, usage)
    }

    /// Classifies an exchange outcome: 2xx parses into a response; 4xx may
    /// carry unsupported-feature evidence (downgrading the cached
    /// capability); everything else becomes an HTTP-class failure.
    fn classify(
        &self,
        outcome: ExchangeOutcome,
        request: &ProviderRequest,
        usage: &FeatureUsage,
    ) -> Result<ProviderResponse, ProviderFailure> {
        if (200..300).contains(&outcome.status) {
            let value: serde_json::Value =
                serde_json::from_str(&outcome.body).map_err(|error| {
                    ProviderFailure::malformed(format!("response is not valid JSON: {error}"))
                })?;
            let response = wire::parse_completion(&value, request)?;
            return Ok(response);
        }

        let detail = wire::parse_error_detail(&outcome.body);
        let detail = self.transport.sanitize_detail(&detail);

        if (400..500).contains(&outcome.status)
            && let Some(feature) = unsupported_feature_evidence(&detail)
            && self.request_uses_feature(feature, usage)
        {
            // Runtime evidence that the endpoint rejects a feature the
            // request actually used: downgrade the cached capability
            // (DESIGN.md 5.2 — configured is not verified).
            let mut caps = self.caps();
            match feature {
                FeatureKind::Image => caps.image_input = CapabilityState::Unavailable,
                FeatureKind::Tools => caps.tool_calls = CapabilityState::Unavailable,
                FeatureKind::Structured => caps.structured_output = CapabilityState::Unavailable,
            }
            drop(caps);
            let mut failure = ProviderFailure::unsupported(format!(
                "endpoint rejected the request (HTTP {}): {detail}",
                outcome.status
            ));
            // Carry the triggering status so callers can correlate the
            // downgrade with the endpoint's response.
            failure.status = Some(outcome.status);
            return Err(failure);
        }

        Err(ProviderFailure::http(outcome.status, detail))
    }

    /// Whether the request actually exercised `feature` (evidence about an
    /// unused feature is not grounds for downgrading it).
    fn request_uses_feature(&self, feature: FeatureKind, usage: &FeatureUsage) -> bool {
        match feature {
            FeatureKind::Image => usage.image,
            FeatureKind::Tools => usage.tools,
            FeatureKind::Structured => usage.structured,
        }
    }

    /// Runs one probe step against the endpoint.
    fn probe_step(
        &self,
        request: &ProviderRequest,
        capability: ProviderCapabilityId,
        cancellation: &CancellationToken,
        verify: impl FnOnce(&ProviderResponse) -> ProbeStepResult,
    ) -> CapabilityProbeOutcome {
        let usage = match self.gate(request) {
            Ok(usage) => usage,
            Err(failure) => {
                return CapabilityProbeOutcome {
                    capability,
                    state: CapabilityState::Unavailable,
                    detail: failure.detail,
                };
            }
        };
        match self.exchange(request, &usage, cancellation) {
            Ok(response) => {
                let result = verify(&response);
                CapabilityProbeOutcome {
                    capability,
                    state: result.state,
                    detail: result.detail,
                }
            }
            Err(failure) => match failure.kind {
                ProviderFailureKind::Unsupported => CapabilityProbeOutcome {
                    capability,
                    state: CapabilityState::Unavailable,
                    detail: failure.detail,
                },
                // Transport, timeout, rate-limit, server, cancellation and
                // malformed failures say nothing about the feature itself:
                // leave the declared state unchanged (inconclusive).
                _ => CapabilityProbeOutcome {
                    capability,
                    state: CapabilityState::Configured,
                    detail: format!("probe inconclusive: {}", failure.detail),
                },
            },
        }
    }
}

/// Which features a request uses (for capability downgrades).
#[derive(Default, Clone, Copy, Debug)]
struct FeatureUsage {
    image: bool,
    tools: bool,
    structured: bool,
}

/// The feature a 4xx body gives evidence about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FeatureKind {
    Image,
    Tools,
    Structured,
}

/// Detects explicit "unsupported feature" evidence in an error detail.
///
/// The patterns are deliberately narrow (explicit negations of support) so
/// ordinary validation errors are not mistaken for capability rejections.
fn unsupported_feature_evidence(detail_lower: &str) -> Option<FeatureKind> {
    let negations = [
        "does not support",
        "do not support",
        "not support",
        "is not supported",
        "are not supported",
        "unsupported",
        "no support for",
    ];
    if !negations
        .iter()
        .any(|pattern| detail_lower.contains(pattern))
    {
        return None;
    }
    if detail_lower.contains("image") || detail_lower.contains("vision") {
        Some(FeatureKind::Image)
    } else if detail_lower.contains("tool") {
        Some(FeatureKind::Tools)
    } else if detail_lower.contains("response_format")
        || detail_lower.contains("structured")
        || detail_lower.contains("json schema")
    {
        Some(FeatureKind::Structured)
    } else {
        // Explicit negation without a feature keyword: treat as a generic
        // rejection, not capability evidence.
        None
    }
}

/// The verdict of one probe step's success path.
struct ProbeStepResult {
    state: CapabilityState,
    detail: String,
}

impl ProviderAdapter for OpenAiCompatibleAdapter {
    fn descriptor(&self) -> ProviderDescriptor {
        self.descriptor.clone()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.caps().clone()
    }

    fn probe(&self) -> Result<ProviderProbeReport, ProviderFailure> {
        let cancellation = CancellationToken::new();
        let mut outcomes = Vec::new();

        // Baseline text inference: mandatory, fatal on failure. The
        // endpoint must be reachable and produce a parseable completion;
        // without it the provider is unusable.
        let baseline = ProviderRequest::try_new(
            vec![ProviderMessage::try_new(
                ProviderRole::User,
                vec![ContentPart::Text(PROBE_PROMPT.to_owned())],
            )?],
            GenerationLimits::try_new(Some(PROBE_MAX_TOKENS), None)?,
        )?;
        let baseline_usage = self.gate(&baseline)?;
        let baseline_response = self.exchange(&baseline, &baseline_usage, &cancellation)?;
        let baseline_detail = match baseline_response.text.as_deref() {
            Some(text) if !text.trim().is_empty() => {
                format!(
                    "endpoint generated a completion ({} chars)",
                    text.trim().len()
                )
            }
            _ => "endpoint generated a completion".to_owned(),
        };
        outcomes.push(CapabilityProbeOutcome {
            capability: ProviderCapabilityId::Baseline,
            state: CapabilityState::Verified,
            detail: baseline_detail,
        });

        // Streaming is never verified: no LM-011 adapter implements it.
        outcomes.push(CapabilityProbeOutcome {
            capability: ProviderCapabilityId::Streaming,
            state: CapabilityState::Unavailable,
            detail: "streaming is not implemented by LM-011 adapters".to_owned(),
        });

        // Per-feature probes for everything declared but not yet known to
        // be unavailable.
        let caps = self.caps();
        let probe_image = caps.image_input != CapabilityState::Unavailable;
        let probe_tools = caps.tool_calls != CapabilityState::Unavailable;
        let probe_structured = caps.structured_output != CapabilityState::Unavailable;
        drop(caps);

        if probe_image {
            let request = image_probe_request()?;
            outcomes.push(self.probe_step(
                &request,
                ProviderCapabilityId::ImageInput,
                &cancellation,
                |_| ProbeStepResult {
                    state: CapabilityState::Verified,
                    detail: "endpoint accepted an image input request".to_owned(),
                },
            ));
        }
        if probe_tools {
            let request = tool_probe_request()?;
            outcomes.push(self.probe_step(
                &request,
                ProviderCapabilityId::ToolCalls,
                &cancellation,
                |response| {
                    if response.has_tool_calls() {
                        ProbeStepResult {
                            state: CapabilityState::Verified,
                            detail: "endpoint exercised a tool call".to_owned(),
                        }
                    } else {
                        // The endpoint accepted the tool definition but the
                        // model did not call it: protocol compatibility
                        // alone does not verify tool calls (DESIGN.md 5.2),
                        // so the state stays Configured.
                        ProbeStepResult {
                            state: CapabilityState::Configured,
                            detail: "endpoint accepted tool definitions but returned no tool calls"
                                .to_owned(),
                        }
                    }
                },
            ));
        }
        if probe_structured {
            let request = structured_probe_request()?;
            outcomes.push(self.probe_step(
                &request,
                ProviderCapabilityId::StructuredOutput,
                &cancellation,
                |response| {
                    let schema = request.response_schema.as_ref().expect("probe schema");
                    match response.text.as_deref() {
                        None => ProbeStepResult {
                            state: CapabilityState::Unavailable,
                            detail: "endpoint returned no content for a structured request".into(),
                        },
                        Some(text) => match serde_json::from_str::<serde_json::Value>(text) {
                            Err(error) => ProbeStepResult {
                                state: CapabilityState::Unavailable,
                                detail: format!(
                                    "content is not valid JSON despite response_format: {error}"
                                ),
                            },
                            Ok(value) => match schema.validate_value(&value) {
                                Ok(()) => ProbeStepResult {
                                    state: CapabilityState::Verified,
                                    detail: "response matched the requested schema".to_owned(),
                                },
                                Err(error) => ProbeStepResult {
                                    state: CapabilityState::Unavailable,
                                    detail: format!(
                                        "response violated the requested schema: {error}"
                                    ),
                                },
                            },
                        },
                    }
                },
            ));
        }

        // Apply the probe outcomes to the cached capabilities: a feature
        // probe's result (Verified / Unavailable / unchanged Configured)
        // becomes the adapter's reported state.
        {
            let mut caps = self.caps();
            for outcome in &outcomes {
                match outcome.capability {
                    ProviderCapabilityId::ImageInput => caps.image_input = outcome.state,
                    ProviderCapabilityId::ToolCalls => caps.tool_calls = outcome.state,
                    ProviderCapabilityId::StructuredOutput => {
                        caps.structured_output = outcome.state
                    }
                    _ => {}
                }
            }
        }

        let capabilities = self.caps().clone();
        Ok(ProviderProbeReport {
            capabilities,
            outcomes,
        })
    }

    fn complete(
        &self,
        request: &ProviderRequest,
        cancellation: &CancellationToken,
    ) -> Result<ProviderResponse, ProviderFailure> {
        let usage = self.gate(request)?;
        self.exchange(request, &usage, cancellation)
    }
}

/// Builds the image-input probe request (1x1 PNG + short question).
fn image_probe_request() -> Result<ProviderRequest, ProviderFailure> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let data = STANDARD.decode(PROBE_PNG_BASE64).map_err(|error| {
        ProviderFailure::internal(format!("probe image fixture is corrupt: {error}"))
    })?;
    let image = libremodeler_core::provider::ProviderImage::try_new("image/png", data)
        .map_err(|error| ProviderFailure::internal(error.to_string()))?;
    Ok(ProviderRequest::try_new(
        vec![ProviderMessage::try_new(
            ProviderRole::User,
            vec![
                ContentPart::Text(IMAGE_PROBE_PROMPT.to_owned()),
                ContentPart::Image(image),
            ],
        )?],
        GenerationLimits::try_new(Some(PROBE_MAX_TOKENS), None)?,
    )?)
}

/// Builds the tool-call probe request (one trivial tool offered).
fn tool_probe_request() -> Result<ProviderRequest, ProviderFailure> {
    let parameters = ResponseSchema::try_new(
        "report_color_params",
        vec![
            SchemaField::scalar("color", SchemaKind::String, true)
                .expect("valid field spec")
                .with_description("the color to report"),
        ],
    )?;
    let tool = libremodeler_core::provider::ToolSchema::try_new(
        "report_color",
        "Report a color name.",
        parameters,
    )?;
    let mut request = ProviderRequest::try_new(
        vec![ProviderMessage::try_new(
            ProviderRole::User,
            vec![ContentPart::Text(TOOL_PROBE_PROMPT.to_owned())],
        )?],
        GenerationLimits::try_new(Some(PROBE_MAX_TOKENS), None)?,
    )?;
    request.tools = vec![tool];
    Ok(request)
}

/// Builds the structured-output probe request (small enum schema).
fn structured_probe_request() -> Result<ProviderRequest, ProviderFailure> {
    let schema = ResponseSchema::try_new(
        "probe_verdict",
        vec![
            SchemaField::scalar("verdict", SchemaKind::String, true)
                .map_err(ProviderFailure::from)?
                .with_enum(vec!["pass".to_owned(), "fail".to_owned()]),
        ],
    )?;
    let mut request = ProviderRequest::try_new(
        vec![ProviderMessage::try_new(
            ProviderRole::User,
            vec![ContentPart::Text(STRUCTURED_PROBE_PROMPT.to_owned())],
        )?],
        GenerationLimits::try_new(Some(PROBE_MAX_TOKENS), None)?,
    )?;
    request.response_schema = Some(schema);
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_png_fixture_is_valid_png() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let data = STANDARD.decode(PROBE_PNG_BASE64).unwrap();
        assert_eq!(
            &data[..8],
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
        );
        // Sanity: the fixture decodes to a small image (well under caps).
        assert!(data.len() < 1024);
    }

    #[test]
    fn unsupported_evidence_detection() {
        assert_eq!(
            unsupported_feature_evidence("this model does not support image input"),
            Some(FeatureKind::Image)
        );
        assert_eq!(
            unsupported_feature_evidence("vision is not supported by this deployment"),
            Some(FeatureKind::Image)
        );
        assert_eq!(
            unsupported_feature_evidence("tool calls are unsupported"),
            Some(FeatureKind::Tools)
        );
        assert_eq!(
            unsupported_feature_evidence("response_format is not supported"),
            Some(FeatureKind::Structured)
        );
        assert_eq!(
            unsupported_feature_evidence("json schema validation failed"),
            None // no negation keyword
        );
        assert_eq!(
            unsupported_feature_evidence("invalid api key"),
            None // no negation, no feature keyword
        );
        assert_eq!(unsupported_feature_evidence("something is wrong"), None);
    }

    #[test]
    fn probe_requests_build() {
        let request = image_probe_request().unwrap();
        request.validate().unwrap();
        let request = tool_probe_request().unwrap();
        request.validate().unwrap();
        assert_eq!(request.tools.len(), 1);
        let request = structured_probe_request().unwrap();
        request.validate().unwrap();
        assert!(request.response_schema.is_some());
    }

    #[test]
    fn adapter_construction_and_identity() {
        let config = ProviderConfig::new("http://127.0.0.1:9", "test-model").unwrap();
        let adapter = OpenAiCompatibleAdapter::new(config).unwrap();
        assert_eq!(adapter.descriptor().provider_id, "openai-compatible");
        assert_eq!(adapter.base_url(), "http://127.0.0.1:9");
        assert_eq!(adapter.model(), "test-model");
        let caps = adapter.capabilities();
        assert_eq!(caps.image_input, CapabilityState::Unavailable);
    }

    #[test]
    fn gate_refuses_unavailable_capabilities() {
        let config = ProviderConfig::new("http://127.0.0.1:9", "m").unwrap();
        let adapter = OpenAiCompatibleAdapter::new(config).unwrap();

        // Image request with image input undeclared.
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let image = libremodeler_core::provider::ProviderImage::try_new(
            "image/png",
            STANDARD.decode(PROBE_PNG_BASE64).unwrap(),
        )
        .unwrap();
        let request = ProviderRequest::try_new(
            vec![
                ProviderMessage::try_new(ProviderRole::User, vec![ContentPart::Image(image)])
                    .unwrap(),
            ],
            GenerationLimits::try_new(None, None).unwrap(),
        )
        .unwrap();
        let failure = adapter.gate(&request).unwrap_err();
        assert_eq!(failure.kind, ProviderFailureKind::Unsupported);

        // Tool request with tool calls undeclared.
        let parameters = ResponseSchema::try_new(
            "p",
            vec![SchemaField::scalar("x", SchemaKind::String, false).unwrap()],
        )
        .unwrap();
        let mut request = ProviderRequest::try_new(
            vec![
                ProviderMessage::try_new(ProviderRole::User, vec![ContentPart::Text("hi".into())])
                    .unwrap(),
            ],
            GenerationLimits::try_new(None, None).unwrap(),
        )
        .unwrap();
        request.tools = vec![
            libremodeler_core::provider::ToolSchema::try_new("t", "desc", parameters).unwrap(),
        ];
        let failure = adapter.gate(&request).unwrap_err();
        assert_eq!(failure.kind, ProviderFailureKind::Unsupported);
    }

    #[test]
    fn gate_enforces_image_cap_and_format() {
        let config = ProviderConfig::new("http://127.0.0.1:9", "m")
            .unwrap()
            .with_image_input(true)
            .with_max_image_bytes(16)
            .unwrap()
            .with_supported_image_formats(vec!["image/jpeg".to_owned()])
            .unwrap();
        let adapter = OpenAiCompatibleAdapter::new(config).unwrap();

        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let big = vec![0u8; 32];
        let image = libremodeler_core::provider::ProviderImage::try_new("image/jpeg", big).unwrap();
        let request = ProviderRequest::try_new(
            vec![
                ProviderMessage::try_new(ProviderRole::User, vec![ContentPart::Image(image)])
                    .unwrap(),
            ],
            GenerationLimits::try_new(None, None).unwrap(),
        )
        .unwrap();
        let failure = adapter.gate(&request).unwrap_err();
        assert_eq!(failure.kind, ProviderFailureKind::InvalidRequest);
        assert!(failure.detail.contains("cap"));

        // Undeclared format.
        let image = libremodeler_core::provider::ProviderImage::try_new(
            "image/png",
            STANDARD.decode(PROBE_PNG_BASE64).unwrap(),
        )
        .unwrap();
        let request = ProviderRequest::try_new(
            vec![
                ProviderMessage::try_new(ProviderRole::User, vec![ContentPart::Image(image)])
                    .unwrap(),
            ],
            GenerationLimits::try_new(None, None).unwrap(),
        )
        .unwrap();
        let failure = adapter.gate(&request).unwrap_err();
        assert_eq!(failure.kind, ProviderFailureKind::Unsupported);
    }
}
