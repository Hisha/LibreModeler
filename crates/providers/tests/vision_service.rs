//! LM-012 acceptance criterion A1: full-stack observation tests over the
//! wire — the real [`OpenAiCompatibleAdapter`] and the real
//! [`VisualObservationService`] against the std-library mock HTTP server.
//!
//! Covers: actual image bytes reaching the wire with identifiers and view
//! metadata, structured observations validated end to end, provenance
//! retention, and the text-only-provider guarantee (A3) including the
//! runtime-downgrade path.

mod common;

use base64::Engine;
use common::{MockReply, MockServer, completion_json, wait_for_requests};
use libremodeler_core::ImageId;
use libremodeler_core::backend::{CancellationToken, RenderView};
use libremodeler_core::provider::{CapabilityState, ProviderAdapter, ProviderFailureKind};
use libremodeler_core::vision::{
    InconclusiveReason, ObservationError, ObservationImage, ObservationImageRole,
    ObservationOutcome, ObservationRequest, VisualObservationService,
};
use libremodeler_providers::{OpenAiCompatibleAdapter, ProviderConfig};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Deterministic image bytes for the tests (the observation path never
/// decodes images; the mock endpoint accepts anything).
const IMAGE_BYTES: &[u8] = b"lm012-integration-fake-image-bytes";

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A unique temporary directory with the two fixture images, removed on drop.
struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "lm012-providers-{}-{tag}-{}",
            std::process::id(),
            tag
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("fixture dir must be created");
        fs::write(path.join("reference.png"), IMAGE_BYTES).expect("reference fixture");
        fs::write(path.join("render.png"), IMAGE_BYTES).expect("render fixture");
        Self { dir: path }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn config_for(server: &MockServer) -> ProviderConfig {
    ProviderConfig::new(server.base_url(), "mock-model").unwrap()
}

fn image_spec(id: &str, role: ObservationImageRole, view: RenderView) -> ObservationImage {
    ObservationImage::try_new(
        ImageId::new(id).expect("valid image id"),
        role,
        Some(view),
        format!("{}.png", role.as_str()),
        sha256_hex(IMAGE_BYTES),
        "image/png",
        Some(64),
        Some(32),
    )
    .expect("valid image spec")
}

fn comparison_request() -> ObservationRequest {
    ObservationRequest::try_new(
        vec![
            image_spec(
                "ref-plate",
                ObservationImageRole::Reference,
                RenderView::Front,
            ),
            image_spec(
                "render-plate",
                ObservationImageRole::Render,
                RenderView::Perspective,
            ),
        ],
        vec![
            ObservationImageRole::Reference,
            ObservationImageRole::Render,
        ],
        "Compare the reference plate with the render: report any positional \
         discrepancy of the red block.",
        256,
    )
    .expect("valid request")
}

fn observation_body(image_id: &str) -> String {
    completion_json(
        &serde_json::json!({
            "observations": [{
                "image_id": image_id,
                "region": "lower-right quadrant",
                "discrepancy": "the red block sits noticeably lower than in the reference",
                "uncertainty": "the exact pixel offset cannot be measured from these images",
                "confidence": "high",
                "suggested_action": "re-render with the documented perspective framing"
            }]
        })
        .to_string(),
    )
}

/// Extracts the base64 payload of a `data:` URL.
fn data_url_payload(url: &str) -> Option<Vec<u8>> {
    let (_, payload) = url.split_once(";base64,")?;
    base64::engine::general_purpose::STANDARD
        .decode(payload)
        .ok()
}

#[test]
fn observation_flows_over_the_wire_with_images_schema_and_provenance() {
    let server = MockServer::start(|_request| MockReply::json(observation_body("render-plate")));
    let adapter = OpenAiCompatibleAdapter::new(
        config_for(&server)
            .with_image_input(true)
            .with_structured_output(true),
    )
    .unwrap();
    let fixture = Fixture::new("happy");

    let service = VisualObservationService::new(Arc::new(adapter));
    let outcome = service
        .observe(
            &comparison_request(),
            &fixture.dir,
            &CancellationToken::new(),
        )
        .expect("the exchange must succeed");

    // Outcome: observed, with full provenance.
    let ObservationOutcome::Observed(report) = &outcome else {
        panic!("expected Observed, got {outcome:?}");
    };
    assert_eq!(report.images.len(), 2);
    assert_eq!(report.images[0].image_id.as_str(), "ref-plate");
    assert_eq!(report.images[0].role, ObservationImageRole::Reference);
    assert_eq!(report.images[0].view, Some(RenderView::Front));
    assert_eq!(report.images[0].sha256, sha256_hex(IMAGE_BYTES));
    assert_eq!(report.images[0].bytes_sent, IMAGE_BYTES.len());
    assert_eq!(report.images[1].image_id.as_str(), "render-plate");
    assert_eq!(report.images[1].view, Some(RenderView::Perspective));
    assert_eq!(report.observations.len(), 1);
    assert_eq!(report.observations[0].image_id.as_str(), "render-plate");
    assert_eq!(report.provider.provider_id, "openai-compatible");
    assert_eq!(report.provider.model_echo.as_deref(), Some("mock-model"));
    assert!(report.provider.structured_output_requested);
    assert_eq!(report.provider.finish_reason, "stop");

    // Wire: exactly one request carrying both images as data URLs, the
    // labels with ids/roles/views/checksums, and the response schema.
    let requests = wait_for_requests(&server, Duration::from_secs(5), |requests| {
        !requests.is_empty()
    })
    .expect("the observation request must reach the mock server");
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_str(&requests[0].body).expect("valid JSON body");

    assert_eq!(body["model"], json!("mock-model"));
    // Structured output was declared and available: the schema rides along.
    assert!(
        body.get("response_format").is_some(),
        "response_format must be attached: {body}"
    );
    assert_eq!(body["messages"][0]["role"], json!("system"));
    // Text-only messages use the plain-string content form (LM-011 wire).
    let system_text = body["messages"][0]["content"]
        .as_str()
        .expect("system content is a plain string");
    assert!(system_text.contains("\"observations\""));

    let content = body["messages"][1]["content"]
        .as_array()
        .expect("user message uses the parts array");
    let mut image_urls: Vec<&str> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    for part in content {
        match part["type"].as_str() {
            Some("image_url") => {
                image_urls.push(part["image_url"]["url"].as_str().expect("url"));
            }
            Some("text") => texts.push(part["text"].as_str().expect("text").to_owned()),
            other => panic!("unexpected part type: {other:?}"),
        }
    }
    assert_eq!(image_urls.len(), 2, "both images must be sent: {content:?}");
    for url in &image_urls {
        assert!(url.starts_with("data:image/png;base64,"), "got {url}");
        let decoded = data_url_payload(url).expect("valid base64 payload");
        assert_eq!(
            decoded, IMAGE_BYTES,
            "the exact declared bytes must be sent"
        );
    }
    let joined = texts.join("\n");
    assert!(
        joined.contains("id=\"ref-plate\""),
        "missing reference label: {joined}"
    );
    assert!(
        joined.contains("id=\"render-plate\""),
        "missing render label"
    );
    assert!(joined.contains("role=reference"));
    assert!(joined.contains("role=render"));
    assert!(joined.contains("view=front"));
    assert!(joined.contains("view=perspective"));
    assert!(joined.contains(&sha256_hex(IMAGE_BYTES)));
    assert!(joined.contains("declared_size=64x32"));
    assert!(joined.contains("Compare the reference plate"));
}

#[test]
fn text_only_adapter_yields_inconclusive_without_any_exchange() {
    // A3 at the integration level: nothing declared -> image input is
    // Unavailable -> the service must not even reach the network.
    let server = MockServer::start(|_request| MockReply::json(completion_json("ok")));
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server)).unwrap();
    let fixture = Fixture::new("text-only");

    let service = VisualObservationService::new(Arc::new(adapter));
    let outcome = service
        .observe(
            &comparison_request(),
            &fixture.dir,
            &CancellationToken::new(),
        )
        .expect("the capability verdict is not a failure");

    let ObservationOutcome::Inconclusive(inconclusive) = &outcome else {
        panic!("a text-only provider must never yield Observed, got {outcome:?}");
    };
    assert_eq!(
        inconclusive.reason,
        InconclusiveReason::ProviderWithoutImageInput
    );
    assert_eq!(server.request_count(), 0, "no request may be sent");
}

#[test]
fn image_rejection_downgrades_capability_and_blocks_later_observation() {
    // The endpoint declares image support but rejects image requests at
    // runtime: the first observation fails as an exchange error, the
    // adapter downgrades the cached capability, and the next observation
    // is honestly inconclusive without an exchange (A3 end to end).
    let server = MockServer::start(|request| {
        let body: Value = serde_json::from_str(&request.body).unwrap_or_default();
        let used_image = body["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["content"].as_array().is_some_and(|parts| {
                    parts.iter().any(|part| part["type"] == json!("image_url"))
                })
            })
        });
        if used_image {
            return MockReply::status(
                400,
                json!({"error": {"message": "this deployment does not support image input"}})
                    .to_string(),
            );
        }
        MockReply::json(completion_json("ok"))
    });
    let adapter =
        Arc::new(OpenAiCompatibleAdapter::new(config_for(&server).with_image_input(true)).unwrap());
    let fixture = Fixture::new("downgrade");
    let shared = Arc::clone(&adapter);
    let service = VisualObservationService::new(shared);

    let error = service
        .observe(
            &comparison_request(),
            &fixture.dir,
            &CancellationToken::new(),
        )
        .expect_err("the rejected exchange must surface as a provider failure");
    match &error {
        ObservationError::Provider(failure) => {
            assert_eq!(failure.kind, ProviderFailureKind::Unsupported);
            assert_eq!(failure.status, Some(400));
        }
        other => panic!("unexpected error: {other}"),
    }

    // The runtime evidence downgraded the cached capability.
    assert_eq!(
        adapter.capabilities().image_input,
        CapabilityState::Unavailable
    );
    assert_eq!(server.request_count(), 1);

    // A second attempt never reaches the network and is inconclusive.
    let outcome = service
        .observe(
            &comparison_request(),
            &fixture.dir,
            &CancellationToken::new(),
        )
        .expect("the capability verdict is not a failure");
    assert_eq!(
        outcome.inconclusive_reason(),
        Some(InconclusiveReason::ProviderWithoutImageInput)
    );
    assert_eq!(server.request_count(), 1, "no second request may be sent");
}

#[test]
fn malformed_observation_response_is_inconclusive_unreliable() {
    let server =
        MockServer::start(|_request| MockReply::json(completion_json("I see a red block.")));
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_image_input(true)).unwrap();
    let fixture = Fixture::new("malformed");

    let service = VisualObservationService::new(Arc::new(adapter));
    let outcome = service
        .observe(
            &comparison_request(),
            &fixture.dir,
            &CancellationToken::new(),
        )
        .expect("the exchange itself succeeds");

    let ObservationOutcome::Inconclusive(inconclusive) = &outcome else {
        panic!("a free-text answer must never yield Observed, got {outcome:?}");
    };
    assert_eq!(inconclusive.reason, InconclusiveReason::UnreliableResponse);
    assert!(inconclusive.detail.contains("not valid JSON"));
}

#[test]
fn observations_may_not_reference_unsupplied_images() {
    let server = MockServer::start(|_request| MockReply::json(observation_body("hallucinated")));
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_image_input(true)).unwrap();
    let fixture = Fixture::new("hallucination");

    let service = VisualObservationService::new(Arc::new(adapter));
    let outcome = service
        .observe(
            &comparison_request(),
            &fixture.dir,
            &CancellationToken::new(),
        )
        .expect("the exchange itself succeeds");

    let ObservationOutcome::Inconclusive(inconclusive) = &outcome else {
        panic!("an unknown image id must never yield Observed, got {outcome:?}");
    };
    assert_eq!(inconclusive.reason, InconclusiveReason::UnreliableResponse);
    assert!(
        inconclusive
            .detail
            .contains("does not match any supplied image")
    );
}
