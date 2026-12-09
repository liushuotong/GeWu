//! Shared credential redaction before model, persistence and UI result sinks.
use serde_json::{Map, Value};
use std::sync::{OnceLock, RwLock};

const REDACTED: &str = "[redacted]";

fn secrets() -> &'static RwLock<Vec<String>> {
    static SECRETS: OnceLock<RwLock<Vec<String>>> = OnceLock::new();
    SECRETS.get_or_init(|| RwLock::new(Vec::new()))
}

pub fn register_secret(value: impl Into<String>) {
    let value = value.into();
    // Shorter matches corrupt ordinary text; sensitive JSON fields still redact.
    if value.len() < 4 || value == REDACTED {
        return;
    }
    let mut secrets = secrets().write().unwrap_or_else(|e| e.into_inner());
    if !secrets.contains(&value) {
        secrets.push(value);
        secrets.sort_by_key(|known| std::cmp::Reverse(known.len()));
    }
}

pub fn redact_text(text: &str) -> String {
    let secrets = secrets().read().unwrap_or_else(|e| e.into_inner());
    let mut output = text.to_string();
    for secret in secrets.iter() {
        output = output.replace(secret, REDACTED);
    }
    output
}

/// Stable public prefix: retain partial credentials and UTF-8 at the boundary.
pub fn redact_stream_prefix(bytes: &[u8], complete: bool) -> String {
    let values = secrets().read().unwrap_or_else(|e| e.into_inner());
    let mut result = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    'stream: while !rest.is_empty() {
        let mut matched = false;
        for secret in values.iter().map(|value| value.as_bytes()) {
            if rest.starts_with(secret) {
                result.extend_from_slice(REDACTED.as_bytes());
                rest = &rest[secret.len()..];
                matched = true;
                break;
            }
            if !complete && secret.starts_with(rest) {
                break 'stream;
            }
        }
        if !matched {
            result.push(rest[0]);
            rest = &rest[1..];
        }
    }
    let len = if complete {
        result.len()
    } else {
        result
            .utf8_chunks()
            .map(|chunk| {
                let invalid = chunk.invalid();
                let incomplete = !invalid.is_empty()
                    && std::str::from_utf8(invalid)
                        .unwrap_err()
                        .error_len()
                        .is_none();
                chunk.valid().len() + if incomplete { 0 } else { invalid.len() }
            })
            .sum()
    };
    String::from_utf8_lossy(&result[..len]).into_owned()
}

pub fn redact_value(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact_text(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_value).collect()),
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| {
                    let value = if sensitive_key(&key) {
                        Value::String(REDACTED.into())
                    } else {
                        redact_value(value)
                    };
                    (key, value)
                })
                .collect::<Map<_, _>>(),
        ),
        other => other,
    }
}

fn sensitive_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    matches!(
        key.as_str(),
        "api_key" | "apikey" | "authorization" | "password" | "secret" | "token"
    ) || ["_api_key", "_token", "_secret", "_password"]
        .iter()
        .any(|suffix| key.ends_with(suffix))
}

/// Preserve unchanged formatting and opaque media bytes, but scrub envelope text.
pub fn redact_output(text: &str) -> String {
    let Ok(value @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str::<Value>(text)
    else {
        return redact_text(text);
    };
    let redacted = redact_payload(value.clone());
    if redacted == value {
        return text.to_string();
    }
    serde_json::to_string(&redacted).unwrap_or_else(|_| redact_text(text))
}

fn redact_payload(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(redact_payload).collect()),
        Value::Object(object) => {
            let media = object.get("type").and_then(Value::as_str) == Some("media");
            Value::Object(
                object
                    .into_iter()
                    .map(|(key, value)| {
                        let value = if sensitive_key(&key) {
                            Value::String(REDACTED.into())
                        } else if media && key == "data" {
                            value
                        } else {
                            redact_payload(value)
                        };
                        (key, value)
                    })
                    .collect(),
            )
        }
        Value::String(text) => Value::String(redact_text(&text)),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn registered_values_and_nested_sensitive_fields_are_scrubbed() {
        register_secret("canary-redaction-secret");
        assert_eq!(redact_text("x canary-redaction-secret y"), "x [redacted] y");
        let value = redact_value(
            json!({"items":[{"API_KEY":"x","access_token":"y","note":"canary-redaction-secret","keep":7}]}),
        );
        assert_eq!(
            value,
            json!({"items":[{"API_KEY":"[redacted]","access_token":"[redacted]","note":"[redacted]","keep":7}]})
        );
        let ordinary = r#"{"count": 12, "ratio": 0.25}"#;
        assert_eq!(redact_output(ordinary), ordinary);
    }

    #[test]
    fn short_values_do_not_corrupt_text_but_four_byte_values_are_registered() {
        register_secret("abc");
        assert_eq!(redact_text("abc and abc"), "abc and abc");
        register_secret("q7Z9");
        assert_eq!(redact_text("x q7Z9 y"), "x [redacted] y");
    }

    #[test]
    fn media_bytes_stay_verbatim_while_siblings_are_scrubbed() {
        let bytes = "Y2FuYXJ5LW1lZGlhLXNlY3JldA==";
        register_secret(bytes);
        let redacted: Value = serde_json::from_str(&redact_output(
            &json!({"type":"media","data":bytes,"message":bytes,"password":"x"}).to_string(),
        ))
        .unwrap();
        assert_eq!(redacted["data"], bytes);
        assert_eq!(redacted["message"], REDACTED);
        assert_eq!(redacted["password"], REDACTED);
    }
}
