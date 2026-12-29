//! OpenAI-compatible chat-completions wire format (LM-011).
//!
//! This module owns the provider-specific wire translation: normalized
//! [`ProviderRequest`]/[`ProviderResponse`] values in, OpenAI-shaped JSON
//! out (DESIGN.md 5.2: "Provider-specific wire formats … in adapters").
//! Parsing is fail-closed: anything that does not match the expected shape
//! becomes a structured [`ProviderFailure`], never a panic or a silently
//! wrong value. Tool-call arguments and structured content are validated
//! against the local schemas by the caller (the adapter), because model
//! output is untrusted (DESIGN.md 13.1).

use base64::{Engine as _, engine::general_purpose::STANDARD};
use libremodeler_core::provider::{
    ContentPart, FinishReason, ProviderFailure, ProviderImage, ProviderRequest, ProviderResponse,
    ProviderRole, ProviderToolCall, ProviderUsage, ResponseSchema, SchemaField, SchemaKind,
    ToolSchema,
};
use serde_json::{Map, Value, json};

/// Builds the chat-completions request body for a normalized request.
///
/// Image parts become `data:` URLs (no remote fetching — local transport
/// scope). Tools and `response_format` are only emitted when the request
/// carries them; the adapter has already gated them against verified
/// capabilities.
pub(crate) fn build_request(config_model: &str, request: &ProviderRequest) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), json!(config_model));
    body.insert("messages".into(), build_messages(&request.messages));
    if let Some(max_tokens) = request.limits.max_output_tokens {
        body.insert("max_tokens".into(), json!(max_tokens));
    }
    if let Some(temperature) = request.limits.temperature {
        body.insert("temperature".into(), json!(temperature));
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request.tools.iter().map(build_tool).collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(schema) = &request.response_schema {
        body.insert(
            "response_format".into(),
            json!({
                "type": "json_schema",
                "json_schema": {
                    "name": schema.name,
                    "strict": true,
                    "schema": schema_to_json_schema(schema),
                },
            }),
        );
    }
    body.insert("stream".into(), json!(false));
    Value::Object(body)
}

fn build_messages(messages: &[libremodeler_core::provider::ProviderMessage]) -> Value {
    let wire: Vec<Value> = messages.iter().map(build_message).collect();
    Value::Array(wire)
}

fn build_message(message: &libremodeler_core::provider::ProviderMessage) -> Value {
    let role = match message.role {
        ProviderRole::System => "system",
        ProviderRole::User => "user",
        ProviderRole::Assistant => "assistant",
        ProviderRole::Tool => "tool",
    };
    let mut wire = Map::new();
    wire.insert("role".into(), json!(role));

    // Tool-result messages reference the tool call they answer.
    if let Some(tool_call_id) = &message.tool_call_id {
        wire.insert("tool_call_id".into(), json!(tool_call_id));
    }

    // Text-only messages use the compact string form; anything with an
    // image uses the structured parts array.
    let has_image = message
        .parts
        .iter()
        .any(|part| matches!(part, ContentPart::Image(_)));
    if !has_image {
        let text: String = message
            .parts
            .iter()
            .map(|part| match part {
                ContentPart::Text(text) => text.as_str(),
                ContentPart::Image(_) => "",
            })
            .collect::<Vec<_>>()
            .join("\n");
        wire.insert("content".into(), json!(text));
    } else {
        let parts: Vec<Value> = message
            .parts
            .iter()
            .map(|part| match part {
                ContentPart::Text(text) => json!({"type": "text", "text": text}),
                ContentPart::Image(image) => json!({
                    "type": "image_url",
                    "image_url": {"url": data_url(image)},
                }),
            })
            .collect();
        wire.insert("content".into(), Value::Array(parts));
    }
    Value::Object(wire)
}

fn build_tool(tool: &ToolSchema) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.name,
            "description": tool.description,
            "parameters": schema_to_json_schema(&tool.parameters),
        },
    })
}

/// Encodes an image payload as a `data:` URL.
fn data_url(image: &ProviderImage) -> String {
    format!(
        "data:{};base64,{}",
        image.media_type,
        STANDARD.encode(&image.data)
    )
}

/// Converts a local [`ResponseSchema`] into a JSON Schema object
/// (strict: `additionalProperties: false` everywhere).
pub(crate) fn schema_to_json_schema(schema: &ResponseSchema) -> Value {
    let (properties, required) = fields_to_json_schema_object(&schema.fields);
    let mut root = Map::new();
    root.insert("type".into(), json!("object"));
    root.insert("properties".into(), Value::Object(properties));
    if !required.is_empty() {
        root.insert("required".into(), Value::Array(required));
    }
    root.insert("additionalProperties".into(), json!(false));
    Value::Object(root)
}

/// Builds the `properties` map and `required` list for a set of fields.
fn fields_to_json_schema_object(fields: &[SchemaField]) -> (Map<String, Value>, Vec<Value>) {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for field in fields {
        properties.insert(field.name.clone(), field_to_json_schema(field));
        if field.required {
            required.push(json!(field.name));
        }
    }
    (properties, required)
}

fn field_to_json_schema(field: &SchemaField) -> Value {
    let mut schema = Map::new();
    let type_name = match field.kind {
        SchemaKind::Boolean => "boolean",
        SchemaKind::Integer => "integer",
        SchemaKind::Number => "number",
        SchemaKind::String => "string",
        SchemaKind::Array => "array",
        SchemaKind::Object => "object",
    };
    schema.insert("type".into(), json!(type_name));
    if !field.description.is_empty() {
        schema.insert("description".into(), json!(field.description));
    }
    if !field.enum_values.is_empty() {
        schema.insert(
            "enum".into(),
            Value::Array(
                field
                    .enum_values
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    if let Some(minimum) = field.minimum {
        schema.insert("minimum".into(), json!(minimum));
    }
    if let Some(maximum) = field.maximum {
        schema.insert("maximum".into(), json!(maximum));
    }
    match field.kind {
        SchemaKind::Array => {
            if let Some(item) = &field.items {
                schema.insert("items".into(), field_to_json_schema(item));
            }
        }
        SchemaKind::Object => {
            if let Some(members) = &field.fields {
                let (properties, required) = fields_to_json_schema_object(members);
                schema.insert("properties".into(), Value::Object(properties));
                if !required.is_empty() {
                    schema.insert("required".into(), Value::Array(required));
                }
                schema.insert("additionalProperties".into(), json!(false));
            }
        }
        _ => {}
    }
    Value::Object(schema)
}

/// Parses a chat-completions response body into a normalized response.
///
/// `request` provides the offered tool schemas: tool-call names and
/// arguments are checked against them here (unknown tool → malformed;
/// argument schema violation → the caller maps it, this function returns
/// the parsed call with raw arguments and the caller validates).
pub(crate) fn parse_completion(
    body: &Value,
    request: &ProviderRequest,
) -> Result<ProviderResponse, ProviderFailure> {
    let choices = body
        .get("choices")
        .and_then(Value::as_array)
        .filter(|choices| !choices.is_empty())
        .ok_or_else(|| ProviderFailure::malformed("response has no choices"))?;
    let choice = &choices[0];

    let message = choice
        .get("message")
        .and_then(Value::as_object)
        .ok_or_else(|| ProviderFailure::malformed("choice has no message object"))?;

    let text = parse_content(message.get("content"))?;

    let tool_calls = parse_tool_calls(message.get("tool_calls"), request)?;

    let finish_reason = parse_finish_reason(choice.get("finish_reason"));

    let usage = body.get("usage").and_then(parse_usage);

    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
        .map(str::to_owned);

    Ok(ProviderResponse {
        text,
        tool_calls,
        finish_reason,
        usage,
        model,
    })
}

/// Parses `message.content`: a string, `null`, or an array of typed parts.
fn parse_content(content: Option<&Value>) -> Result<Option<String>, ProviderFailure> {
    match content {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(Value::Array(parts)) => {
            let mut text = String::new();
            for part in parts {
                let is_text = part.get("type").and_then(Value::as_str) == Some("text");
                if is_text && let Some(part_text) = part.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(part_text);
                }
            }
            Ok(if text.is_empty() { None } else { Some(text) })
        }
        Some(other) => Err(ProviderFailure::malformed(format!(
            "message.content has unsupported type {}",
            value_kind_label(other)
        ))),
    }
}

/// Parses `message.tool_calls`, checking names against the offered tools.
fn parse_tool_calls(
    tool_calls: Option<&Value>,
    request: &ProviderRequest,
) -> Result<Vec<ProviderToolCall>, ProviderFailure> {
    let Some(Value::Array(calls)) = tool_calls else {
        return Ok(Vec::new());
    };
    if calls.is_empty() {
        return Ok(Vec::new());
    }
    if request.tools.is_empty() {
        return Err(ProviderFailure::malformed(
            "endpoint returned tool calls but the request offered no tools",
        ));
    }
    let mut parsed = Vec::with_capacity(calls.len());
    for (index, call) in calls.iter().enumerate() {
        let function = call
            .get("function")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ProviderFailure::malformed(format!("tool_calls[{index}] has no function object"))
            })?;
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                ProviderFailure::malformed(format!("tool_calls[{index}] has no function name"))
            })?;
        let tool = request
            .tools
            .iter()
            .find(|tool| tool.name == name)
            .ok_or_else(|| {
                ProviderFailure::malformed(format!("endpoint called unknown tool '{name}'"))
            })?;

        // Arguments arrive as a JSON string on the wire; some local
        // endpoints embed the object directly — accept both.
        let arguments = match function.get("arguments") {
            Some(Value::String(raw)) => serde_json::from_str(raw).map_err(|error| {
                ProviderFailure::malformed(format!(
                    "tool_calls[{index}] arguments are not valid JSON: {error}"
                ))
            })?,
            Some(Value::Object(object)) => Value::Object(object.clone()),
            Some(other) => {
                return Err(ProviderFailure::malformed(format!(
                    "tool_calls[{index}] arguments have unsupported type {}",
                    value_kind_label(other)
                )));
            }
            None => Value::Object(Map::new()),
        };

        let id = call
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();

        // Validate arguments against the offered tool schema locally,
        // regardless of anything the endpoint claims (DESIGN.md 5.2).
        tool.parameters
            .validate_value(&arguments)
            .map_err(|error| {
                ProviderFailure::schema_mismatch(format!(
                    "tool '{name}' arguments failed local schema validation: {error}"
                ))
            })?;

        parsed.push(ProviderToolCall {
            id,
            name: name.to_owned(),
            arguments,
        });
    }
    Ok(parsed)
}

fn parse_finish_reason(value: Option<&Value>) -> FinishReason {
    match value.and_then(Value::as_str) {
        Some("stop") => FinishReason::Stop,
        Some("length") => FinishReason::Length,
        Some("tool_calls") => FinishReason::ToolCalls,
        Some("content_filter") => FinishReason::ContentFilter,
        Some(other) => FinishReason::Other(other.to_owned()),
        None => FinishReason::Other("unspecified".to_owned()),
    }
}

/// Parses the optional `usage` object; non-numeric or missing entries are
/// ignored (usage is telemetry, not correctness-critical).
fn parse_usage(value: &Value) -> Option<ProviderUsage> {
    let object = value.as_object()?;
    let tokens = |key: &str| object.get(key).and_then(Value::as_u64);
    Some(ProviderUsage {
        prompt_tokens: tokens("prompt_tokens"),
        completion_tokens: tokens("completion_tokens"),
        total_tokens: tokens("total_tokens"),
    })
}

/// Extracts a human-readable detail from an error response body.
///
/// Understands the OpenAI error envelope (`{"error": {"message": …}}`),
/// the common `{"detail": …}` / `{"message": …}` shapes, and falls back to
/// the truncated raw body. The result is *not* redacted yet — the adapter
/// applies redaction before embedding it in a failure.
pub(crate) fn parse_error_detail(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if let Some(message) = value
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
        {
            return message.to_owned();
        }
        if let Some(message) = value.get("error").and_then(Value::as_str) {
            return message.to_owned();
        }
        for key in ["detail", "message"] {
            if let Some(text) = value.get(key).and_then(Value::as_str) {
                return text.to_owned();
            }
        }
    }
    body.to_owned()
}

/// Labels a JSON value's kind for failure messages.
fn value_kind_label(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libremodeler_core::provider::{GenerationLimits, ProviderFailureKind, ProviderMessage};

    fn text_request() -> ProviderRequest {
        ProviderRequest::try_new(
            vec![
                ProviderMessage::try_new(
                    ProviderRole::User,
                    vec![ContentPart::Text("hello".into())],
                )
                .unwrap(),
            ],
            GenerationLimits::try_new(Some(64), Some(0.5)).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn request_body_text_only() {
        let body = build_request("test-model", &text_request());
        assert_eq!(body["model"], json!("test-model"));
        assert_eq!(body["messages"][0]["role"], json!("user"));
        assert_eq!(body["messages"][0]["content"], json!("hello"));
        assert_eq!(body["max_tokens"], json!(64));
        assert_eq!(body["temperature"], json!(0.5));
        assert_eq!(body["stream"], json!(false));
        assert!(body.get("tools").is_none());
        assert!(body.get("response_format").is_none());
    }

    #[test]
    fn request_body_image_part_is_data_url() {
        let image = ProviderImage::try_new("image/png", vec![0x89, b'P', b'N', b'G']).unwrap();
        let mut request = text_request();
        request.messages[0].parts.push(ContentPart::Image(image));
        let body = build_request("m", &request);
        let url = body["messages"][0]["content"][1]["image_url"]["url"]
            .as_str()
            .unwrap();
        assert!(url.starts_with("data:image/png;base64,"));
        let decoded = STANDARD
            .decode(url.trim_start_matches("data:image/png;base64,"))
            .unwrap();
        assert_eq!(decoded, vec![0x89, b'P', b'N', b'G']);
        assert_eq!(body["messages"][0]["content"][0]["type"], json!("text"));
    }

    #[test]
    fn request_body_tools_and_response_format() {
        let params = ResponseSchema::try_new(
            "params",
            vec![
                SchemaField::scalar("size", SchemaKind::Integer, true)
                    .unwrap()
                    .with_description("cube edge in units")
                    .with_bounds(Some(1.0), Some(10.0)),
            ],
        )
        .unwrap();
        let mut request = text_request();
        request.tools = vec![ToolSchema::try_new("create_cube", "Create a cube", params).unwrap()];
        request.response_schema = Some(
            ResponseSchema::try_new(
                "answer",
                vec![
                    SchemaField::scalar("verdict", SchemaKind::String, true)
                        .unwrap()
                        .with_enum(vec!["pass".into(), "fail".into()]),
                ],
            )
            .unwrap(),
        );

        let body = build_request("m", &request);
        assert_eq!(body["tools"][0]["type"], json!("function"));
        assert_eq!(body["tools"][0]["function"]["name"], json!("create_cube"));
        let params_schema = &body["tools"][0]["function"]["parameters"];
        assert_eq!(params_schema["type"], json!("object"));
        assert_eq!(
            params_schema["properties"]["size"]["type"],
            json!("integer")
        );
        assert_eq!(params_schema["properties"]["size"]["minimum"], json!(1.0));
        assert_eq!(params_schema["properties"]["size"]["maximum"], json!(10.0));
        assert_eq!(params_schema["required"], json!(["size"]));
        assert_eq!(params_schema["additionalProperties"], json!(false));

        assert_eq!(
            body["response_format"]["type"],
            json!("json_schema"),
            "structured output must be requested via response_format"
        );
        assert_eq!(
            body["response_format"]["json_schema"]["name"],
            json!("answer")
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

    #[test]
    fn tool_result_message_carries_call_id() {
        let mut request = text_request();
        request.messages.push(
            ProviderMessage::tool_result("call_9", vec![ContentPart::Text("done".into())]).unwrap(),
        );
        let body = build_request("m", &request);
        assert_eq!(body["messages"][1]["role"], json!("tool"));
        assert_eq!(body["messages"][1]["tool_call_id"], json!("call_9"));
    }

    fn completion_body(content: Value) -> Value {
        json!({
            "id": "chatcmpl-1",
            "model": "test-model",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
        })
    }

    #[test]
    fn parses_text_response() {
        let response = parse_completion(&completion_body(json!("hi")), &text_request()).unwrap();
        assert_eq!(response.text.as_deref(), Some("hi"));
        assert_eq!(response.finish_reason, FinishReason::Stop);
        assert_eq!(response.usage.unwrap().total_tokens, Some(15));
        assert_eq!(response.model.as_deref(), Some("test-model"));
        assert!(!response.has_tool_calls());
    }

    #[test]
    fn parses_null_and_parts_content() {
        let response = parse_completion(&completion_body(Value::Null), &text_request()).unwrap();
        assert_eq!(response.text, None);

        let parts = json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]);
        let response = parse_completion(&completion_body(parts), &text_request()).unwrap();
        assert_eq!(response.text.as_deref(), Some("a\nb"));
    }

    #[test]
    fn rejects_wrong_content_type() {
        let failure = parse_completion(&completion_body(json!(42)), &text_request()).unwrap_err();
        assert_eq!(failure.kind, ProviderFailureKind::Malformed);
        assert!(failure.detail.contains("unsupported type"));
    }

    #[test]
    fn rejects_missing_choices() {
        let failure = parse_completion(&json!({}), &text_request()).unwrap_err();
        assert_eq!(failure.kind, ProviderFailureKind::Malformed);
        let failure = parse_completion(&json!({"choices": []}), &text_request()).unwrap_err();
        assert_eq!(failure.kind, ProviderFailureKind::Malformed);
    }

    #[test]
    fn finish_reason_mapping() {
        let mut body = completion_body(json!("x"));
        body["choices"][0]["finish_reason"] = json!("length");
        assert_eq!(
            parse_completion(&body, &text_request())
                .unwrap()
                .finish_reason,
            FinishReason::Length
        );
        body["choices"][0]["finish_reason"] = json!("content_filter");
        assert_eq!(
            parse_completion(&body, &text_request())
                .unwrap()
                .finish_reason,
            FinishReason::ContentFilter
        );
        body["choices"][0]["finish_reason"] = json!("exotic");
        assert_eq!(
            parse_completion(&body, &text_request())
                .unwrap()
                .finish_reason,
            FinishReason::Other("exotic".into())
        );
        body["choices"][0]
            .as_object_mut()
            .unwrap()
            .remove("finish_reason");
        assert_eq!(
            parse_completion(&body, &text_request())
                .unwrap()
                .finish_reason,
            FinishReason::Other("unspecified".into())
        );
    }

    #[test]
    fn tool_call_round_trip() {
        let params = ResponseSchema::try_new(
            "params",
            vec![SchemaField::scalar("color", SchemaKind::String, true).unwrap()],
        )
        .unwrap();
        let mut request = text_request();
        request.tools =
            vec![ToolSchema::try_new("report_color", "Report a color", params).unwrap()];

        let body = json!({
            "choices": [{"message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "report_color", "arguments": "{\"color\": \"red\"}"}
                }]
            }, "finish_reason": "tool_calls"}]
        });
        let response = parse_completion(&body, &request).unwrap();
        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].name, "report_color");
        assert_eq!(response.tool_calls[0].arguments, json!({"color": "red"}));
        assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    }

    #[test]
    fn tool_call_unknown_tool_is_malformed() {
        let params = ResponseSchema::try_new(
            "params",
            vec![SchemaField::scalar("color", SchemaKind::String, true).unwrap()],
        )
        .unwrap();
        let mut request = text_request();
        request.tools =
            vec![ToolSchema::try_new("report_color", "Report a color", params).unwrap()];

        let body = json!({
            "choices": [{"message": {"tool_calls": [{
                "function": {"name": "delete_everything", "arguments": "{}"}
            }]}}]
        });
        let failure = parse_completion(&body, &request).unwrap_err();
        assert_eq!(failure.kind, ProviderFailureKind::Malformed);
        assert!(failure.detail.contains("unknown tool"));
    }

    #[test]
    fn tool_call_schema_violation_is_schema_mismatch() {
        let params = ResponseSchema::try_new(
            "params",
            vec![SchemaField::scalar("color", SchemaKind::String, true).unwrap()],
        )
        .unwrap();
        let mut request = text_request();
        request.tools =
            vec![ToolSchema::try_new("report_color", "Report a color", params).unwrap()];

        let body = json!({
            "choices": [{"message": {"tool_calls": [{
                "function": {"name": "report_color", "arguments": "{\"color\": 42}"}
            }]}}]
        });
        let failure = parse_completion(&body, &request).unwrap_err();
        assert_eq!(failure.kind, ProviderFailureKind::SchemaMismatch);
        assert!(failure.detail.contains("report_color"));
    }

    #[test]
    fn tool_call_without_offered_tools_is_malformed() {
        let body = json!({
            "choices": [{"message": {"tool_calls": [{
                "function": {"name": "x", "arguments": "{}"}
            }]}}]
        });
        let failure = parse_completion(&body, &text_request()).unwrap_err();
        assert_eq!(failure.kind, ProviderFailureKind::Malformed);
    }

    #[test]
    fn tool_call_invalid_arguments_json_is_malformed() {
        let params = ResponseSchema::try_new(
            "params",
            vec![SchemaField::scalar("color", SchemaKind::String, true).unwrap()],
        )
        .unwrap();
        let mut request = text_request();
        request.tools =
            vec![ToolSchema::try_new("report_color", "Report a color", params).unwrap()];

        let body = json!({
            "choices": [{"message": {"tool_calls": [{
                "function": {"name": "report_color", "arguments": "{not json"}
            }]}}]
        });
        let failure = parse_completion(&body, &request).unwrap_err();
        assert_eq!(failure.kind, ProviderFailureKind::Malformed);
    }

    #[test]
    fn usage_is_lenient() {
        let mut body = completion_body(json!("x"));
        body["usage"] = json!({"prompt_tokens": "many", "total_tokens": 15});
        let response = parse_completion(&body, &text_request()).unwrap();
        let usage = response.usage.unwrap();
        assert_eq!(usage.prompt_tokens, None);
        assert_eq!(usage.total_tokens, Some(15));
    }

    #[test]
    fn error_detail_extraction() {
        assert_eq!(
            parse_error_detail(r#"{"error": {"message": "boom", "type": "invalid_request"}}"#),
            "boom"
        );
        assert_eq!(parse_error_detail(r#"{"error": "plain"}"#), "plain");
        assert_eq!(parse_error_detail(r#"{"detail": "nope"}"#), "nope");
        assert_eq!(parse_error_detail(r#"{"message": "msg"}"#), "msg");
        assert_eq!(parse_error_detail("not json at all"), "not json at all");
    }
}
