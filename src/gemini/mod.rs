//! Google Gemini adapter for the OpenAI-compatible endpoint
//! (`https://generativelanguage.googleapis.com/v1beta/openai`).
//!
//! Gemini speaks Chat Completions but validates the payload strictly: any field
//! Google does not implement is a hard 400
//! `Invalid JSON payload received. Unknown name "store": Cannot find field.`
//! — and a JSON `null` still counts as "present", so the field has to be
//! **removed**, not nulled.
//!
//! Probed against `gemini-4-hydrogen` (2026-12-13). Rejected fields:
//! `store`, `seed`, `logprobs`, `top_logprobs`, `frequency_penalty`,
//! `presence_penalty`, `logit_bias`, `metadata`, `prediction`,
//! `web_search_options`, `best_of`, `suffix`, `echo`, plus the legacy
//! `functions` / `function_call` pair.
//! Accepted (leave untouched): `n`, `parallel_tool_calls`,
//! `tools`, `tool_choice`, `stream`, `stream_options`, `response_format`,
//! `service_tier`, `user`, `stop`, `modalities`, `reasoning_effort`,
//! `max_tokens` / `max_completion_tokens` (one of them, not both).
//!
//! `presence_penalty` used to be accepted and is now rejected, which is why this
//! list is verified by a field sweep instead of being trusted from memory.
//!
//! This module owns that knowledge so routes only declare `protocol:
//! gemini_chat`; no per-route field list is needed.

pub mod stream;
pub mod thought;

use serde_json::Value;

/// OpenAI request fields Google's endpoint rejects outright.
pub const UNSUPPORTED_FIELDS: &[&str] = &[
    "store",
    "seed",
    "logprobs",
    "top_logprobs",
    "frequency_penalty",
    "presence_penalty",
    "logit_bias",
    "metadata",
    "prediction",
    "web_search_options",
    "best_of",
    "suffix",
    "echo",
];

/// Remove Gemini-incompatible fields in place. Returns true when something changed.
pub fn normalize_request(value: &mut Value) -> bool {
    let Some(obj) = value.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    for field in UNSUPPORTED_FIELDS {
        if obj.remove(*field).is_some() {
            changed = true;
        }
    }
    // Legacy OpenAI function calling (`functions` / `function_call`) is rejected
    // outright. Translate it into `tools` / `tool_choice` so callers that still
    // use the pre-tools API keep working instead of silently losing tool access.
    if let Some(functions) = obj.remove("functions") {
        changed = true;
        if obj.get("tools").is_none()
            && let Some(list) = functions.as_array()
        {
            let tools: Vec<Value> = list
                .iter()
                .filter(|entry| entry.get("name").is_some())
                .map(|entry| {
                    serde_json::json!({"type": "function", "function": entry.clone()})
                })
                .collect();
            if !tools.is_empty() {
                obj.insert("tools".to_string(), Value::Array(tools));
            }
        }
    }
    if let Some(call) = obj.remove("function_call") {
        changed = true;
        if obj.get("tool_choice").is_none() {
            let choice = match &call {
                Value::String(mode) => Some(Value::String(mode.clone())),
                Value::Object(map) => map.get("name").map(|name| {
                    serde_json::json!({"type": "function", "function": {"name": name}})
                }),
                _ => None,
            };
            if let Some(choice) = choice {
                obj.insert("tool_choice".to_string(), choice);
            }
        }
    }
    // Gemini rejects `max_tokens` together with `max_completion_tokens`; keep the
    // OpenAI-preferred name when both are present.
    if obj.contains_key("max_tokens") && obj.contains_key("max_completion_tokens") {
        obj.remove("max_tokens");
        changed = true;
    }
    changed
}

/// Normalize a whole JSON request body. `None` when the body is not JSON or
/// nothing needed removing (the caller then forwards the original bytes).
pub fn normalize_body(body: &[u8]) -> Option<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(body).ok()?;
    if !normalize_request(&mut value) {
        return None;
    }
    serde_json::to_vec(&value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strips_every_rejected_field() {
        let mut body = json!({
            "model": "gemini-4-hydrogen",
            "messages": [],
            "store": false,
            "seed": 1,
            "logprobs": true,
            "top_logprobs": 1,
            "frequency_penalty": 0.0,
            "logit_bias": {},
            "metadata": {"a": "b"},
            "prediction": null,
            "web_search_options": {},
        });
        assert!(normalize_request(&mut body));
        let obj = body.as_object().unwrap();
        for field in UNSUPPORTED_FIELDS {
            assert!(!obj.contains_key(*field), "{field} should be removed");
        }
        assert_eq!(body["model"], json!("gemini-4-hydrogen"));
        assert_eq!(body["messages"], json!([]));
    }

    #[test]
    fn keeps_accepted_fields() {
        // `presence_penalty` used to be in this list; Google rejects it now, so it
        // moved to UNSUPPORTED_FIELDS. Verify the rest still pass through.
        let mut body = json!({
            "model": "m", "messages": [],
            "n": 1, "parallel_tool_calls": true,
            "tools": [], "tool_choice": "auto", "stream": true,
            "stream_options": {"include_usage": true}, "response_format": {"type": "text"},
            "service_tier": "auto", "user": "u", "stop": ["x"],
            "modalities": ["text"], "reasoning_effort": "low", "max_tokens": 8,
        });
        assert!(!normalize_request(&mut body));
        let obj = body.as_object().unwrap();
        for field in [
            "n",
            "parallel_tool_calls",
            "stream",
            "max_tokens",
        ] {
            assert!(obj.contains_key(field), "{field} must survive");
        }
    }

    #[test]
    fn strips_every_field_google_rejects() {
        let mut body = serde_json::json!({
            "messages": [],
            "store": false, "seed": 1, "logprobs": true, "top_logprobs": 2,
            "frequency_penalty": 0.1, "presence_penalty": 0.1,
            "logit_bias": {"1": 1}, "metadata": {"a": "b"},
            "prediction": {"type": "content"}, "web_search_options": {},
            "best_of": 1, "suffix": "x", "echo": false,
        });
        assert!(normalize_request(&mut body));
        for field in UNSUPPORTED_FIELDS {
            assert!(body.get(*field).is_none(), "{field} should be stripped");
        }
    }

    #[test]
    fn translates_legacy_functions_into_tools() {
        let mut body = serde_json::json!({
            "messages": [],
            "functions": [{"name": "get_weather", "parameters": {"type": "object"}}],
            "function_call": "auto",
        });
        assert!(normalize_request(&mut body));
        assert!(body.get("functions").is_none());
        assert!(body.get("function_call").is_none());
        assert_eq!(body["tools"][0]["type"], serde_json::json!("function"));
        assert_eq!(body["tools"][0]["function"]["name"], serde_json::json!("get_weather"));
        assert_eq!(body["tool_choice"], serde_json::json!("auto"));
    }

    #[test]
    fn keeps_existing_tools_when_legacy_functions_arrive() {
        let mut body = serde_json::json!({
            "messages": [],
            "tools": [{"type": "function", "function": {"name": "kept"}}],
            "functions": [{"name": "ignored"}],
        });
        assert!(normalize_request(&mut body));
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
        assert_eq!(body["tools"][0]["function"]["name"], serde_json::json!("kept"));
    }

    #[test]
    fn drops_max_tokens_when_max_completion_tokens_present() {
        let mut body = json!({"messages": [], "max_tokens": 8, "max_completion_tokens": 16});
        assert!(normalize_request(&mut body));
        assert!(body.get("max_tokens").is_none());
        assert_eq!(body["max_completion_tokens"], json!(16));
    }

    #[test]
    fn null_value_is_still_stripped() {
        let mut body = json!({"messages": [], "store": null, "prediction": null});
        assert!(normalize_request(&mut body));
        assert!(body.get("store").is_none());
        assert!(body.get("prediction").is_none());
    }

    #[test]
    fn non_json_body_is_left_alone() {
        assert!(normalize_body(b"not json").is_none());
        assert!(normalize_body(br#"{"model":"m","messages":[]}"#).is_none());
        assert!(normalize_body(br#"{"model":"m","store":false}"#).is_some());
    }
}
