use crate::{
    domain::{ConcurrencySnapshot, ImpactEstimate, PreflightCheck, TaskRequest},
    error::Result,
    operation::validate_task_request,
    transfer_capacity::TransferCapacityEstimate,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

const CONFIRMATION_DIGEST_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preflight {
    pub id: Uuid,
    pub normalized_request: TaskRequest,
    pub impact: ImpactEstimate,
    pub concurrency: ConcurrencySnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<TransferCapacityEstimate>,
    #[serde(default)]
    pub checks: Vec<PreflightCheck>,
    pub digest: String,
    pub confirmation_required: bool,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmationGrant {
    pub token: String,
    pub preflight_id: Uuid,
    pub digest: String,
    pub session_digest: String,
    pub expires_at: DateTime<Utc>,
}

pub fn confirmation_digest(
    session_digest: &str,
    request: &TaskRequest,
    impact: &ImpactEstimate,
) -> Result<String> {
    validate_task_request(request)?;
    let canonical = canonicalize_json(serde_json::json!({
        "version": CONFIRMATION_DIGEST_VERSION,
        "session_digest": session_digest,
        "operation": request.operation,
        "request": request,
        "impact": impact,
    }));
    let body = serde_json::to_vec(&canonical)?;
    Ok(hex_encode(Sha256::digest(body)))
}

fn canonicalize_json(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(canonicalize_json).collect()),
        Value::Object(values) => {
            let mut entries: Vec<_> = values.into_iter().collect();
            entries.sort_unstable_by(|left, right| left.0.cmp(&right.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, canonicalize_json(value)))
                    .collect(),
            )
        }
        value => value,
    }
}

fn hex_encode(bytes: impl AsRef<[u8]>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}
