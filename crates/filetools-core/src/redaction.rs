use serde_json::Value;
use std::collections::BTreeSet;

const REDACTED: &str = "<redacted>";

pub fn redact_args(args: &[String]) -> Vec<String> {
    args.iter()
        .map(|argument| {
            let lowercase = argument.to_ascii_lowercase();
            if lowercase.starts_with("-i=")
                || lowercase.starts_with("-k=")
                || lowercase.starts_with("-t=")
            {
                format!("{}{}", &argument[..3], REDACTED)
            } else {
                argument.clone()
            }
        })
        .collect()
}

pub fn redact_text(value: &str, secrets: impl IntoIterator<Item = String>) -> String {
    let mut secrets: Vec<_> = secrets
        .into_iter()
        .filter(|secret| !secret.is_empty())
        .collect();
    secrets.sort_unstable_by_key(|secret| std::cmp::Reverse(secret.len()));
    secrets.dedup();
    secrets
        .into_iter()
        .fold(value.to_string(), |current, secret| {
            current.replace(&secret, REDACTED)
        })
}

pub fn redact_json(value: &Value, secrets: &BTreeSet<String>) -> Value {
    match value {
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| redact_json(value, secrets))
                .collect(),
        ),
        Value::Object(values) => Value::Object(
            values
                .iter()
                .map(|(key, value)| {
                    if sensitive_key(key) {
                        (key.clone(), Value::String(REDACTED.into()))
                    } else {
                        (key.clone(), redact_json(value, secrets))
                    }
                })
                .collect(),
        ),
        Value::String(value) => Value::String(redact_text(value, secrets.iter().cloned())),
        value => value.clone(),
    }
}

pub(crate) fn first_sensitive_key(value: &Value) -> Option<&str> {
    match value {
        Value::Array(values) => values.iter().find_map(first_sensitive_key),
        Value::Object(values) => values.iter().find_map(|(key, value)| {
            sensitive_key(key)
                .then_some(key.as_str())
                .or_else(|| first_sensitive_key(value))
        }),
        _ => None,
    }
}

pub(crate) fn sensitive_key(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(|character| !matches!(character, '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect();
    normalized.contains("accesskey")
        || normalized.contains("secretkey")
        || normalized.contains("securitytoken")
        || normalized.contains("credential")
        || normalized == "ak"
        || normalized == "sk"
}
