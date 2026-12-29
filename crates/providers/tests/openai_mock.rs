//! LM-011 acceptance criterion A1: mock HTTP server tests for the
//! OpenAI-compatible adapter — successful, malformed, timeout,
//! cancellation and unsupported responses, plus wire-shape assertions,
//! status classification, capability gating/downgrades and secret
//! redaction.

mod common;

use common::{MockReply, MockServer, completion_json, wait_for_requests};
use libremodeler_core::backend::CancellationToken;
use libremodeler_providers::provider::{
    CapabilityProbeOutcome, CapabilityState, ContentPart, FinishReason, GenerationLimits,
    ProviderAdapter, ProviderCapabilityId, ProviderFailure, ProviderFailureKind, ProviderImage,
    ProviderMessage, ProviderRequest, ProviderRole, ResponseSchema, SchemaField, SchemaKind,
    ToolSchema,
};
use libremodeler_providers::{OpenAiCompatibleAdapter, ProviderConfig, Secret};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A 1x1 PNG for image tests.
const TINY_PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

fn config_for(server: &MockServer) -> ProviderConfig {
    ProviderConfig::new(server.base_url(), "mock-model").unwrap()
}

fn adapter_for(server: &MockServer) -> OpenAiCompatibleAdapter {
    OpenAiCompatibleAdapter::new(config_for(server)).unwrap()
}

fn text_request(text: &str) -> ProviderRequest {
    ProviderRequest::try_new(
        vec![
            ProviderMessage::try_new(
                ProviderRole::System,
                vec![ContentPart::Text("be brief".into())],
            )
            .unwrap(),
            ProviderMessage::try_new(ProviderRole::User, vec![ContentPart::Text(text.into())])
                .unwrap(),
        ],
        GenerationLimits::try_new(Some(64), Some(0.5)).unwrap(),
    )
    .unwrap()
}

fn echo_server() -> MockServer {
    MockServer::start(|_| MockReply::json(completion_json("pong")))
}

// ---------------------------------------------------------------------------
// Successful responses
// ---------------------------------------------------------------------------

#[test]
fn text_completion_success_and_wire_shape() {
    let server = echo_server();
    let adapter = adapter_for(&server);
    let token = CancellationToken::new();

    let response = adapter.complete(&text_request("ping"), &token).unwrap();
    assert_eq!(response.text.as_deref(), Some("pong"));
    assert_eq!(response.finish_reason, FinishReason::Stop);
    let usage = response.usage.expect("usage telemetry");
    assert_eq!(
        (
            usage.prompt_tokens,
            usage.completion_tokens,
            usage.total_tokens
        ),
        (Some(8), Some(4), Some(12))
    );
    assert_eq!(response.model.as_deref(), Some("mock-model"));
    assert!(!response.has_tool_calls());

    // Wire shape: one recorded request with the expected JSON body.
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    assert!(request.path.ends_with("/chat/completions"));
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(
        request.header("authorization"),
        None,
        "no key configured: no auth header"
    );

    let body: Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(body["model"], json!("mock-model"));
    assert_eq!(body["max_tokens"], json!(64));
    assert_eq!(body["temperature"], json!(0.5));
    assert_eq!(body["stream"], json!(false));
    assert_eq!(body["messages"][0]["role"], json!("system"));
    assert_eq!(body["messages"][0]["content"], json!("be brief"));
    assert_eq!(body["messages"][1]["role"], json!("user"));
    assert_eq!(body["messages"][1]["content"], json!("ping"));
    assert!(body.get("tools").is_none());
    assert!(body.get("response_format").is_none());
}

#[test]
fn image_request_sends_data_url() {
    let server = MockServer::start(|_| MockReply::json(completion_json("a dot")));
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_image_input(true)).unwrap();
    let token = CancellationToken::new();

    let mut request = text_request("what is this?");
    request.messages[1].parts.push(ContentPart::Image(
        ProviderImage::try_new("image/png", TINY_PNG.to_vec()).unwrap(),
    ));
    let response = adapter.complete(&request, &token).unwrap();
    assert_eq!(response.text.as_deref(), Some("a dot"));

    let body: Value = serde_json::from_str(&server.requests()[0].body).unwrap();
    let content = &body["messages"][1]["content"];
    assert!(content.is_array(), "image messages use the parts array");
    assert_eq!(content[0], json!({"type": "text", "text": "what is this?"}));
    assert_eq!(content[1]["type"], json!("image_url"));
    let url = content[1]["image_url"]["url"].as_str().unwrap();
    assert!(url.starts_with("data:image/png;base64,"), "got {url}");
    // Payload round-trips through the data URL.
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let decoded = STANDARD
        .decode(url.trim_start_matches("data:image/png;base64,"))
        .unwrap();
    assert_eq!(decoded, TINY_PNG.to_vec());
}

#[test]
fn tool_call_flow_and_result_round_trip() {
    let server =
        MockServer::start(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            if body.get("tools").is_some() {
                MockReply::json(json!({
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_1",
                            "type": "function",
                            "function": {"name": "create_cube", "arguments": "{\"size\": 2}"}
                        }]
                    },
                    "finish_reason": "tool_calls"
                }]
            }).to_string())
            } else {
                MockReply::json(completion_json("cube created"))
            }
        });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_tool_calls(true)).unwrap();
    let token = CancellationToken::new();

    let parameters = ResponseSchema::try_new(
        "cube_params",
        vec![SchemaField::scalar("size", SchemaKind::Integer, true).unwrap()],
    )
    .unwrap();
    let mut request = text_request("make a cube");
    request.tools = vec![ToolSchema::try_new("create_cube", "Create a cube", parameters).unwrap()];

    let response = adapter.complete(&request, &token).unwrap();
    assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    assert_eq!(response.tool_calls.len(), 1);
    assert_eq!(response.tool_calls[0].name, "create_cube");
    assert_eq!(response.tool_calls[0].arguments, json!({"size": 2}));
    assert_eq!(response.tool_calls[0].id, "call_1");

    // Wire: tools advertised as function tools with a JSON Schema.
    let body: Value = serde_json::from_str(&server.requests()[0].body).unwrap();
    assert_eq!(body["tools"][0]["type"], json!("function"));
    assert_eq!(body["tools"][0]["function"]["name"], json!("create_cube"));
    assert_eq!(
        body["tools"][0]["function"]["parameters"]["properties"]["size"]["type"],
        json!("integer")
    );

    // Follow-up: the tool result message carries the correlation id.
    let mut follow_up = ProviderRequest::try_new(
        vec![
            ProviderMessage::try_new(
                ProviderRole::User,
                vec![ContentPart::Text("make a cube".into())],
            )
            .unwrap(),
            ProviderMessage::tool_result("call_1", vec![ContentPart::Text("cube created".into())])
                .unwrap(),
        ],
        GenerationLimits::try_new(Some(64), None).unwrap(),
    )
    .unwrap();
    follow_up.tools = request.tools.clone();
    adapter.complete(&follow_up, &token).unwrap();
    let body: Value = serde_json::from_str(&server.requests()[1].body).unwrap();
    assert_eq!(body["messages"][1]["role"], json!("tool"));
    assert_eq!(body["messages"][1]["tool_call_id"], json!("call_1"));
}

#[test]
fn structured_output_request_shape() {
    let server = MockServer::start(|_| MockReply::json(completion_json(r#"{"verdict": "pass"}"#)));
    let adapter =
        OpenAiCompatibleAdapter::new(config_for(&server).with_structured_output(true)).unwrap();
    let token = CancellationToken::new();

    let schema = ResponseSchema::try_new(
        "verdict",
        vec![
            SchemaField::scalar("verdict", SchemaKind::String, true)
                .unwrap()
                .with_enum(vec!["pass".into(), "fail".into()]),
        ],
    )
    .unwrap();
    let mut request = text_request("judge this");
    request.response_schema = Some(schema);

    let response = adapter.complete(&request, &token).unwrap();
    assert_eq!(response.text.as_deref(), Some(r#"{"verdict": "pass"}"#));

    let body: Value = serde_json::from_str(&server.requests()[0].body).unwrap();
    assert_eq!(body["response_format"]["type"], json!("json_schema"));
    assert_eq!(
        body["response_format"]["json_schema"]["name"],
        json!("verdict")
    );
    assert_eq!(
        body["response_format"]["json_schema"]["strict"],
        json!(true)
    );
    assert_eq!(
        body["response_format"]["json_schema"]["schema"]["properties"]["verdict"]["enum"],
        json!(["pass", "fail"])
    );
}

// ---------------------------------------------------------------------------
// Malformed responses (A1: "malformed")
// ---------------------------------------------------------------------------

#[test]
fn malformed_response_bodies() {
    // Not JSON at all.
    let server = MockServer::start(|_| MockReply::json("<html>not json</html>"));
    let adapter = adapter_for(&server);
    let failure = adapter
        .complete(&text_request("x"), &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Malformed);

    // Valid JSON, wrong shape.
    let server = MockServer::start(|_| MockReply::json(r#"{"ok": true}"#));
    let adapter = adapter_for(&server);
    let failure = adapter
        .complete(&text_request("x"), &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Malformed);
    assert!(failure.detail.contains("choices"));

    // Empty choices.
    let server = MockServer::start(|_| MockReply::json(r#"{"choices": []}"#));
    let adapter = adapter_for(&server);
    let failure = adapter
        .complete(&text_request("x"), &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Malformed);

    // Wrong content type.
    let server =
        MockServer::start(|_| MockReply::json(r#"{"choices": [{"message": {"content": 42}}]}"#));
    let adapter = adapter_for(&server);
    let failure = adapter
        .complete(&text_request("x"), &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Malformed);
    assert!(failure.detail.contains("unsupported type"));
}

#[test]
fn tool_call_protocol_errors() {
    let parameters = ResponseSchema::try_new(
        "color_params",
        vec![SchemaField::scalar("color", SchemaKind::String, true).unwrap()],
    )
    .unwrap();
    let tool_request = || {
        let mut request = text_request("pick a color");
        request.tools = vec![
            ToolSchema::try_new("report_color", "Report a color", parameters.clone()).unwrap(),
        ];
        request
    };

    // Unknown tool name.
    let server = MockServer::start(|_| {
        MockReply::json(
            json!({"choices": [{"message": {"tool_calls": [
                {"function": {"name": "rm_rf", "arguments": "{}"}}
            ]}}]})
            .to_string(),
        )
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_tool_calls(true)).unwrap();
    let failure = adapter
        .complete(&tool_request(), &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Malformed);
    assert!(failure.detail.contains("unknown tool"));

    // Arguments are not valid JSON.
    let server = MockServer::start(|_| {
        MockReply::json(
            json!({"choices": [{"message": {"tool_calls": [
                {"function": {"name": "report_color", "arguments": "{oops"}}
            ]}}]})
            .to_string(),
        )
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_tool_calls(true)).unwrap();
    let failure = adapter
        .complete(&tool_request(), &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Malformed);

    // Arguments violate the offered schema (local validation, DESIGN 5.2).
    let server = MockServer::start(|_| {
        MockReply::json(
            json!({"choices": [{"message": {"tool_calls": [
                {"function": {"name": "report_color", "arguments": "{\"color\": 42}"}}
            ]}}]})
            .to_string(),
        )
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_tool_calls(true)).unwrap();
    let failure = adapter
        .complete(&tool_request(), &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::SchemaMismatch);
    assert!(failure.detail.contains("report_color"));
}

// ---------------------------------------------------------------------------
// Timeout and cancellation (A1: "timeout")
// ---------------------------------------------------------------------------

#[test]
fn slow_endpoint_times_out() {
    let server = MockServer::start(|_| {
        MockReply::json(completion_json("late")).with_delay(Duration::from_secs(5))
    });
    let adapter = OpenAiCompatibleAdapter::new(
        config_for(&server)
            .with_timeouts(Duration::from_millis(100), Duration::from_millis(300))
            .unwrap(),
    )
    .unwrap();

    let failure = adapter
        .complete(&text_request("x"), &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Timeout);
    assert!(failure.retryable, "timeouts are retryable");
}

#[test]
fn cancelled_before_send_sends_nothing() {
    let server = echo_server();
    let adapter = adapter_for(&server);
    let token = CancellationToken::new();
    token.cancel();

    let failure = adapter.complete(&text_request("x"), &token).unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Cancelled);
    assert_eq!(
        server.request_count(),
        0,
        "a cancelled request must not hit the network"
    );
}

#[test]
fn cancelled_mid_flight_returns_promptly() {
    let server = MockServer::start(|_| {
        MockReply::json(completion_json("late")).with_delay(Duration::from_secs(30))
    });
    let adapter = Arc::new(adapter_for(&server));
    let token = CancellationToken::new();

    let (completion_sender, completion_receiver) = std::sync::mpsc::channel();
    let worker_adapter = Arc::clone(&adapter);
    let worker_token = token.clone();
    std::thread::spawn(move || {
        let result = worker_adapter.complete(&text_request("x"), &worker_token);
        let _ = completion_sender.send(result);
    });

    // Wait until the server has the request in flight, then cancel.
    assert!(
        wait_for_requests(&server, Duration::from_secs(5), |requests| !requests
            .is_empty())
        .is_some(),
        "server never saw the request"
    );
    token.cancel();

    let started = Instant::now();
    let failure = completion_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("cancelled complete must return")
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancellation should not wait for the slow endpoint"
    );
}

// ---------------------------------------------------------------------------
// HTTP status classification
// ---------------------------------------------------------------------------

#[test]
fn status_classes_map_to_failure_kinds() {
    let cases: &[(u16, ProviderFailureKind, bool)] = &[
        (400, ProviderFailureKind::Http, false),
        (401, ProviderFailureKind::Auth, false),
        (403, ProviderFailureKind::Auth, false),
        (404, ProviderFailureKind::Http, false),
        (429, ProviderFailureKind::RateLimited, true),
        (500, ProviderFailureKind::Server, true),
        (503, ProviderFailureKind::Server, true),
    ];
    for (status, expected_kind, expected_retryable) in cases {
        let server = MockServer::start(move |_| {
            MockReply::status(*status, json!({"error": {"message": "boom"}}).to_string())
        });
        let adapter = adapter_for(&server);
        let failure = adapter
            .complete(&text_request("x"), &CancellationToken::new())
            .unwrap_err();
        assert_eq!(failure.kind, *expected_kind, "HTTP {status}");
        assert_eq!(failure.retryable, *expected_retryable, "HTTP {status}");
        assert_eq!(failure.status, Some(*status), "HTTP {status}");
        assert!(
            failure.detail.contains("boom"),
            "detail carries the envelope message"
        );
    }
}

// ---------------------------------------------------------------------------
// Capability gating and downgrades
// ---------------------------------------------------------------------------

#[test]
fn undeclared_capabilities_fail_before_sending() {
    let server = echo_server();
    // Nothing declared: image, tools and structured output are Unavailable.
    let adapter = adapter_for(&server);

    let mut image_request = text_request("look");
    image_request.messages[1].parts.push(ContentPart::Image(
        ProviderImage::try_new("image/png", TINY_PNG.to_vec()).unwrap(),
    ));
    let failure = adapter
        .complete(&image_request, &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Unsupported);

    let parameters = ResponseSchema::try_new(
        "p",
        vec![SchemaField::scalar("note", SchemaKind::String, false).unwrap()],
    )
    .unwrap();
    let mut tool_request = text_request("act");
    tool_request.tools = vec![ToolSchema::try_new("act_tool", "Act", parameters).unwrap()];
    let failure = adapter
        .complete(&tool_request, &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Unsupported);

    let mut structured_request = text_request("json");
    structured_request.response_schema = Some(
        ResponseSchema::try_new(
            "s",
            vec![SchemaField::scalar("ok", SchemaKind::Boolean, false).unwrap()],
        )
        .unwrap(),
    );
    let failure = adapter
        .complete(&structured_request, &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Unsupported);

    assert_eq!(
        server.request_count(),
        0,
        "gated requests never reach the network"
    );
}

#[test]
fn unsupported_response_downgrades_cached_capability() {
    let server = MockServer::start(|_| {
        MockReply::status(
            400,
            json!({"error": {"message": "this model does not support tool calls"}}).to_string(),
        )
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_tool_calls(true)).unwrap();
    assert_eq!(
        adapter.capabilities().tool_calls,
        CapabilityState::Configured
    );

    let parameters = ResponseSchema::try_new(
        "p",
        vec![SchemaField::scalar("note", SchemaKind::String, false).unwrap()],
    )
    .unwrap();
    let mut request = text_request("act");
    request.tools = vec![ToolSchema::try_new("act_tool", "Act", parameters).unwrap()];
    let failure = adapter
        .complete(&request, &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Unsupported);
    assert_eq!(failure.status, Some(400));

    // The cached capability is downgraded: later tool requests fail
    // locally without touching the network.
    assert_eq!(
        adapter.capabilities().tool_calls,
        CapabilityState::Unavailable
    );
    let requests_before = server.request_count();
    let failure = adapter
        .complete(&request, &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Unsupported);
    assert_eq!(
        server.request_count(),
        requests_before,
        "downgraded capability sends nothing"
    );
}

#[test]
fn evidence_about_an_unused_feature_does_not_downgrade() {
    let server = MockServer::start(|_| {
        MockReply::status(
            400,
            json!({"error": {"message": "image input is not supported here"}}).to_string(),
        )
    });
    // Only tools are declared; the request uses tools, not images.
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_tool_calls(true)).unwrap();

    let parameters = ResponseSchema::try_new(
        "p",
        vec![SchemaField::scalar("note", SchemaKind::String, false).unwrap()],
    )
    .unwrap();
    let mut request = text_request("act");
    request.tools = vec![ToolSchema::try_new("act_tool", "Act", parameters).unwrap()];
    let failure = adapter
        .complete(&request, &CancellationToken::new())
        .unwrap_err();
    // Image evidence, but the request never used images: plain HTTP failure.
    assert_eq!(failure.kind, ProviderFailureKind::Http);
    assert_eq!(
        adapter.capabilities().tool_calls,
        CapabilityState::Configured
    );
}

// ---------------------------------------------------------------------------
// Secret handling (A1 + requirement 2)
// ---------------------------------------------------------------------------

#[test]
fn api_key_is_sent_and_redacted_from_failures() {
    const KEY: &str = "sk-test-secret-42";
    let server = MockServer::start(|_| {
        MockReply::status(
            500,
            json!({"error": {"message": format!("bad token {KEY} echoed")}}).to_string(),
        )
    });
    let adapter =
        OpenAiCompatibleAdapter::new(config_for(&server).with_api_key(Some(Secret::new(KEY))))
            .unwrap();

    let failure = adapter
        .complete(&text_request("x"), &CancellationToken::new())
        .unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Server);
    assert!(
        !failure.detail.contains(KEY),
        "credential must not leak: {}",
        failure.detail
    );
    assert!(
        failure.detail.contains("[REDACTED]"),
        "leak is scrubbed: {}",
        failure.detail
    );

    // The key was sent as a Bearer token.
    assert_eq!(
        server.requests()[0].header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
}

#[test]
fn secret_debug_and_display_redact() {
    let secret = Secret::new("sk-super-secret");
    assert!(!format!("{secret:?}").contains("sk-super-secret"));
    assert!(!format!("{secret}").contains("sk-super-secret"));
    // Config debug output must not contain the key either.
    let config = ProviderConfig::new("http://127.0.0.1:1", "m")
        .unwrap()
        .with_api_key(Some(Secret::new("sk-super-secret")));
    assert!(!format!("{config:?}").contains("sk-super-secret"));
}

// ---------------------------------------------------------------------------
// Probes (requirement 4: verify capabilities explicitly)
// ---------------------------------------------------------------------------

/// Responder that emulates a fully capable endpoint: baseline text, image
/// acceptance, tool calls and schema-conformant structured output.
fn capable_server() -> MockServer {
    MockServer::start(|request| {
        let body: Value = serde_json::from_str(&request.body).unwrap();
        if body.get("tools").is_some() {
            return MockReply::json(json!({
                "model": "mock-model",
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "probe_call",
                            "type": "function",
                            "function": {"name": "report_color", "arguments": "{\"color\": \"red\"}"}
                        }]
                    },
                    "finish_reason": "tool_calls"
                }]
            }).to_string());
        }
        if body.get("response_format").is_some() {
            return MockReply::json(completion_json(r#"{"verdict": "pass"}"#));
        }
        MockReply::json(completion_json("ok"))
    })
}

fn outcome_for(
    report: &libremodeler_providers::provider::ProviderProbeReport,
    capability: ProviderCapabilityId,
) -> &CapabilityProbeOutcome {
    report
        .outcomes
        .iter()
        .find(|outcome| outcome.capability == capability)
        .unwrap_or_else(|| panic!("no probe outcome for {}", capability.label()))
}

#[test]
fn probe_verifies_all_declared_capabilities() {
    let server = capable_server();
    let adapter = OpenAiCompatibleAdapter::new(
        config_for(&server)
            .with_image_input(true)
            .with_tool_calls(true)
            .with_structured_output(true),
    )
    .unwrap();

    let report = adapter.probe().unwrap();
    assert_eq!(
        outcome_for(&report, ProviderCapabilityId::Baseline).state,
        CapabilityState::Verified
    );
    assert_eq!(
        outcome_for(&report, ProviderCapabilityId::Streaming).state,
        CapabilityState::Unavailable
    );
    assert_eq!(
        outcome_for(&report, ProviderCapabilityId::ImageInput).state,
        CapabilityState::Verified
    );
    assert_eq!(
        outcome_for(&report, ProviderCapabilityId::ToolCalls).state,
        CapabilityState::Verified
    );
    assert_eq!(
        outcome_for(&report, ProviderCapabilityId::StructuredOutput).state,
        CapabilityState::Verified
    );
    // The descriptor reflects the verified states.
    let caps = adapter.capabilities();
    assert_eq!(caps.image_input, CapabilityState::Verified);
    assert_eq!(caps.tool_calls, CapabilityState::Verified);
    assert_eq!(caps.structured_output, CapabilityState::Verified);
    assert_eq!(caps.streaming, CapabilityState::Unavailable);
}

#[test]
fn probe_marks_rejected_feature_unavailable() {
    let server = MockServer::start(|request| {
        let body: Value = serde_json::from_str(&request.body).unwrap();
        let has_image = body["messages"][0]["content"].is_array();
        if has_image {
            return MockReply::status(
                400,
                json!({"error": {"message": "this deployment does not support image input"}})
                    .to_string(),
            );
        }
        MockReply::json(completion_json("ok"))
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_image_input(true)).unwrap();

    let report = adapter.probe().unwrap();
    assert_eq!(
        outcome_for(&report, ProviderCapabilityId::ImageInput).state,
        CapabilityState::Unavailable
    );
    assert_eq!(
        adapter.capabilities().image_input,
        CapabilityState::Unavailable
    );
}

#[test]
fn probe_inconclusive_leaves_capability_configured() {
    let server = MockServer::start(|request| {
        let body: Value = serde_json::from_str(&request.body).unwrap();
        if body.get("tools").is_some() {
            return MockReply::status(429, json!({"error": {"message": "slow down"}}).to_string());
        }
        MockReply::json(completion_json("ok"))
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_tool_calls(true)).unwrap();

    let report = adapter.probe().unwrap();
    let outcome = outcome_for(&report, ProviderCapabilityId::ToolCalls);
    assert_eq!(outcome.state, CapabilityState::Configured);
    assert!(
        outcome.detail.contains("inconclusive"),
        "got: {}",
        outcome.detail
    );
    // Configured is not verified: the adapter still refuses nothing, but
    // the descriptor must not claim verification.
    assert_eq!(
        adapter.capabilities().tool_calls,
        CapabilityState::Configured
    );
}

#[test]
fn probe_tool_acceptance_without_calls_stays_configured() {
    // Endpoint accepts tool definitions but never calls them.
    let server = MockServer::start(|_| MockReply::json(completion_json("I cannot call tools")));
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_tool_calls(true)).unwrap();

    let report = adapter.probe().unwrap();
    let outcome = outcome_for(&report, ProviderCapabilityId::ToolCalls);
    assert_eq!(outcome.state, CapabilityState::Configured);
    assert!(
        outcome.detail.contains("no tool calls"),
        "got: {}",
        outcome.detail
    );
}

#[test]
fn probe_fails_when_baseline_fails() {
    let server = MockServer::start(|_| MockReply::status(500, r#"{"error": {"message": "down"}}"#));
    let adapter = adapter_for(&server);
    let failure: ProviderFailure = adapter.probe().unwrap_err();
    assert_eq!(failure.kind, ProviderFailureKind::Server);
}

#[test]
fn probe_reports_are_deterministic_for_same_endpoint() {
    // Two probes against the same capable endpoint produce identical
    // outcomes (no hidden state between runs).
    let server = capable_server();
    let adapter = OpenAiCompatibleAdapter::new(
        config_for(&server)
            .with_image_input(true)
            .with_tool_calls(true)
            .with_structured_output(true),
    )
    .unwrap();
    let first = adapter.probe().unwrap();
    let second = adapter.probe().unwrap();
    assert_eq!(first.outcomes, second.outcomes);
}
