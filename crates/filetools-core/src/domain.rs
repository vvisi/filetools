use crate::{
    aws_s3::{AwsS3AddressingStyle, AwsTlsConfig},
    error::{FileToolsError, Result},
    paths::StorageLocation,
    redaction::first_sensitive_key,
    statistics::Statistics,
};
use chrono::{DateTime, Utc};
use serde::{de::Error as _, Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;

pub const DOMAIN_SCHEMA_VERSION: i64 = 1;
/// Maximum number of top-level descriptors in a batch request.
///
/// This bounds the request envelope only; a recursive descriptor is never
/// expanded here and therefore may represent an unbounded provider prefix.
pub const MAX_TASK_BATCH_ITEMS: usize = 4096;
/// Maximum serialized size of a task request envelope.
pub const MAX_TASK_REQUEST_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    Copy,
    Sync,
    Statistics,
    List,
    Read,
    Mkdir,
    Move,
    Rename,
    Delete,
    Cleanup,
}

impl OperationKind {
    pub const fn is_dangerous(self) -> bool {
        matches!(
            self,
            Self::Copy | Self::Sync | Self::Move | Self::Rename | Self::Delete | Self::Cleanup
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskBatchItem {
    pub source: StorageLocation,
    #[serde(default)]
    pub destination: Option<StorageLocation>,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default)]
    pub options: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictRule {
    pub equal_content: String,
    pub different_content: String,
}

impl Default for ConflictRule {
    fn default() -> Self {
        Self {
            equal_content: "skip".into(),
            different_content: "overwrite".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskRequest {
    pub schema_version: i64,
    pub operation: OperationKind,
    pub source: Option<StorageLocation>,
    pub destination: Option<StorageLocation>,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub options: BTreeMap<String, Value>,
    #[serde(default)]
    pub conflict_rule: ConflictRule,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub batch_items: Vec<TaskBatchItem>,
    /// Durable server-side manifest for a large retry batch. Manifest rows are
    /// resolved by the adapter service and are intentionally absent from the
    /// JSON request envelope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_manifest_id: Option<Uuid>,
}

impl TaskRequest {
    pub fn new(operation: OperationKind) -> Self {
        Self {
            schema_version: DOMAIN_SCHEMA_VERSION,
            operation,
            source: None,
            destination: None,
            recursive: false,
            dry_run: false,
            options: BTreeMap::new(),
            conflict_rule: ConflictRule::default(),
            batch_items: Vec::new(),
            batch_manifest_id: None,
        }
    }

    pub fn validate_domain(&self) -> Result<()> {
        if self.schema_version != DOMAIN_SCHEMA_VERSION {
            return Err(FileToolsError::BadRequest(format!(
                "unsupported task request schema version {}",
                self.schema_version
            )));
        }
        if self.conflict_rule != ConflictRule::default() {
            return Err(FileToolsError::BadRequest(
                "only equal-skip/different-overwrite conflict handling is supported".into(),
            ));
        }
        let options = serde_json::to_value(&self.options)?;
        if let Some(key) = first_sensitive_key(&options) {
            return Err(FileToolsError::BadRequest(format!(
                "task request contains forbidden secret field {key}"
            )));
        }
        for item in &self.batch_items {
            let options = serde_json::to_value(&item.options)?;
            if let Some(key) = first_sensitive_key(&options) {
                return Err(FileToolsError::BadRequest(format!(
                    "task batch item contains forbidden secret field {key}"
                )));
            }
        }
        if self.batch_items.len() > MAX_TASK_BATCH_ITEMS {
            return Err(FileToolsError::BadRequest(format!(
                "task batch contains more than {MAX_TASK_BATCH_ITEMS} top-level items"
            )));
        }
        if self.batch_manifest_id.is_some() && !self.batch_items.is_empty() {
            return Err(FileToolsError::BadRequest(
                "task request cannot contain both batch items and a batch manifest".into(),
            ));
        }
        let encoded = serde_json::to_vec(self)?;
        if encoded.len() > MAX_TASK_REQUEST_BYTES {
            return Err(FileToolsError::BadRequest(format!(
                "task request exceeds the {MAX_TASK_REQUEST_BYTES}-byte size limit"
            )));
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for TaskRequest {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct TaskRequestDto {
            schema_version: i64,
            operation: OperationKind,
            source: Option<StorageLocation>,
            destination: Option<StorageLocation>,
            #[serde(default)]
            recursive: bool,
            #[serde(default)]
            dry_run: bool,
            #[serde(default)]
            options: BTreeMap<String, Value>,
            #[serde(default)]
            conflict_rule: ConflictRule,
            #[serde(default)]
            batch_items: Vec<TaskBatchItem>,
            #[serde(default)]
            batch_manifest_id: Option<Uuid>,
        }

        let value = TaskRequestDto::deserialize(deserializer)?;
        let request = Self {
            schema_version: value.schema_version,
            operation: value.operation,
            source: value.source,
            destination: value.destination,
            recursive: value.recursive,
            dry_run: value.dry_run,
            options: value.options,
            conflict_rule: value.conflict_rule,
            batch_items: value.batch_items,
            batch_manifest_id: value.batch_manifest_id,
        };
        request.validate_domain().map_err(D::Error::custom)?;
        Ok(request)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Queued,
    Running,
    Cancelling,
    Recoverable,
    Succeeded,
    /// Terminal state for transfers that completed their run but left
    /// per-file failures behind (none of which was systemic).
    Partial,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferHealthState {
    #[default]
    Healthy,
    Attention,
    Recoverable,
    Failed,
    Completed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransferObservability {
    pub schema_version: u32,
    pub health: TransferHealthState,
    pub generation_id: Option<Uuid>,
    pub segment_sequence: u64,
    pub checkpoint_revision: u64,
    pub committed_segments: u64,
    pub manifest_entries: u64,
    pub manifest_compressed_bytes: u64,
    pub sqlite_bytes: u64,
    pub obs_checkpoint_bytes: u64,
    pub obs_report_bytes: u64,
    pub runtime_scan_truncated: bool,
    pub queue_high_water: u64,
    pub available_capacity_bytes: Option<u64>,
    pub required_reserve_bytes: u64,
    pub recovery_count: u64,
    pub last_progress_at: Option<DateTime<Utc>>,
    pub sampled_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreflightCheckStatus {
    Pass,
    Warning,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightCheck {
    pub key: String,
    pub label: String,
    pub status: PreflightCheckStatus,
    pub detail: String,
}

impl TaskStatus {
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Recoverable
                | Self::Succeeded
                | Self::Partial
                | Self::Failed
                | Self::Cancelled
                | Self::Interrupted
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConcurrencyValues {
    pub task_slots: usize,
    pub filesystem_copy_workers: usize,
    pub filesystem_stats_workers: usize,
    pub hash_workers: usize,
    #[serde(default = "default_aws_s3_max_concurrent_requests")]
    pub aws_s3_max_concurrent_requests: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConcurrencyOverrides {
    pub filesystem_workers: Option<usize>,
    pub aws_s3_max_concurrent_requests: Option<usize>,
}

const fn default_aws_s3_max_concurrent_requests() -> usize {
    10
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConcurrencySnapshot {
    pub policy_version: u32,
    pub cpu_threads: usize,
    pub mode: String,
    pub recommended: ConcurrencyValues,
    pub overrides: ConcurrencyOverrides,
    pub resolved: ConcurrencyValues,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderRuntimeKind {
    AwsCli,
    #[serde(rename = "obsutil")]
    LegacyObsutil,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRuntime {
    pub kind: ProviderRuntimeKind,
    pub source: String,
    pub executable_path: String,
    pub version: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_digest: Option<String>,
    pub bound_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskSummary {
    pub schema_version: i64,
    pub id: Uuid,
    pub operation: OperationKind,
    pub status: TaskStatus,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub request: TaskRequest,
    pub concurrency: Option<ConcurrencySnapshot>,
    pub statistics: Statistics,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<crate::transfer_capacity::TransferCapacityEstimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer: Option<TransferObservability>,
    pub result: Option<Value>,
    pub error: Option<ErrorProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_runtime: Option<ProviderRuntime>,
    #[serde(
        default,
        rename = "legacy_obsutil_version",
        alias = "obsutil_version",
        skip_serializing_if = "Option::is_none"
    )]
    pub obsutil_version: Option<String>,
    pub next_event_sequence: i64,
    pub next_record_sequence: i64,
}

impl TaskSummary {
    pub fn queued(request: TaskRequest, now: DateTime<Utc>) -> Result<Self> {
        crate::operation::validate_task_request(&request)?;
        Ok(Self {
            schema_version: DOMAIN_SCHEMA_VERSION,
            id: Uuid::new_v4(),
            operation: request.operation,
            status: TaskStatus::Queued,
            created_at: now,
            started_at: None,
            finished_at: None,
            request,
            concurrency: None,
            statistics: Statistics::default(),
            capacity: None,
            transfer: None,
            result: None,
            error: None,
            provider_runtime: None,
            obsutil_version: None,
            next_event_sequence: 1,
            next_record_sequence: 1,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorProjection {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskEvent {
    pub schema_version: i64,
    pub id: i64,
    pub task_id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    pub phase: Option<String>,
    pub message: Option<String>,
    pub statistics: Statistics,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer: Option<TransferObservability>,
    pub error: Option<ErrorProjection>,
    #[serde(default)]
    pub next_record_sequence: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub schema_version: i64,
    pub id: i64,
    pub task_id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub kind: String,
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskPage<T> {
    pub items: Vec<T>,
    pub next_after: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default, rename = "aws_cli_source", alias = "obsutil_source")]
    pub aws_cli_source: AwsCliSourceMode,
    #[serde(rename = "aws_cli_path", alias = "obsutil_path")]
    pub aws_cli_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_obsutil_path: Option<String>,
    #[serde(default)]
    pub active_obs_profile_id: Option<Uuid>,
    pub successful_task_retention_days: u64,
    pub failed_task_retention_days: u64,
    pub log_retention_days: u64,
    pub command_timeout_seconds: u64,
    pub max_retries: u32,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            aws_cli_source: AwsCliSourceMode::Managed,
            aws_cli_path: None,
            legacy_obsutil_path: None,
            active_obs_profile_id: None,
            successful_task_retention_days: 30,
            failed_task_retention_days: 90,
            log_retention_days: 7,
            command_timeout_seconds: Self::MAX_COMMAND_TIMEOUT_SECONDS,
            max_retries: 5,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwsCliSourceMode {
    #[default]
    #[serde(rename = "managed_installer", alias = "managed")]
    Managed,
    Custom,
    Automatic,
}

impl AppSettings {
    pub const MAX_COMMAND_TIMEOUT_SECONDS: u64 = 7 * 24 * 60 * 60;

    pub fn command_timeout(&self) -> Duration {
        Duration::from_secs(self.command_timeout_seconds)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProfileKind {
    /// Readable only until the schema-v3 migration rewrites the profile into a
    /// non-executable selection-required state.
    ExternalConfig {
        path: String,
    },
    ManagedWindowsSecret {
        #[serde(default)]
        secret_ref: String,
    },
    ManagedSecret {
        secret_ref: String,
    },
    AwsSharedProfile,
    LegacyProfileSelectionRequired {
        legacy_config_path: String,
    },
    Environment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsSharedProfile {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials_path: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileMigrationState {
    #[default]
    Ready,
    SelectAwsProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsProfileConfiguration {
    #[serde(default = "default_aws_region")]
    pub region: String,
    #[serde(default)]
    pub addressing_style: AwsS3AddressingStyle,
    #[serde(default)]
    pub tls: AwsTlsConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_profile: Option<AwsSharedProfile>,
    #[serde(default)]
    pub migration_state: ProfileMigrationState,
}

impl Default for AwsProfileConfiguration {
    fn default() -> Self {
        Self {
            region: default_aws_region(),
            addressing_style: AwsS3AddressingStyle::Path,
            tls: AwsTlsConfig::default(),
            shared_profile: None,
            migration_state: ProfileMigrationState::Ready,
        }
    }
}

fn default_aws_region() -> String {
    "us-east-1".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsProfile {
    pub id: Uuid,
    pub name: String,
    pub kind: ProfileKind,
    pub endpoint: Option<String>,
    #[serde(default)]
    pub default_bucket: Option<String>,
    #[serde(default)]
    pub aws: AwsProfileConfiguration,
    #[serde(default, rename = "legacy_default_args", alias = "default_args")]
    pub default_args: Vec<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedCredentials {
    pub access_key: String,
    pub secret_key: String,
    pub security_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactEstimate {
    pub item_count: Option<u64>,
    pub byte_count: Option<u64>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportMetadata {
    pub schema_version: i64,
    pub task_id: Uuid,
    pub generated_at: DateTime<Utc>,
    pub redacted: bool,
}
