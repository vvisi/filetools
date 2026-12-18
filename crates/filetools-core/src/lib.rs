#![forbid(unsafe_code)]

pub mod aws_cli_tool;
pub mod aws_s3;
pub mod aws_stream;
pub mod concurrency;
pub mod confirmation;
pub mod domain;
pub mod error;
pub mod execution;
pub mod export;
pub mod filesystem;
pub mod integrity;
pub mod legacy_reset;
#[cfg(not(any(test, debug_assertions)))]
mod obs;
#[cfg(any(test, debug_assertions))]
pub mod obs;
#[cfg(not(any(test, debug_assertions)))]
mod obsutil_tool;
#[cfg(any(test, debug_assertions))]
pub mod obsutil_tool;
pub mod operation;
pub mod paths;
pub mod persistence;
pub mod redaction;
pub mod retry;
pub mod statistics;
pub mod transfer_capacity;
pub mod transfer_manifest;

pub use aws_cli_tool::*;
pub use aws_s3::*;
pub use aws_stream::*;
pub use concurrency::{ConcurrencyLimits, ConcurrencyPolicy};
pub use confirmation::{confirmation_digest, ConfirmationGrant, Preflight};
pub use domain::*;
pub use error::{ErrorCode, FileToolsError, Result};
pub use execution::*;
pub use export::{ExportFormat, ExportPage, ExportSection, EXPORT_SCHEMA_VERSION};
pub use filesystem::{
    ExtensionStatistics, LocalCopyCapacityPlan, LocalCopyCompletedFilter, LocalCopyOptions,
    LocalCopyPipelineLimits, LocalCopyPipelineMetrics, LocalCopyPipelineSink, LocalCopyRecord,
    LocalCopyStatus, LocalCopyWorkItem, LocalEntry, LocalFileService, LocalOperationOutcome,
    LocalStatisticsOutcome, ReparseSkip, DEFAULT_LOCAL_COPY_SEGMENT_ENTRIES,
    MAX_LOCAL_COPY_SEGMENT_ENTRIES,
};
pub use integrity::{
    screen_jpeg, screen_jpeg_tail_only, screen_tiff, ChunkedRangeSource, IntegrityFetchBudget,
    IntegrityFormat, IntegrityRangeSource, IntegrityScreening, IntegrityVerdict,
    IntegrityVerdictCounts, ObsIntegrityScanCheckpoint, ObsIntegrityScanItem,
    ObsIntegrityScanResult, ObsIntegrityScanSnapshot, ObsIntegrityScanStatus,
    ObsIntegrityShardCheckpoint, JPEG_TAIL_WINDOW_BYTES, MAX_OBS_INTEGRITY_PROBLEM_ITEMS,
    MIN_SCREENABLE_IMAGE_BYTES, TIFF_HEAD_WINDOW_BYTES,
};
pub use legacy_reset::{LegacyResetOutcome, LegacyResetRequest, LegacyResetService};
#[cfg(any(test, debug_assertions))]
pub use obs::{
    classify_obsutil_version, ensure_obsutil_success, ensure_obsutil_task_success,
    external_obsutil_path, failed_count_improved, obsutil_confirmation_prompt_detected,
    obsutil_no_task_detected, obsutil_output_summary, parse_failed_count, parse_obs_du_bytes,
    parse_obs_list_output, parse_obs_stat_bytes, parse_obs_transfer_report,
    parse_obs_transfer_report_line, parse_skipped_count, parse_succeeded_count, ObsCommandOptions,
    ObsCommandPlanner, ObsutilCompatibility, ObsutilVersionStatus,
};
pub use obs::{
    derive_obs_cleanup_prefix_candidate, plan_obs_folder_split, ObsBrowseResult,
    ObsCleanupScanResult, ObsCleanupScanSnapshot, ObsCleanupScanStatus, ObsEntry, ObsEntryKind,
    ObsResourceIdentityKind, ObsResourceProperties, ObsSplitPlanBuilder, ObsSplitPlanItem,
    ObsSplitScanResult, ObsTransferRecord, ObsTransferRecordStatus, MAX_OBS_SPLIT_PLAN_ITEMS,
};
pub use obsutil_tool::ObsutilManagerState;
#[cfg(any(test, debug_assertions))]
pub use obsutil_tool::{
    compare_obsutil_versions, ObsutilArtifactManifest, ObsutilBaselineManifest,
    OBSUTIL_BASELINE_SCHEMA_VERSION, OBSUTIL_WINDOWS_AMD64_PLATFORM,
};
pub use operation::{validate_operation, OperationPolicy};
pub use paths::{
    default_obs_location, normalize_obs_bucket_name, normalize_obs_endpoint,
    validate_obs_bucket_name, LocalLocation, LocalRoot, ObsLocation, ObsScope, StorageLocation,
};
pub use persistence::{RetentionResult, SqliteStore, DATABASE_SCHEMA_VERSION};
pub use retry::{retry, RetryPolicy, Sleeper, ThreadSleeper};
pub use statistics::{ProgressSnapshot, Statistics};
pub use transfer_capacity::*;
pub use transfer_manifest::*;
