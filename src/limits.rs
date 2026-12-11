//! Apply a route's advertised output-token ceiling to the request body.
//!
//! Callers should not have to know each model's ceiling — 128k for Claude, 64k for
//! a 26B model, 256k for the large Gemini routes. The route metadata already holds
//! it (`max_output_tokens` + `context_tokens`), so the router fills it in when the
//! request omits it and clamps it when the request asks for more than the model can
//! serve. Without this a client that forgets `max_tokens` silently inherits the
//! provider default (often a few thousand tokens) and a thinking model spends the
//! whole budget on reasoning, returning an empty message.

use serde_json::Value;

use crate::contract::ProviderProtocol;

/// Output-limit fields understood by the chat protocols BrighTO forwards.
const OUTPUT_LIMIT_KEYS: [&str; 2] = ["max_tokens", "max_completion_tokens"];

/// Protocols whose request body carries an output-token limit.
pub fn protocol_has_output_limit(protocol: ProviderProtocol) -> bool {
    matches!(
        protocol,
        ProviderProtocol::OpenAiChat
            | ProviderProtocol::GeminiChat
            | ProviderProtocol::AnthropicMessages
    )
}

/// Fill in or clamp the output-token limit of a chat request body.
///
/// * neither field present → insert `max_tokens = ceiling`
/// * a field present and above the ceiling → clamp it
/// * a field present and within the ceiling → left untouched, the caller decides
///
/// `ceiling` is the route's `max_output_tokens`, reduced by its context window:
/// a model cannot emit more tokens than it can attend to.
///
/// Returns `true` when the body changed.
pub fn apply_output_limit(
    value: &mut Value,
    max_output: i64,
    context: Option<i64>,
    protocol: ProviderProtocol,
) -> bool {
    if !protocol_has_output_limit(protocol) {
        return false;
    }
    let ceiling = context.map_or(max_output, |context| max_output.min(context));
    if ceiling <= 0 {
        return false;
    }
    let Some(obj) = value.as_object_mut() else {
        return false;
    };

    let present: Vec<&str> = OUTPUT_LIMIT_KEYS
        .iter()
        .copied()
        .filter(|key| obj.contains_key(*key))
        .collect();

    if present.is_empty() {
        obj.insert("max_tokens".to_string(), Value::from(ceiling));
        return true;
    }

    let mut changed = false;
    for key in present {
        // Leave malformed values to the provider, which reports them precisely.
        let Some(current) = obj.get(key).and_then(Value::as_i64) else {
            continue;
        };
        if current > ceiling {
            obj.insert(key.to_string(), Value::from(ceiling));
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fills_the_limit_when_the_client_omits_it() {
        let mut body = json!({"model": "m", "messages": []});
        assert!(apply_output_limit(
            &mut body,
            65_536,
            Some(262_144),
            ProviderProtocol::OpenAiChat
        ));
        assert_eq!(body["max_tokens"], json!(65_536));
    }

    #[test]
    fn fills_for_anthropic_and_gemini_too() {
        for protocol in [
            ProviderProtocol::AnthropicMessages,
            ProviderProtocol::GeminiChat,
        ] {
            let mut body = json!({"messages": []});
            assert!(apply_output_limit(&mut body, 128_000, None, protocol));
            assert_eq!(body["max_tokens"], json!(128_000));
        }
    }

    #[test]
    fn clamps_a_request_above_the_ceiling() {
        let mut body = json!({"max_tokens": 999_999});
        assert!(apply_output_limit(
            &mut body,
            128_000,
            None,
            ProviderProtocol::OpenAiChat
        ));
        assert_eq!(body["max_tokens"], json!(128_000));
    }

    #[test]
    fn keeps_a_request_below_the_ceiling() {
        let mut body = json!({"max_tokens": 64});
        assert!(!apply_output_limit(
            &mut body,
            128_000,
            None,
            ProviderProtocol::OpenAiChat
        ));
        assert_eq!(body["max_tokens"], json!(64));
    }

    #[test]
    fn honours_max_completion_tokens_as_well() {
        let mut body = json!({"max_completion_tokens": 300_000});
        assert!(apply_output_limit(
            &mut body,
            131_072,
            None,
            ProviderProtocol::OpenAiChat
        ));
        assert_eq!(body["max_completion_tokens"], json!(131_072));
        assert!(body.get("max_tokens").is_none());
    }

    #[test]
    fn output_never_exceeds_the_context_window() {
        let mut body = json!({"messages": []});
        assert!(apply_output_limit(
            &mut body,
            262_144,
            Some(131_072),
            ProviderProtocol::OpenAiChat
        ));
        assert_eq!(body["max_tokens"], json!(131_072));
    }

    #[test]
    fn leaves_non_chat_protocols_alone() {
        let mut body = json!({"input": "text"});
        for protocol in [
            ProviderProtocol::OpenAiEmbeddings,
            ProviderProtocol::OpenAiRerank,
            ProviderProtocol::SystemOne,
        ] {
            assert!(!apply_output_limit(&mut body, 4_096, None, protocol));
        }
        assert!(body.get("max_tokens").is_none());
    }
}
