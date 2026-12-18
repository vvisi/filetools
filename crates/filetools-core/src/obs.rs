use crate::{
    domain::{ErrorProjection, MAX_TASK_BATCH_ITEMS},
    error::{FileToolsError, Result},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsEntryKind {
    Bucket,
    Directory,
    Object,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsEntry {
    pub name: String,
    pub location: String,
    pub kind: ObsEntryKind,
    pub bytes: Option<u64>,
    pub cleanup_candidate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsBrowseResult {
    pub profile_id: uuid::Uuid,
    pub location: Option<String>,
    pub entries: Vec<ObsEntry>,
    pub next_marker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsCleanupScanResult {
    pub profile_id: uuid::Uuid,
    pub location: String,
    pub candidates: Vec<ObsEntry>,
}

/// A single exact object mapping produced by an OBS folder split review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsSplitPlanItem {
    pub source: String,
    pub destination: String,
    pub group: u64,
    pub bytes: Option<u64>,
}

/// Bounded, read-only review output for splitting one OBS prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsSplitScanResult {
    pub profile_id: uuid::Uuid,
    pub location: String,
    pub max_files: usize,
    pub folder_prefix: String,
    pub object_count: u64,
    pub folder_count: u64,
    pub generated_objects_skipped: u64,
    pub mappings: Vec<ObsSplitPlanItem>,
    pub truncated: bool,
}

pub const MAX_OBS_SPLIT_PLAN_ITEMS: usize = MAX_TASK_BATCH_ITEMS;
const MAX_OBS_SPLIT_REVIEW_MAPPINGS: usize = 32;

/// Incrementally builds a deterministic split plan without retaining an
/// unbounded object list. The first 32 lexical objects remain available as a
/// representative preview after a plan becomes too large for a task request.
#[derive(Debug, Clone)]
pub struct ObsSplitPlanBuilder {
    boundary: crate::paths::ObsLocation,
    max_files: usize,
    folder_prefix: String,
    object_count: u64,
    generated_objects_skipped: u64,
    generated_seen: BTreeMap<String, Option<u64>>,
    exact: BTreeMap<String, ObsEntry>,
    samples: BTreeMap<String, ObsEntry>,
    truncated: bool,
}

impl ObsSplitPlanBuilder {
    pub fn new(location: &str, max_files: usize, folder_prefix: Option<&str>) -> Result<Self> {
        if !(1..=1_000_000).contains(&max_files) {
            return Err(FileToolsError::BadRequest(
                "OBS split max_files must be between 1 and 1000000".into(),
            ));
        }
        let boundary = crate::paths::ObsLocation::parse(location)?;
        if boundary.key().is_empty() {
            return Err(FileToolsError::ObsBoundaryConflict(
                "OBS bucket root cannot be split".into(),
            ));
        }
        if !boundary.is_prefix() {
            return Err(FileToolsError::BadRequest(
                "OBS split location must be a prefix ending with /".into(),
            ));
        }
        let folder_prefix = folder_prefix
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map_or_else(
                || {
                    boundary
                        .key()
                        .trim_end_matches('/')
                        .rsplit('/')
                        .next()
                        .unwrap_or("part")
                        .to_string()
                },
                ToString::to_string,
            );
        validate_obs_split_folder_prefix(&folder_prefix)?;
        Ok(Self {
            boundary,
            max_files,
            folder_prefix,
            object_count: 0,
            generated_objects_skipped: 0,
            generated_seen: BTreeMap::new(),
            exact: BTreeMap::new(),
            samples: BTreeMap::new(),
            truncated: false,
        })
    }

    pub fn push(&mut self, entry: ObsEntry) -> Result<()> {
        if entry.kind != ObsEntryKind::Object {
            return Ok(());
        }
        let object = crate::paths::ObsLocation::parse(&entry.location)?;
        if !self.boundary.contains(&object) {
            return Err(FileToolsError::ObsBoundaryConflict(format!(
                "{} escapes {}",
                object, self.boundary
            )));
        }
        // Some OBS-compatible providers return zero-byte directory markers in
        // `Contents` as Object rows. They are not files for split accounting.
        if object.is_prefix() {
            return Ok(());
        }
        let relative = object
            .key()
            .strip_prefix(self.boundary.key())
            .and_then(|value| value.strip_prefix('/'))
            .ok_or_else(|| {
                FileToolsError::ObsBoundaryConflict(format!(
                    "{} is not an object below {}",
                    object, self.boundary
                ))
            })?;
        let source = object.normalized();
        if split_generated_folder(relative, &self.folder_prefix) {
            if self.truncated {
                return Ok(());
            }
            if let Some(existing_bytes) = self.generated_seen.get(&source) {
                return ensure_split_duplicate_size(*existing_bytes, entry.bytes);
            }
            self.generated_seen.insert(source, entry.bytes);
            self.generated_objects_skipped = self.generated_objects_skipped.saturating_add(1);
            self.truncate_if_identity_capacity_exceeded();
            return Ok(());
        }
        if self.truncated {
            self.samples.insert(source, entry);
            trim_split_samples(&mut self.samples);
            return Ok(());
        }
        if let Some(existing) = self.exact.get(&source) {
            return ensure_split_duplicate_size(existing.bytes, entry.bytes);
        }
        self.exact.insert(source, entry);
        self.object_count = self.object_count.saturating_add(1);
        self.truncate_if_identity_capacity_exceeded();
        Ok(())
    }

    fn truncate_if_identity_capacity_exceeded(&mut self) {
        if self.exact.len().saturating_add(self.generated_seen.len()) > MAX_OBS_SPLIT_PLAN_ITEMS {
            self.truncated = true;
            self.samples = self
                .exact
                .iter()
                .take(MAX_OBS_SPLIT_REVIEW_MAPPINGS)
                .map(|(source, entry)| (source.clone(), entry.clone()))
                .collect();
            self.exact.clear();
            self.generated_seen.clear();
        }
    }

    pub fn finish(self, profile_id: uuid::Uuid) -> ObsSplitScanResult {
        let mappings = if self.truncated {
            self.samples
                .into_iter()
                .enumerate()
                .map(|(index, (source, entry))| {
                    split_mapping(
                        &self.boundary,
                        &self.folder_prefix,
                        self.max_files,
                        index,
                        source,
                        entry.bytes,
                    )
                })
                .collect()
        } else {
            self.exact
                .into_iter()
                .enumerate()
                .map(|(index, (source, entry))| {
                    split_mapping(
                        &self.boundary,
                        &self.folder_prefix,
                        self.max_files,
                        index,
                        source,
                        entry.bytes,
                    )
                })
                .collect()
        };
        let folder_count = if self.object_count == 0 {
            0
        } else {
            (self.object_count - 1) / self.max_files as u64 + 1
        };
        ObsSplitScanResult {
            profile_id,
            location: self.boundary.normalized(),
            max_files: self.max_files,
            folder_prefix: self.folder_prefix,
            object_count: self.object_count,
            folder_count,
            generated_objects_skipped: self.generated_objects_skipped,
            mappings,
            truncated: self.truncated,
        }
    }
}

fn ensure_split_duplicate_size(existing: Option<u64>, repeated: Option<u64>) -> Result<()> {
    if existing == repeated {
        Ok(())
    } else {
        Err(FileToolsError::ObsServiceError(
            "OBS split scan returned conflicting sizes for one object identity".into(),
        ))
    }
}

pub fn plan_obs_folder_split<I>(
    profile_id: uuid::Uuid,
    location: &str,
    max_files: usize,
    folder_prefix: Option<&str>,
    entries: I,
) -> Result<ObsSplitScanResult>
where
    I: IntoIterator<Item = ObsEntry>,
{
    let mut builder = ObsSplitPlanBuilder::new(location, max_files, folder_prefix)?;
    for entry in entries {
        builder.push(entry)?;
    }
    Ok(builder.finish(profile_id))
}

fn validate_obs_split_folder_prefix(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 256
        || value.chars().any(char::is_control)
        || value.contains('/')
        || value.contains('\\')
        || value == "."
        || value == ".."
        || value.contains('?')
        || value.contains('#')
    {
        return Err(FileToolsError::BadRequest(
            "OBS split folder_prefix must be one path segment".into(),
        ));
    }
    Ok(())
}

fn split_generated_folder(relative: &str, folder_prefix: &str) -> bool {
    let Some((segment, _)) = relative.split_once('/') else {
        return false;
    };
    segment
        .strip_prefix(folder_prefix)
        .is_some_and(|suffix| !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()))
}

fn trim_split_samples(samples: &mut BTreeMap<String, ObsEntry>) {
    while samples.len() > MAX_OBS_SPLIT_REVIEW_MAPPINGS {
        if let Some(last) = samples.keys().next_back().cloned() {
            samples.remove(&last);
        } else {
            break;
        }
    }
}

fn split_mapping(
    boundary: &crate::paths::ObsLocation,
    folder_prefix: &str,
    max_files: usize,
    index: usize,
    source: String,
    bytes: Option<u64>,
) -> ObsSplitPlanItem {
    let relative = source
        .strip_prefix(&format!("s3://{}/", boundary.bucket()))
        .and_then(|key| key.strip_prefix(boundary.key()))
        .and_then(|key| key.strip_prefix('/'))
        .unwrap_or_default();
    let group = (index / max_files) as u64 + 1;
    let destination = format!(
        "s3://{}/{}/{}{}/{}",
        boundary.bucket(),
        boundary.key(),
        folder_prefix,
        group,
        relative,
    );
    ObsSplitPlanItem {
        source,
        destination,
        group,
        bytes,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsCleanupScanStatus {
    Running,
    Cancelling,
    Succeeded,
    Failed,
    Cancelled,
}

impl ObsCleanupScanStatus {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsCleanupScanSnapshot {
    pub scan_id: uuid::Uuid,
    pub revision: u64,
    pub profile_id: uuid::Uuid,
    pub location: String,
    pub status: ObsCleanupScanStatus,
    pub pages_scanned: u64,
    pub entries_scanned: u64,
    pub matches_seen: u64,
    pub candidates_retained: u64,
    pub elapsed_ms: u64,
    pub result: Option<ObsCleanupScanResult>,
    pub error: Option<ErrorProjection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsResourceIdentityKind {
    Object,
    Prefix,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsResourceProperties {
    pub profile_id: uuid::Uuid,
    pub profile_name: String,
    pub default_bucket: String,
    pub name: String,
    pub location: String,
    pub kind: ObsResourceIdentityKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsTransferRecordStatus {
    Succeeded,
    Skipped,
    Warning,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsTransferRecord {
    pub timestamp: DateTime<Utc>,
    pub source: String,
    pub destination: String,
    pub name: String,
    pub bytes: Option<u64>,
    pub status: ObsTransferRecordStatus,
    pub message: Option<String>,
}

pub fn derive_obs_cleanup_prefix_candidate(
    scan_boundary: &crate::paths::ObsLocation,
    entry_location: &str,
) -> Result<Option<ObsEntry>> {
    if scan_boundary.key().is_empty() {
        return Err(FileToolsError::ObsBoundaryConflict(
            "OBS bucket root cannot be scanned for cleanup".into(),
        ));
    }
    if !scan_boundary.is_prefix() {
        return Err(FileToolsError::BadRequest(
            "OBS cleanup scan boundary must be a prefix ending with /".into(),
        ));
    }

    let location = crate::paths::ObsLocation::parse(entry_location)?;
    if !scan_boundary.contains(&location) {
        return Err(FileToolsError::ObsBoundaryConflict(format!(
            "{} escapes {}",
            location, scan_boundary
        )));
    }

    let segments = location.key().split('/').collect::<Vec<_>>();
    for (segment_index, segment) in segments
        .iter()
        .enumerate()
        .filter(|(_, segment)| is_obs_windows_cleanup_prefix(segment))
    {
        let prefix = crate::paths::ObsLocation::parse(&format!(
            "s3://{}/{}/",
            location.bucket(),
            segments[..=segment_index].join("/")
        ))?;
        if scan_boundary.contains(&prefix) {
            return Ok(Some(ObsEntry {
                name: (*segment).to_string(),
                location: prefix.normalized(),
                kind: ObsEntryKind::Directory,
                bytes: None,
                cleanup_candidate: true,
            }));
        }
    }

    Ok(None)
}

pub(crate) fn is_obs_cleanup_candidate(kind: ObsEntryKind, name: &str) -> bool {
    match kind {
        ObsEntryKind::Directory => is_obs_windows_cleanup_prefix(name),
        ObsEntryKind::Object => {
            let lowercase = name.to_ascii_lowercase();
            matches!(
                lowercase.as_str(),
                ".ds_store" | "thumbs.db" | "desktop.ini"
            ) || lowercase.starts_with("~$")
                || lowercase.starts_with("._")
                || lowercase.ends_with(".tmp")
                || lowercase.ends_with(".part")
                || lowercase.ends_with(".filetools.tmp")
        }
        ObsEntryKind::Bucket => false,
    }
}

fn is_obs_windows_cleanup_prefix(name: &str) -> bool {
    name.eq_ignore_ascii_case("$RECYCLE.BIN")
        || name.eq_ignore_ascii_case("System Volume Information")
}

pub(crate) fn validate_profile_args(args: &[String]) -> Result<()> {
    if args.len() > 64 {
        return Err(FileToolsError::BadRequest(
            "too many profile default arguments".into(),
        ));
    }
    for argument in args {
        let lowercase = argument.to_ascii_lowercase();
        if argument.len() > 4096
            || !argument.starts_with('-')
            || argument.chars().any(char::is_control)
            || argument.contains('\'')
            || argument.contains('"')
            || lowercase.starts_with("-i=")
            || lowercase.starts_with("-k=")
            || lowercase.starts_with("-t=")
        {
            return Err(FileToolsError::BadRequest(
                "invalid, shell-quoted, or sensitive profile default argument".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(any(test, debug_assertions))]
mod legacy {
    use super::*;
    use crate::{
        domain::{OperationKind, TaskRequest},
        execution::{CommandOutput, CommandPlan, CommandProgress},
        operation::validate_task_request,
        paths::StorageLocation,
    };
    use serde_json::Value;
    use std::{
        collections::BTreeSet,
        fs,
        path::{Path, PathBuf},
        time::Duration,
    };

    const SUPPORTED_OBSUTIL_MAJOR: u64 = 5;
    const VALIDATED_OBSUTIL_VERSIONS: &[&str] = &["5.5.12", "5.8.3"];
    const OBS_LIST_OUTPUT_CAPTURE_BYTES: usize = 4 * 1024 * 1024;
    const OBS_LIST_OUTPUT_SHAPING_KEYS: &[&str] = &[
        "-s",
        "-v",
        "-m",
        "-a",
        "-fs",
        "-format",
        "-encoding-type",
        "-versionIdMarker",
        "-uploadIdMarker",
        "-failed",
    ];

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ObsCommandOptions {
        pub verify_length: bool,
        pub verify_md5: Option<bool>,
        pub update_only: bool,
        pub task_jobs: usize,
        pub part_concurrency: usize,
        pub include: Vec<String>,
        pub exclude: Vec<String>,
    }

    impl Default for ObsCommandOptions {
        fn default() -> Self {
            Self {
                verify_length: true,
                verify_md5: None,
                update_only: false,
                task_jobs: 8,
                part_concurrency: 16,
                include: Vec::new(),
                exclude: Vec::new(),
            }
        }
    }

    #[derive(Debug, Clone)]
    pub struct ObsCommandPlanner {
        executable: PathBuf,
        timeout: Duration,
        profile_config: Option<PathBuf>,
        profile_default_args: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ObsutilCompatibility {
        Compatible,
        Warning,
        Incompatible,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ObsutilVersionStatus {
        pub version: Option<String>,
        pub compatibility: ObsutilCompatibility,
        pub message: String,
    }

    pub fn parse_failed_count(output: &str) -> Option<u64> {
        parse_count(output, &["failed count", "failed:", "failed="])
    }

    pub fn parse_succeeded_count(output: &str) -> Option<u64> {
        parse_count(
            output,
            &[
                "succeed count",
                "succeeded count",
                "success count",
                "succeed files",
                "succeeded files",
            ],
        )
    }

    pub fn parse_skipped_count(output: &str) -> Option<u64> {
        parse_count(
            output,
            &["skip count", "skipped count", "skip files", "skipped files"],
        )
    }

    pub fn parse_obs_du_bytes(output: &CommandOutput) -> Result<u64> {
        ensure_obsutil_success(output)?;
        format!("{}\n{}", output.stdout_tail, output.stderr_tail)
            .lines()
            .filter(|line| line.to_ascii_lowercase().contains("[du]"))
            .find_map(parse_obs_du_line)
            .ok_or_else(|| {
                FileToolsError::ObsServiceError(
                    "obsutil did not report a recognized aggregate size".into(),
                )
            })
    }

    pub fn parse_obs_stat_bytes(output: &CommandOutput) -> Result<u64> {
        ensure_obsutil_success(output)?;
        let mut expects_size = false;
        for line in format!("{}\n{}", output.stdout_tail, output.stderr_tail).lines() {
            let line = line.trim();
            if expects_size {
                if let Some(bytes) = parse_obs_metadata_size(line) {
                    return Ok(bytes);
                }
                if !line.is_empty() {
                    expects_size = false;
                }
            }
            let Some((label, value)) = line.split_once(':') else {
                continue;
            };
            if label.trim().eq_ignore_ascii_case("size") {
                if let Some(bytes) = parse_obs_metadata_size(value) {
                    return Ok(bytes);
                }
                expects_size = true;
            }
        }
        Err(FileToolsError::ObsServiceError(
            "obsutil did not report a recognized object size".into(),
        ))
    }

    pub fn parse_obsutil_progress(line: &str) -> Option<CommandProgress> {
        let percent_basis_points = line
            .split_whitespace()
            .find_map(|token| token.strip_suffix('%'))
            .and_then(|value| value.replace(',', "").parse::<f64>().ok())
            .filter(|value| value.is_finite() && (0.0..=100.0).contains(value))
            .map(|value| (value * 100.0).round() as u32);
        let mut progress = CommandProgress {
            percent_basis_points,
            ..CommandProgress::default()
        };
        for token in line.split_whitespace() {
            let token = token.trim_matches(|character: char| {
                matches!(character, '[' | ']' | '(' | ')' | ',' | ';')
            });
            let Some((left, right)) = token.split_once('/') else {
                continue;
            };
            if progress.completed_items.is_none() {
                if let Some(completed) = parse_obs_count_token(left) {
                    if let Some(total) = parse_obs_count_token(right) {
                        progress.completed_items = Some(completed);
                        progress.total_items = Some(total);
                        continue;
                    }
                    if is_obs_compact_count_token(right) {
                        progress.completed_items = Some(completed);
                        continue;
                    }
                }
            }
            if progress.transferred_bytes.is_none() {
                if let (Some(transferred), Some(total)) =
                    (parse_obs_size_token(left), parse_obs_size_token(right))
                {
                    progress.transferred_bytes = Some(transferred);
                    progress.total_bytes = Some(total);
                }
            }
        }
        (progress.completed_items.is_some()
            || progress.transferred_bytes.is_some()
            || progress.percent_basis_points.is_some())
        .then_some(progress)
    }

    pub fn parse_obs_transfer_report(report_name: &str, contents: &str) -> Vec<ObsTransferRecord> {
        contents
            .lines()
            .filter_map(|line| parse_obs_transfer_report_line(report_name, line))
            .collect()
    }

    pub fn parse_obs_transfer_report_line(
        report_name: &str,
        line: &str,
    ) -> Option<ObsTransferRecord> {
        let report_name = report_name.to_ascii_lowercase();
        let report_status = if report_name.contains("_failed_report_") {
            ObsTransferRecordStatus::Failed
        } else if report_name.contains("_warning_report_") {
            ObsTransferRecordStatus::Warning
        } else if report_name.contains("_succeed_report_") {
            ObsTransferRecordStatus::Succeeded
        } else {
            return None;
        };
        if report_name.starts_with("rm_") {
            parse_obs_delete_report_line_with_status(line, report_status)
        } else {
            parse_obs_transfer_report_line_with_status(line, report_status)
        }
    }

    fn parse_obs_delete_report_line_with_status(
        line: &str,
        report_status: ObsTransferRecordStatus,
    ) -> Option<ObsTransferRecord> {
        let line = line.trim();
        let (timestamp_token, payload) = line.split_once(' ')?;
        let timestamp = parse_obs_report_timestamp(timestamp_token)?;
        let bucket = raw_bracket_value(payload, "Bucket")?.trim().to_string();
        let key = raw_bracket_value(payload, "key")?.trim().to_string();
        if bucket.is_empty() {
            return None;
        }
        let source = if key.is_empty() {
            format!("s3://{bucket}/")
        } else {
            format!("s3://{bucket}/{key}")
        };
        let name = key
            .trim_end_matches('/')
            .rsplit('/')
            .find(|value| !value.is_empty())
            .unwrap_or(&bucket)
            .to_string();
        let message = obs_delete_report_message(payload);
        Some(ObsTransferRecord {
            timestamp,
            source,
            destination: String::new(),
            name,
            bytes: None,
            status: report_status,
            message,
        })
    }

    fn obs_delete_report_message(payload: &str) -> Option<String> {
        let error_code = bracket_value(payload, "error code")
            .filter(|value| obs_report_detail_is_present(value));
        let error_message = bracket_value(payload, "error message")
            .filter(|value| obs_report_detail_is_present(value));
        let status = bracket_value(payload, "status")
            .filter(|value| obs_report_detail_is_present(value))
            .filter(|value| !matches!(value.parse::<u16>(), Ok(200..=299)))
            .map(|value| format!("status {value}"));
        let mut details = Vec::new();
        match (error_code, error_message) {
            (Some(code), Some(message)) => details.push(format!("{code}: {message}")),
            (Some(code), None) => details.push(code),
            (None, Some(message)) => details.push(message),
            (None, None) => {}
        }
        if let Some(status) = status {
            details.push(status);
        }
        let detail = details.join("; ");
        (!detail.is_empty()).then_some(detail)
    }

    fn obs_report_detail_is_present(value: &str) -> bool {
        !value.is_empty() && !value.eq_ignore_ascii_case("n/a")
    }

    fn parse_obs_transfer_report_line_with_status(
        line: &str,
        report_status: ObsTransferRecordStatus,
    ) -> Option<ObsTransferRecord> {
        let line = line.trim();
        let (timestamp_token, payload) = line.split_once(' ')?;
        let timestamp = parse_obs_report_timestamp(timestamp_token)?;
        let arrow = payload.find(" --> ")?;
        let left = payload[..arrow].trim();
        let right = payload[arrow + " --> ".len()..].trim();
        let left_fields = left.split(", ").collect::<Vec<_>>();
        if left_fields.len() < 2 {
            return None;
        }
        let bytes = parse_obs_report_size(left_fields[0])?;
        let source_start = if left_fields.len() >= 3 && is_obs_report_digest(left_fields[1]) {
            2
        } else {
            1
        };
        let source = left_fields[source_start..].join(", ").trim().to_string();
        if source.is_empty() {
            return None;
        }
        let destination_end = [
            ", cost [",
            ", status [",
            ", success message [",
            ", warn message [",
            ", error code [",
            ", n/a,",
        ]
        .into_iter()
        .filter_map(|marker| right.find(marker))
        .min()
        .unwrap_or(right.len());
        let destination = right[..destination_end].trim().to_string();
        if destination.is_empty() {
            return None;
        }
        if !is_obs_transfer_endpoint(&source) || !is_obs_transfer_endpoint(&destination) {
            return None;
        }
        let message = ["success message", "warn message", "error message"]
            .into_iter()
            .find_map(|label| bracket_value(right, label))
            .filter(|value| !value.is_empty());
        let status = if report_status == ObsTransferRecordStatus::Succeeded
            && message
                .as_deref()
                .is_some_and(|value| value.to_ascii_lowercase().contains("skip"))
        {
            ObsTransferRecordStatus::Skipped
        } else {
            report_status
        };
        let name = transfer_record_name(&destination, &source);
        Some(ObsTransferRecord {
            timestamp,
            source,
            destination,
            name,
            bytes: Some(bytes),
            status,
            message,
        })
    }

    fn is_obs_transfer_endpoint(value: &str) -> bool {
        value.starts_with("s3://")
            || (cfg!(unix) && value.starts_with('/'))
            || value.starts_with("\\\\")
            || value
                .as_bytes()
                .get(1)
                .is_some_and(|separator| *separator == b':')
    }

    fn parse_obs_report_timestamp(value: &str) -> Option<DateTime<Utc>> {
        let normalized = value
            .strip_suffix("ZZ")
            .map_or_else(|| value.to_string(), |value| format!("{value}Z"));
        DateTime::parse_from_rfc3339(&normalized)
            .ok()
            .map(|value| value.with_timezone(&Utc))
    }

    fn parse_obs_report_size(value: &str) -> Option<u64> {
        let value = value.trim();
        let unit_index = value.find(|character: char| character.is_ascii_alphabetic())?;
        let number = value[..unit_index].trim().parse::<f64>().ok()?;
        if !number.is_finite() || number < 0.0 {
            return None;
        }
        let multiplier = match value[unit_index..].trim().to_ascii_uppercase().as_str() {
            "B" => 1_f64,
            "KB" => 1024_f64,
            "MB" => 1024_f64.powi(2),
            "GB" => 1024_f64.powi(3),
            "TB" => 1024_f64.powi(4),
            _ => return None,
        };
        let bytes = number * multiplier;
        (bytes <= u64::MAX as f64).then(|| bytes.round() as u64)
    }

    fn is_obs_report_digest(value: &str) -> bool {
        value.eq_ignore_ascii_case("n/a")
            || (value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
    }

    fn bracket_value(value: &str, label: &str) -> Option<String> {
        let raw = raw_bracket_value(value, label)?;
        let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut characters = compact.chars();
        let message = characters.by_ref().take(2_048).collect::<String>();
        Some(if characters.next().is_some() {
            format!("{message}…")
        } else {
            message
        })
    }

    fn raw_bracket_value<'a>(value: &'a str, label: &str) -> Option<&'a str> {
        let start = value.find(&format!("{label} ["))? + label.len() + 2;
        let end = value[start..].find(']')? + start;
        Some(&value[start..end])
    }

    fn is_obsutil_progress_refresh(line: &str) -> bool {
        let line = line.trim();
        let Some(end) = line
            .strip_prefix('[')
            .and_then(|value| value.find(']'))
            .map(|index| index + 1)
        else {
            return false;
        };
        let bar = &line[1..end];
        if bar.is_empty()
            || !bar
                .chars()
                .all(|character| matches!(character, '>' | '-' | '_' | '=' | ' '))
        {
            return false;
        }
        let remainder = line[end + 1..].trim_start();
        let mut tokens = remainder.split_whitespace();
        let Some(percent_token) = tokens.next() else {
            return false;
        };
        let Some(percent) = percent_token.strip_suffix('%') else {
            return false;
        };
        if percent.parse::<f64>().is_err() {
            return false;
        }
        let mut has_progress_pair = false;
        let mut has_progress_marker = false;
        for token in tokens {
            if matches!(token, "?" | "?/s") {
                continue;
            }
            if token
                .strip_prefix("tps:")
                .and_then(|value| value.parse::<f64>().ok())
                .is_some()
            {
                has_progress_marker = true;
                continue;
            }
            if let Some(rate) = token.strip_suffix("/s") {
                if rate.parse::<f64>().is_ok()
                    || parse_obs_size_token(rate).is_some()
                    || is_obsutil_progress_number(rate)
                {
                    continue;
                }
            }
            if let Some((left, right)) = token.split_once('/') {
                let is_pair = matches!(
                    (parse_obs_count_token(left), parse_obs_count_token(right)),
                    (Some(_), Some(_))
                ) || matches!(
                    (parse_obs_size_token(left), parse_obs_size_token(right)),
                    (Some(_), Some(_))
                ) || (is_obsutil_progress_number(left)
                    && is_obsutil_progress_number(right));
                if is_pair {
                    has_progress_pair = true;
                    continue;
                }
            }
            if token.ends_with('s') && token[..token.len() - 1].parse::<f64>().is_ok() {
                continue;
            }
            return false;
        }
        has_progress_pair || has_progress_marker
    }

    fn is_obsutil_progress_number(value: &str) -> bool {
        let value = value.trim();
        let Some(unit_index) = value.find(|character: char| character.is_ascii_alphabetic()) else {
            return value.parse::<f64>().is_ok();
        };
        let number = value[..unit_index].trim();
        if number.parse::<f64>().is_err() {
            return false;
        }
        matches!(
            value[unit_index..].to_ascii_uppercase().as_str(),
            "B" | "K" | "KB" | "M" | "MB" | "G" | "GB" | "T" | "TB"
        )
    }

    fn stable_obsutil_output(value: &str) -> String {
        value
            .split(['\r', '\n'])
            .map(str::trim)
            .filter(|line| !line.is_empty() && !is_obsutil_progress_refresh(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn transfer_record_name(destination: &str, source: &str) -> String {
        [destination, source]
            .into_iter()
            .find_map(|value| {
                value
                    .trim_end_matches(['/', '\\'])
                    .rsplit(['/', '\\'])
                    .next()
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| destination.to_string())
    }

    pub fn obsutil_output_summary(output: &CommandOutput) -> Option<String> {
        let stderr = stable_obsutil_output(&output.stderr_tail);
        let stdout = stable_obsutil_output(&output.stdout_tail);
        let value = match (stderr.is_empty(), stdout.is_empty()) {
            (true, true) => return None,
            (false, true) => stderr,
            (true, false) => stdout,
            (false, false) => format!("{stderr} | {stdout}"),
        };
        let compact = value.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut characters = compact.chars();
        let summary = characters.by_ref().take(2048).collect::<String>();
        Some(if characters.next().is_some() {
            format!("{summary}…")
        } else {
            summary
        })
    }

    pub fn ensure_obsutil_success(output: &CommandOutput) -> Result<()> {
        if output.cancelled || output.timed_out || output.exit_code == Some(0) {
            return output.ensure_success();
        }
        let exit = obsutil_exit_description(output);
        let normalized =
            format!("{}\n{}", output.stdout_tail, output.stderr_tail).to_ascii_lowercase();
        if contains_status_code(&normalized, 404)
            || normalized.contains("nosuchkey")
            || normalized.contains("nosuchbucket")
        {
            return Err(FileToolsError::NotFound(format!(
                "OBS resource was not found ({exit})"
            )));
        }
        if contains_status_code(&normalized, 401)
            || contains_status_code(&normalized, 403)
            || normalized.contains("accessdenied")
            || normalized.contains("invalidaccesskeyid")
            || normalized.contains("expiredtoken")
        {
            return Err(FileToolsError::ObsAccessDenied(format!(
                "credentials or bucket permissions were rejected ({exit})"
            )));
        }
        if contains_status_code(&normalized, 429)
            || (500..=599).any(|status| contains_status_code(&normalized, status))
            || normalized.contains("throttl")
        {
            return Err(FileToolsError::ObsServiceError(format!(
                "the OBS service is temporarily unavailable ({exit})"
            )));
        }
        let detail = obsutil_output_summary(output)
            .map_or_else(String::new, |summary| format!(": {summary}"));
        Err(FileToolsError::Internal(format!(
            "obsutil exited {exit}{detail}"
        )))
    }

    fn contains_status_code(value: &str, expected: u16) -> bool {
        value.lines().any(|line| {
            ["http status code", "status code", "status"]
                .into_iter()
                .any(|marker| {
                    let mut remaining = line;
                    while let Some(index) = remaining.find(marker) {
                        let tail = &remaining[index + marker.len()..];
                        if parse_status_code(tail) == Some(expected) {
                            return true;
                        }
                        remaining = tail.get(1..).unwrap_or_default();
                    }
                    false
                })
        })
    }

    fn parse_status_code(value: &str) -> Option<u16> {
        let value = value.trim_start_matches(|character: char| {
            character.is_whitespace() || matches!(character, ':' | '=' | '[' | '(' | '{')
        });
        let digits = value
            .chars()
            .take_while(char::is_ascii_digit)
            .take(4)
            .collect::<String>();
        if digits.len() != 3 {
            return None;
        }
        digits.parse().ok()
    }

    pub fn ensure_obsutil_task_success(
        request: &TaskRequest,
        output: &CommandOutput,
    ) -> Result<Option<u64>> {
        ensure_obsutil_success(output)?;
        let exit = obsutil_exit_description(output);
        let detail = obsutil_output_summary(output)
            .map_or_else(String::new, |summary| format!(": {summary}"));
        if obsutil_confirmation_prompt_detected(output) {
            return Err(FileToolsError::Internal(format!(
            "obsutil {:?} exited {exit} without running because interactive confirmation was unavailable{detail}",
            request.operation
        )));
        }
        let succeeded_count =
            parse_succeeded_count(&format!("{}\n{}", output.stdout_tail, output.stderr_tail));
        if !request.dry_run && is_obs_write_operation(request.operation) {
            if obsutil_no_task_detected(output) {
                return Err(FileToolsError::Internal(format!(
                    "obsutil {:?} exited {exit} without executing any task{detail}",
                    request.operation
                )));
            }
            if succeeded_count.unwrap_or(0) == 0 && obsutil_zero_succeeded_bytes_detected(output) {
                return Err(FileToolsError::Internal(format!(
                    "obsutil {:?} exited {exit} with zero successful objects{detail}",
                    request.operation
                )));
            }
        }
        Ok(succeeded_count)
    }

    fn obsutil_exit_description(output: &CommandOutput) -> String {
        output.exit_code.map_or_else(
            || "without an exit code".to_string(),
            |code| format!("with code {code}"),
        )
    }

    const fn is_obs_write_operation(operation: OperationKind) -> bool {
        matches!(
            operation,
            OperationKind::Copy
                | OperationKind::Sync
                | OperationKind::Move
                | OperationKind::Rename
                | OperationKind::Delete
        )
    }

    fn obsutil_zero_succeeded_bytes_detected(output: &CommandOutput) -> bool {
        format!("{}\n{}", output.stdout_tail, output.stderr_tail)
            .lines()
            .filter_map(|line| {
                let normalized = line.to_ascii_lowercase();
                normalized.find("succeed bytes").map(|index| {
                    normalized[index + "succeed bytes".len()..]
                        .trim_start_matches([' ', ':', '='])
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .trim_end_matches(',')
                        .to_string()
                })
            })
            .any(|value| matches!(value.as_str(), "0" | "0b" | "0.0b"))
    }

    fn parse_count(output: &str, markers: &[&str]) -> Option<u64> {
        let normalized = output.to_ascii_lowercase();
        for marker in markers {
            if let Some(index) = normalized.find(marker) {
                let tail = &output[index + marker.len()..];
                let digits: String = tail
                    .chars()
                    .skip_while(|character| !character.is_ascii_digit())
                    .take_while(|character| character.is_ascii_digit() || *character == ',')
                    .filter(|character| *character != ',')
                    .collect();
                if !digits.is_empty() {
                    return digits.parse().ok();
                }
            }
        }
        None
    }

    pub const fn failed_count_improved(previous: Option<u64>, current: u64) -> bool {
        match previous {
            Some(previous) => current < previous,
            None => true,
        }
    }

    pub fn classify_obsutil_version(output: &str) -> ObsutilVersionStatus {
        let version = parse_obsutil_version(output);
        match version.as_deref() {
        Some(version) if VALIDATED_OBSUTIL_VERSIONS.contains(&version) => ObsutilVersionStatus {
            version: Some(version.to_string()),
            compatibility: ObsutilCompatibility::Compatible,
            message: format!("obsutil {version} is validated for this FileTools release"),
        },
        Some(version)
            if version
                .split('.')
                .next()
                .and_then(|major| major.parse::<u64>().ok())
                == Some(SUPPORTED_OBSUTIL_MAJOR) =>
        {
            ObsutilVersionStatus {
                version: Some(version.to_string()),
                compatibility: ObsutilCompatibility::Warning,
                message: format!(
                    "obsutil {version} uses supported major version {SUPPORTED_OBSUTIL_MAJOR} but is not yet validated for this FileTools release"
                ),
            }
        }
        Some(version) => ObsutilVersionStatus {
            version: Some(version.to_string()),
            compatibility: ObsutilCompatibility::Incompatible,
            message: format!(
                "obsutil {version} is incompatible; required major version is {SUPPORTED_OBSUTIL_MAJOR}"
            ),
        },
        None => ObsutilVersionStatus {
            version: None,
            compatibility: ObsutilCompatibility::Warning,
            message: "obsutil version output is unknown; execution is allowed with a warning".into(),
        },
    }
    }

    fn parse_obsutil_version(output: &str) -> Option<String> {
        output.lines().find_map(|line| {
            let lowercase = line.to_ascii_lowercase();
            let index = lowercase.find("obsutil version")?;
            let suffix = &line[index + "obsutil version".len()..];
            let start = suffix.find(|character: char| character.is_ascii_digit())?;
            let version = suffix[start..]
                .chars()
                .take_while(|character| character.is_ascii_digit() || *character == '.')
                .collect::<String>()
                .trim_end_matches('.')
                .to_string();
            (!version.is_empty()).then_some(version)
        })
    }

    impl ObsCommandPlanner {
        pub fn new(executable: impl Into<PathBuf>, timeout: Duration) -> Result<Self> {
            if timeout.is_zero() {
                return Err(FileToolsError::BadRequest(
                    "obsutil timeout must be positive".into(),
                ));
            }
            Ok(Self {
                executable: executable.into(),
                timeout,
                profile_config: None,
                profile_default_args: Vec::new(),
            })
        }

        pub fn with_external_profile(
            mut self,
            config: impl Into<PathBuf>,
            default_args: Vec<String>,
        ) -> Result<Self> {
            let config = config.into();
            if !config.is_absolute() {
                return Err(FileToolsError::BadRequest(
                    "external OBS config path must be absolute".into(),
                ));
            }
            let metadata = fs::metadata(&config).map_err(|_| {
                FileToolsError::BadRequest(format!(
                    "external OBS config must be a readable regular file: {}",
                    config.display()
                ))
            })?;
            if !metadata.is_file() || fs::File::open(&config).is_err() {
                return Err(FileToolsError::BadRequest(format!(
                    "external OBS config must be a readable regular file: {}",
                    config.display()
                )));
            }
            validate_profile_args(&default_args)?;
            self.profile_config = Some(config);
            self.profile_default_args = default_args;
            Ok(self)
        }

        pub fn with_profile_defaults(mut self, default_args: Vec<String>) -> Result<Self> {
            validate_profile_args(&default_args)?;
            self.profile_default_args = default_args;
            Ok(self)
        }

        pub fn plan_with_concurrency(
            &self,
            request: &TaskRequest,
            task_jobs: usize,
            part_concurrency: usize,
        ) -> Result<CommandPlan> {
            let mut request = request.clone();
            request
                .options
                .insert("task_jobs".into(), serde_json::json!(task_jobs));
            request.options.insert(
                "part_concurrency".into(),
                serde_json::json!(part_concurrency),
            );
            self.plan(&request)
        }

        pub fn plan(&self, request: &TaskRequest) -> Result<CommandPlan> {
            validate_task_request(request)?;
            if !request.source.as_ref().is_some_and(StorageLocation::is_obs)
                && !request
                    .destination
                    .as_ref()
                    .is_some_and(StorageLocation::is_obs)
            {
                return Err(FileToolsError::UnsupportedTransfer(
                    "obsutil planning requires at least one OBS location".into(),
                ));
            }
            let statistics_exact_object = request.operation == OperationKind::Statistics
                && matches!(
                    request.source.as_ref(),
                    Some(StorageLocation::Obs { location, .. }) if !location.is_prefix()
                );
            let statistics_aggregate = request.operation == OperationKind::Statistics
                && bool_option(&request.options, "aggregate_size", false)?;
            let mut args = match request.operation {
                OperationKind::Copy => binary_args("cp", request)?,
                OperationKind::Sync => binary_args("sync", request)?,
                OperationKind::Move | OperationKind::Rename => binary_args("mv", request)?,
                OperationKind::Delete => unary_args("rm", request)?,
                OperationKind::List => unary_args("ls", request)?,
                OperationKind::Statistics if statistics_exact_object => {
                    unary_args("stat", request)?
                }
                OperationKind::Statistics => unary_args("ls", request)?,
                OperationKind::Cleanup => unary_args("ls", request)?,
                OperationKind::Read | OperationKind::Mkdir => {
                    return Err(FileToolsError::UnsupportedTransfer(
                        "operation has no approved obsutil mapping".into(),
                    ));
                }
            };
            let options = options_from_request(request)?;
            let mut owned_keys = BTreeSet::new();
            for key in [
                "-r",
                "-f",
                "-dryRun",
                "-vlength",
                "-vmd5",
                "-j",
                "-p",
                "-u",
                "-include",
                "-exclude",
                "-d",
                "-du",
                "-flat",
                "-limit",
                "-marker",
                "-bf",
                "-config",
                "-disableDirObject",
            ] {
                owned_keys.insert(key.to_string());
            }
            if matches!(
                request.operation,
                OperationKind::List | OperationKind::Statistics | OperationKind::Cleanup
            ) {
                for key in OBS_LIST_OUTPUT_SHAPING_KEYS {
                    owned_keys.insert(key.to_string());
                }
            }
            if matches!(
                request.operation,
                OperationKind::Copy
                    | OperationKind::Sync
                    | OperationKind::Move
                    | OperationKind::Rename
                    | OperationKind::Delete
            ) {
                owned_keys.insert("-fr".into());
                owned_keys.insert("-o".into());
                owned_keys.insert("-cpd".into());
                owned_keys.insert("-recover".into());
                owned_keys.insert("-encoding-type".into());
            }
            if matches!(
                request.operation,
                OperationKind::Copy
                    | OperationKind::Sync
                    | OperationKind::Move
                    | OperationKind::Rename
            ) {
                // Keep transfer report paths machine-decodable. Delete owns this
                // option without appending it because recursive rm sends encoded
                // keys through the batch-delete request body.
                args.push("-encoding-type=url".into());
            }
            if request.recursive
                && !matches!(
                    request.operation,
                    OperationKind::Statistics | OperationKind::Cleanup
                )
                && request.operation != OperationKind::Sync
            {
                args.push("-r".into());
            }
            if is_local_to_obs_recursive_copy(request) {
                args.push("-flat".into());
                args.push("-disableDirObject".into());
            }
            if request.recursive
                && matches!(request.operation, OperationKind::Copy | OperationKind::Move)
                && request.source.as_ref().is_some_and(StorageLocation::is_obs)
                && request
                    .destination
                    .as_ref()
                    .is_some_and(StorageLocation::is_obs)
            {
                args.push("-flat".into());
            }
            if !request.dry_run
                && matches!(
                    request.operation,
                    OperationKind::Copy
                        | OperationKind::Move
                        | OperationKind::Rename
                        | OperationKind::Delete
                )
            {
                args.push("-f".into());
            }
            if request.dry_run
                && matches!(
                    request.operation,
                    OperationKind::Copy
                        | OperationKind::Sync
                        | OperationKind::Move
                        | OperationKind::Rename
                        | OperationKind::Delete
                )
            {
                args.push("-dryRun".into());
            }
            if matches!(request.operation, OperationKind::Sync) {
                append_sync_options(&mut args, &mut owned_keys, request, &options)?;
            }
            if matches!(
                request.operation,
                OperationKind::Copy | OperationKind::Move | OperationKind::Rename
            ) {
                append_transfer_concurrency_options(&mut args, request, &options)?;
            }
            if request.operation == OperationKind::Delete && request.recursive {
                append_delete_concurrency_options(&mut args, &options)?;
            }
            if !statistics_exact_object
                && matches!(
                    request.operation,
                    OperationKind::List | OperationKind::Statistics | OperationKind::Cleanup
                )
            {
                append_list_options(&mut args, &mut owned_keys, request)?;
            }
            if matches!(request.operation, OperationKind::Statistics) {
                args.push("-bf=raw".into());
                if statistics_aggregate {
                    args.push("-du".into());
                    args.push("-limit=0".into());
                } else if !statistics_exact_object && !request.options.contains_key("limit") {
                    args.push("-limit=1000".into());
                }
            }
            let mut plan = self.finish_plan(args, owned_keys);
            if !statistics_exact_object
                && matches!(
                    request.operation,
                    OperationKind::List | OperationKind::Statistics | OperationKind::Cleanup
                )
            {
                plan.output_capture_bytes = Some(OBS_LIST_OUTPUT_CAPTURE_BYTES);
            }
            Ok(plan)
        }

        pub fn plan_root_list(&self, limit: usize, marker: Option<&str>) -> Result<CommandPlan> {
            if !(1..=1_000).contains(&limit) {
                return Err(FileToolsError::BadRequest(
                    "OBS browse limit must be between 1 and 1000".into(),
                ));
            }
            let mut owned_keys = BTreeSet::from([
                "-d".to_string(),
                "-limit".to_string(),
                "-marker".to_string(),
                "-config".to_string(),
            ]);
            for key in OBS_LIST_OUTPUT_SHAPING_KEYS {
                owned_keys.insert(key.to_string());
            }
            let mut args = vec!["ls".into(), format!("-limit={limit}")];
            if let Some(marker) = marker {
                validate_browse_marker(marker)?;
                args.push(format!("-marker={marker}"));
            }
            let mut plan = self.finish_plan(args, owned_keys);
            plan.output_capture_bytes = Some(OBS_LIST_OUTPUT_CAPTURE_BYTES);
            Ok(plan)
        }

        fn finish_plan(
            &self,
            mut args: Vec<String>,
            mut owned_keys: BTreeSet<String>,
        ) -> CommandPlan {
            if let Some(config) = &self.profile_config {
                args.push(format!("-config={}", config.display()));
            }
            for argument in &self.profile_default_args {
                let key = option_key(argument);
                if !owned_keys.contains(key) {
                    args.push(argument.clone());
                    owned_keys.insert(key.to_string());
                }
            }
            let mut plan = CommandPlan::new(&self.executable, self.timeout);
            plan.args = args;
            plan
        }
    }

    fn append_list_options(
        args: &mut Vec<String>,
        owned_keys: &mut BTreeSet<String>,
        request: &TaskRequest,
    ) -> Result<()> {
        if bool_option(&request.options, "current_level", false)? {
            args.push("-d".into());
            owned_keys.insert("-d".into());
        }
        if let Some(limit) = optional_usize_option(&request.options, "limit")? {
            if !(1..=1_000).contains(&limit) {
                return Err(FileToolsError::BadRequest(
                    "OBS browse limit must be between 1 and 1000".into(),
                ));
            }
            args.push(format!("-limit={limit}"));
            owned_keys.insert("-limit".into());
        }
        if let Some(marker) = optional_string_option(&request.options, "marker")? {
            validate_browse_marker(&marker)?;
            args.push(format!("-marker={marker}"));
            owned_keys.insert("-marker".into());
        }
        Ok(())
    }

    fn validate_browse_marker(marker: &str) -> Result<()> {
        if marker.is_empty() || marker.len() > 8_192 || marker.chars().any(char::is_control) {
            Err(FileToolsError::BadRequest(
                "invalid OBS browse marker".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn binary_args(command: &str, request: &TaskRequest) -> Result<Vec<String>> {
        Ok(vec![
            command.into(),
            location_string(source(request)?),
            location_string(destination(request)?),
        ])
    }

    fn unary_args(command: &str, request: &TaskRequest) -> Result<Vec<String>> {
        Ok(vec![command.into(), location_string(source(request)?)])
    }

    fn is_obs_to_obs(request: &TaskRequest) -> bool {
        request.source.as_ref().is_some_and(StorageLocation::is_obs)
            && request
                .destination
                .as_ref()
                .is_some_and(StorageLocation::is_obs)
    }

    fn is_local_to_obs_recursive_copy(request: &TaskRequest) -> bool {
        request.operation == OperationKind::Copy
            && request.recursive
            && request
                .source
                .as_ref()
                .is_some_and(StorageLocation::is_local)
            && request
                .destination
                .as_ref()
                .is_some_and(StorageLocation::is_obs)
    }

    fn append_sync_options(
        args: &mut Vec<String>,
        owned_keys: &mut BTreeSet<String>,
        request: &TaskRequest,
        options: &ObsCommandOptions,
    ) -> Result<()> {
        validate_bounded("task_jobs", options.task_jobs, 16)?;
        validate_bounded("part_concurrency", options.part_concurrency, 16)?;
        if options.verify_length {
            args.push("-vlength".into());
        }
        let obs_to_obs = is_obs_to_obs(request);
        let verify_md5 = options.verify_md5.unwrap_or(!obs_to_obs);
        if verify_md5 && obs_to_obs {
            return Err(FileToolsError::ObsVerificationUnsupported(
                "same-bucket OBS sync does not enable -vmd5 without cross-region metadata support"
                    .into(),
            ));
        }
        if verify_md5 {
            args.push("-vmd5".into());
        }
        args.push(format!("-j={}", options.task_jobs));
        args.push(format!("-p={}", options.part_concurrency));
        if options.update_only {
            args.push("-u".into());
        }
        append_patterns(args, owned_keys, "-include", &options.include)?;
        append_patterns(args, owned_keys, "-exclude", &options.exclude)?;
        Ok(())
    }

    fn append_transfer_concurrency_options(
        args: &mut Vec<String>,
        request: &TaskRequest,
        options: &ObsCommandOptions,
    ) -> Result<()> {
        validate_bounded("task_jobs", options.task_jobs, 16)?;
        validate_bounded("part_concurrency", options.part_concurrency, 16)?;
        if request.recursive {
            args.push(format!("-j={}", options.task_jobs));
        }
        args.push(format!("-p={}", options.part_concurrency));
        Ok(())
    }

    fn append_delete_concurrency_options(
        args: &mut Vec<String>,
        options: &ObsCommandOptions,
    ) -> Result<()> {
        validate_bounded("task_jobs", options.task_jobs, 16)?;
        args.push(format!("-j={}", options.task_jobs));
        Ok(())
    }

    fn options_from_request(request: &TaskRequest) -> Result<ObsCommandOptions> {
        let mut options = ObsCommandOptions::default();
        options.verify_length = bool_option(&request.options, "verify_length", true)?;
        options.verify_md5 = optional_bool_option(&request.options, "verify_md5")?;
        options.update_only = bool_option(&request.options, "update_only", false)?;
        options.task_jobs = usize_option(&request.options, "task_jobs", options.task_jobs)?;
        options.part_concurrency = usize_option(
            &request.options,
            "part_concurrency",
            options.part_concurrency,
        )?;
        options.include = string_list_option(&request.options, "include")?;
        options.exclude = string_list_option(&request.options, "exclude")?;
        Ok(options)
    }

    fn source(request: &TaskRequest) -> Result<&StorageLocation> {
        request
            .source
            .as_ref()
            .ok_or_else(|| FileToolsError::BadRequest("source is required".into()))
    }

    fn destination(request: &TaskRequest) -> Result<&StorageLocation> {
        request
            .destination
            .as_ref()
            .ok_or_else(|| FileToolsError::BadRequest("destination is required".into()))
    }

    fn location_string(location: &StorageLocation) -> String {
        match location {
            StorageLocation::Local { location } => external_obsutil_path(location.path()),
            StorageLocation::Obs { location, .. } => location.normalized(),
        }
    }

    pub fn external_obsutil_path(path: &Path) -> String {
        let rendered = path.display().to_string();
        #[cfg(windows)]
        {
            if let Some(path) = rendered.strip_prefix(r"\\?\UNC\") {
                return format!(r"\\{path}");
            }
            if let Some(path) = rendered.strip_prefix(r"\\?\") {
                return path.to_string();
            }
        }
        rendered
    }

    fn append_patterns(
        args: &mut Vec<String>,
        owned_keys: &mut BTreeSet<String>,
        option: &str,
        patterns: &[String],
    ) -> Result<()> {
        for pattern in patterns {
            if pattern.is_empty() || pattern.len() > 4096 || pattern.chars().any(char::is_control) {
                return Err(FileToolsError::BadRequest(format!(
                    "invalid {option} pattern"
                )));
            }
            args.push(format!("{option}={pattern}"));
            owned_keys.insert(option.to_string());
        }
        Ok(())
    }

    fn option_key(argument: &str) -> &str {
        argument.split_once('=').map_or(argument, |(key, _)| key)
    }

    fn validate_bounded(name: &str, value: usize, maximum: usize) -> Result<()> {
        if !(1..=maximum).contains(&value) {
            Err(FileToolsError::BadRequest(format!(
                "{name} must be between 1 and {maximum}"
            )))
        } else {
            Ok(())
        }
    }

    fn bool_option(
        options: &std::collections::BTreeMap<String, Value>,
        key: &str,
        default: bool,
    ) -> Result<bool> {
        options
            .get(key)
            .map(|value| {
                value
                    .as_bool()
                    .ok_or_else(|| FileToolsError::BadRequest(format!("{key} must be a boolean")))
            })
            .transpose()
            .map(|value| value.unwrap_or(default))
    }

    fn optional_bool_option(
        options: &std::collections::BTreeMap<String, Value>,
        key: &str,
    ) -> Result<Option<bool>> {
        options
            .get(key)
            .map(|value| {
                value
                    .as_bool()
                    .ok_or_else(|| FileToolsError::BadRequest(format!("{key} must be a boolean")))
            })
            .transpose()
    }

    fn usize_option(
        options: &std::collections::BTreeMap<String, Value>,
        key: &str,
        default: usize,
    ) -> Result<usize> {
        options
            .get(key)
            .map(|value| {
                value
                    .as_u64()
                    .and_then(|value| usize::try_from(value).ok())
                    .ok_or_else(|| {
                        FileToolsError::BadRequest(format!("{key} must be a positive integer"))
                    })
            })
            .transpose()
            .map(|value| value.unwrap_or(default))
    }

    fn optional_usize_option(
        values: &std::collections::BTreeMap<String, Value>,
        key: &str,
    ) -> Result<Option<usize>> {
        values
            .get(key)
            .map(|value| {
                value
                    .as_u64()
                    .and_then(|number| usize::try_from(number).ok())
                    .ok_or_else(|| FileToolsError::BadRequest(format!("{key} must be an integer")))
            })
            .transpose()
    }

    fn optional_string_option(
        values: &std::collections::BTreeMap<String, Value>,
        key: &str,
    ) -> Result<Option<String>> {
        values
            .get(key)
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| FileToolsError::BadRequest(format!("{key} must be a string")))
            })
            .transpose()
    }

    pub fn parse_obs_list_output(
        profile_id: uuid::Uuid,
        requested: Option<&crate::paths::ObsLocation>,
        output: &CommandOutput,
    ) -> Result<ObsBrowseResult> {
        ensure_obsutil_success(output)?;
        let mut section = None;
        let mut entries = BTreeMap::<String, ObsEntry>::new();
        let mut next_marker = None;
        let mut pending_object = None;
        for raw_line in output.stdout_tail.lines() {
            let line = raw_line.trim();
            let normalized = line.to_ascii_lowercase();
            if normalized == "folder list:" {
                pending_object = None;
                section = Some(ObsEntryKind::Directory);
                continue;
            }
            if normalized == "object list:" {
                pending_object = None;
                section = Some(ObsEntryKind::Object);
                continue;
            }
            if let Some(marker) = line
                .split_once(':')
                .filter(|(label, _)| label.trim().eq_ignore_ascii_case("next marker"))
                .map(|(_, marker)| marker.trim())
                .filter(|marker| !marker.is_empty())
            {
                pending_object = None;
                next_marker = Some(marker.to_string());
                continue;
            }
            let Some(location_start) = normalized.find("s3://") else {
                if line.is_empty() {
                    continue;
                }
                if let Some(location) = pending_object.as_ref() {
                    if let Some(bytes) = parse_obs_continuation_size(line) {
                        if let Some(entry) = entries.get_mut(location) {
                            entry.bytes = Some(bytes);
                        }
                        pending_object = None;
                    }
                }
                continue;
            };
            pending_object = None;
            let metadata_before = &line[..location_start];
            let (location, metadata_after) =
                parse_obs_location_with_metadata(line, location_start)?;
            if let Some(boundary) = requested {
                if !boundary.contains(&location) {
                    return Err(FileToolsError::ObsBoundaryConflict(format!(
                        "{} escapes {}",
                        location, boundary
                    )));
                }
            }
            let kind = if requested.is_none() {
                ObsEntryKind::Bucket
            } else if section == Some(ObsEntryKind::Directory) || location.is_prefix() {
                ObsEntryKind::Directory
            } else {
                ObsEntryKind::Object
            };
            let rendered = location.normalized();
            let name = match kind {
                ObsEntryKind::Bucket => location.bucket().to_string(),
                ObsEntryKind::Directory | ObsEntryKind::Object => location
                    .key()
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or(location.bucket())
                    .to_string(),
            };
            let bytes = if kind == ObsEntryKind::Object {
                parse_obs_metadata_size(metadata_before)
                    .or_else(|| parse_obs_metadata_size(metadata_after))
            } else {
                None
            };
            entries.insert(
                rendered.clone(),
                ObsEntry {
                    cleanup_candidate: is_obs_cleanup_candidate(kind, &name),
                    name,
                    location: rendered.clone(),
                    kind,
                    bytes,
                },
            );
            if kind == ObsEntryKind::Object && bytes.is_none() {
                pending_object = Some(rendered);
            }
        }
        let mut entries = entries.into_values().collect::<Vec<_>>();
        entries.sort_by(|left, right| {
            entry_kind_rank(left.kind)
                .cmp(&entry_kind_rank(right.kind))
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
        Ok(ObsBrowseResult {
            profile_id,
            location: requested.map(crate::paths::ObsLocation::normalized),
            entries,
            next_marker,
        })
    }

    fn parse_obs_du_line(line: &str) -> Option<u64> {
        let normalized = line.to_ascii_lowercase();
        for marker in [" size:", " is:"] {
            let Some(index) = normalized.find(marker) else {
                continue;
            };
            let value = &line[index + marker.len()..];
            let value = value.split_once(", cost").map_or(value, |(size, _)| size);
            if let Some(bytes) = parse_obs_metadata_size(value) {
                return Some(bytes);
            }
        }
        None
    }

    fn parse_obs_location_with_metadata(
        line: &str,
        location_start: usize,
    ) -> Result<(crate::paths::ObsLocation, &str)> {
        let suffix = &line[location_start..];
        for (index, character) in suffix.char_indices() {
            if index == 0 || (!character.is_whitespace() && !matches!(character, ',' | ';')) {
                continue;
            }
            let token = suffix[..index].trim_end_matches([',', ';']).trim_end();
            let Ok(location) = crate::paths::ObsLocation::parse(token) else {
                continue;
            };
            if looks_like_obs_metadata(&suffix[index..]) {
                return Ok((location, &suffix[index..]));
            }
        }
        let token = suffix.trim().trim_end_matches([',', ';']);
        let location = crate::paths::ObsLocation::parse(token)
            .or_else(|_| crate::paths::ObsLocation::parse(&format!("{token}/")))?;
        Ok((location, ""))
    }

    fn looks_like_obs_metadata(metadata: &str) -> bool {
        let metadata = metadata.trim_start_matches(|character: char| {
            character.is_whitespace() || matches!(character, ',' | ';' | '|')
        });
        let tokens = metadata
            .split(|character: char| {
                character.is_whitespace() || matches!(character, ',' | ';' | '|')
            })
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        let Some(first) = tokens.first() else {
            return false;
        };
        parse_obs_size_token(first).is_some()
            || tokens
                .get(1)
                .and_then(|unit| parse_obs_size_token(&format!("{first}{unit}")))
                .is_some()
            || first.eq_ignore_ascii_case("size")
            || first.eq_ignore_ascii_case("size:")
            || looks_like_obs_timestamp(first)
                && (parse_obs_timestamp_size(&tokens).is_some()
                    || tokens.iter().skip(1).any(|token| {
                        token.contains('/')
                            || matches!(
                                token.to_ascii_uppercase().as_str(),
                                "STANDARD" | "WARM" | "COLD" | "DEEP_ARCHIVE"
                            )
                    }))
    }

    fn looks_like_obs_timestamp(value: &str) -> bool {
        let bytes = value.as_bytes();
        bytes.len() >= 10
            && bytes[0..4].iter().all(u8::is_ascii_digit)
            && bytes[4] == b'-'
            && bytes[5..7].iter().all(u8::is_ascii_digit)
            && bytes[7] == b'-'
            && bytes[8..10].iter().all(u8::is_ascii_digit)
    }

    fn parse_obs_metadata_size(metadata: &str) -> Option<u64> {
        let tokens = metadata
            .split(|character: char| {
                character.is_whitespace() || matches!(character, ',' | ';' | '|')
            })
            .filter(|token| !token.is_empty())
            .collect::<Vec<_>>();
        if tokens
            .first()
            .is_some_and(|value| looks_like_obs_timestamp(value))
        {
            return parse_obs_timestamp_size(&tokens);
        }
        for (index, token) in tokens.iter().enumerate() {
            if let Some(size) = parse_obs_size_token(token) {
                return Some(size);
            }
            let Some(unit) = tokens.get(index + 1) else {
                continue;
            };
            if let Some(size) = parse_obs_size_token(&format!("{token}{unit}")) {
                return Some(size);
            }
        }
        None
    }

    fn parse_obs_timestamp_size(tokens: &[&str]) -> Option<u64> {
        tokens
            .get(1)
            .and_then(|value| parse_obs_size_token(value))
            .or_else(|| {
                tokens
                    .get(1)
                    .zip(tokens.get(2))
                    .and_then(|(value, unit)| parse_obs_size_token(&format!("{value}{unit}")))
            })
    }

    fn parse_obs_continuation_size(metadata: &str) -> Option<u64> {
        if let Some((label, value)) = metadata.split_once(':') {
            if label.trim().eq_ignore_ascii_case("size") {
                return parse_obs_metadata_size(value);
            }
        }
        let tokens = metadata.split_whitespace().collect::<Vec<_>>();
        if tokens
            .first()
            .is_some_and(|value| looks_like_obs_timestamp(value))
        {
            return parse_obs_timestamp_size(&tokens);
        }
        match tokens.as_slice() {
            [value] => parse_obs_size_token(value),
            [value, unit] => parse_obs_size_token(&format!("{value}{unit}")),
            _ => None,
        }
    }

    fn parse_obs_count_token(value: &str) -> Option<u64> {
        if value.chars().any(char::is_alphabetic) {
            return None;
        }
        let value =
            value.trim_matches(|character: char| !character.is_ascii_digit() && character != ',');
        (!value.is_empty())
            .then(|| value.replace(',', "").parse::<u64>().ok())
            .flatten()
    }

    fn is_obs_compact_count_token(value: &str) -> bool {
        let value = value.trim().trim_matches([',', ';', '[', ']', ':']);
        let Some((number, suffix)) = value.split_at_checked(value.len().saturating_sub(1)) else {
            return false;
        };
        matches!(suffix.to_ascii_uppercase().as_str(), "K" | "M" | "G" | "T")
            && number.replace(',', "").parse::<f64>().is_ok_and(|value| {
                value.is_finite()
                    && value >= 0.0
                    && number.chars().any(|character| character.is_ascii_digit())
            })
    }

    fn parse_obs_size_token(value: &str) -> Option<u64> {
        let value = value.trim().trim_matches(['[', ']', ':']);
        let value = value.rsplit(['=', ':']).next().unwrap_or(value);
        let value = value.trim_matches([',', ';']);
        if value.is_empty() {
            return None;
        }
        if let Ok(bytes) = value.replace(',', "").parse::<u64>() {
            return Some(bytes);
        }
        let unit_index = value.find(|character: char| character.is_ascii_alphabetic())?;
        let number = value[..unit_index]
            .trim()
            .replace(',', "")
            .parse::<f64>()
            .ok()?;
        if !number.is_finite() || number < 0.0 {
            return None;
        }
        let multiplier = match value[unit_index..].trim().to_ascii_uppercase().as_str() {
            "B" => 1_f64,
            "KB" => 1024_f64,
            "MB" => 1024_f64.powi(2),
            "GB" => 1024_f64.powi(3),
            "TB" => 1024_f64.powi(4),
            _ => return None,
        };
        let bytes = number * multiplier;
        (bytes <= u64::MAX as f64).then(|| bytes.round() as u64)
    }

    fn entry_kind_rank(kind: ObsEntryKind) -> u8 {
        match kind {
            ObsEntryKind::Bucket => 0,
            ObsEntryKind::Directory => 1,
            ObsEntryKind::Object => 2,
        }
    }

    fn string_list_option(
        options: &std::collections::BTreeMap<String, Value>,
        key: &str,
    ) -> Result<Vec<String>> {
        match options.get(key) {
            None => Ok(Vec::new()),
            Some(Value::String(value)) => Ok(vec![value.clone()]),
            Some(Value::Array(values)) => values
                .iter()
                .map(|value| {
                    value.as_str().map(str::to_string).ok_or_else(|| {
                        FileToolsError::BadRequest(format!("{key} must contain strings"))
                    })
                })
                .collect(),
            Some(_) => Err(FileToolsError::BadRequest(format!(
                "{key} must be a string or string array"
            ))),
        }
    }

    pub fn obsutil_confirmation_prompt_detected(output: &CommandOutput) -> bool {
        let normalized =
            format!("{}\n{}", output.stdout_tail, output.stderr_tail).to_ascii_lowercase();
        normalized.contains("please input (y/n)")
            || (normalized.contains("to confirm")
                && normalized.contains("an error occurred when input")
                && normalized.contains("eof"))
    }

    pub fn obsutil_no_task_detected(output: &CommandOutput) -> bool {
        format!("{}\n{}", output.stdout_tail, output.stderr_tail)
            .to_ascii_lowercase()
            .contains("no task to run")
    }

    #[cfg(test)]
    mod tests {
        #[cfg(windows)]
        use super::external_obsutil_path;
        use super::{
            is_obsutil_progress_refresh, obsutil_output_summary, plan_obs_folder_split, ObsEntry,
            ObsEntryKind,
        };
        use crate::execution::CommandOutput;
        #[cfg(windows)]
        use std::path::Path;

        fn output(stdout_tail: &str, stderr_tail: &str) -> CommandOutput {
            CommandOutput {
                exit_code: Some(8),
                stdout_tail: stdout_tail.to_string(),
                stderr_tail: stderr_tail.to_string(),
                timed_out: false,
                cancelled: false,
            }
        }

        #[test]
        fn obsutil_summary_drops_carriage_return_progress_refreshes() {
            assert!(is_obsutil_progress_refresh(
                "[>____] 0.43% tps:0.00 ?/s 5/2.20K 10.53MB/2.41GB ?"
            ));
            let summary = obsutil_output_summary(&output(
            "[>____] 0.43% tps:0.00 ?/s 5/2.20K 10.53MB/2.41GB ?\r[-->__] 4.66% tps:5.00 46.24MB/s 13/2.20K 115.28MB/2.41GB 50s\rFailed count: 3",
            "",
        ))
        .expect("stable diagnostics should remain");

            assert_eq!(summary, "Failed count: 3");
        }

        #[test]
        fn obsutil_summary_keeps_non_progress_diagnostics() {
            let summary = obsutil_output_summary(&output(
                "[>____] 0.43% tps:0.00 ?/s permission denied while opening report",
                "service unavailable: retry later",
            ))
            .expect("diagnostics should remain");

            assert_eq!(
            summary,
            "service unavailable: retry later | [>____] 0.43% tps:0.00 ?/s permission denied while opening report"
        );
        }

        fn object(location: &str) -> ObsEntry {
            object_with_bytes(location, Some(1))
        }

        fn object_with_bytes(location: &str, bytes: Option<u64>) -> ObsEntry {
            ObsEntry {
                name: location.rsplit('/').next().unwrap_or_default().to_string(),
                location: location.to_string(),
                kind: ObsEntryKind::Object,
                bytes,
                cleanup_candidate: false,
            }
        }

        #[test]
        fn split_plan_sorts_groups_and_skips_existing_generated_folders() {
            let profile_id = uuid::Uuid::new_v4();
            let result = plan_obs_folder_split(
                profile_id,
                "s3://bucket/source/",
                2,
                None,
                vec![
                    object("s3://bucket/source/z.txt"),
                    object("s3://bucket/source/source1/already.txt"),
                    object("s3://bucket/source/a.txt"),
                    object("s3://bucket/source/source1/already.txt"),
                    object("s3://bucket/source/m.txt"),
                ],
            )
            .expect("valid split plan");
            assert_eq!(result.folder_prefix, "source");
            assert_eq!(result.object_count, 3);
            assert_eq!(result.folder_count, 2);
            assert_eq!(result.generated_objects_skipped, 1);
            assert_eq!(result.mappings[0].source, "s3://bucket/source/a.txt");
            assert_eq!(
                result.mappings[0].destination,
                "s3://bucket/source/source1/a.txt"
            );
            assert_eq!(result.mappings[1].group, 1);
            assert_eq!(result.mappings[2].group, 2);
        }

        #[test]
        fn split_plan_deduplicates_objects_repeated_across_pages() {
            let mut builder =
                super::ObsSplitPlanBuilder::new("s3://bucket/source/", 2, Some("part")).unwrap();
            for entry in [
                object("s3://bucket/source/a.txt"),
                object("s3://bucket/source/b.txt"),
            ] {
                builder.push(entry).unwrap();
            }
            for entry in [
                object("s3://bucket/source/a.txt"),
                object("s3://bucket/source/c.txt"),
            ] {
                builder.push(entry).unwrap();
            }

            let result = builder.finish(uuid::Uuid::new_v4());
            assert_eq!(result.object_count, 3);
            assert_eq!(result.folder_count, 2);
            assert_eq!(result.mappings.len(), 3);
            assert_eq!(
                result
                    .mappings
                    .iter()
                    .map(|mapping| mapping.source.as_str())
                    .collect::<std::collections::BTreeSet<_>>()
                    .len(),
                3
            );
        }

        #[test]
        fn split_plan_rejects_conflicting_duplicate_sizes() {
            for location in [
                "s3://bucket/source/a.txt",
                "s3://bucket/source/part1/already.txt",
            ] {
                let mut builder =
                    super::ObsSplitPlanBuilder::new("s3://bucket/source/", 2, Some("part"))
                        .unwrap();
                builder.push(object_with_bytes(location, Some(1))).unwrap();

                let error = builder
                    .push(object_with_bytes(location, Some(2)))
                    .unwrap_err();
                assert!(matches!(
                    error,
                    crate::error::FileToolsError::ObsServiceError(_)
                ));
            }
        }

        #[test]
        fn split_plan_excludes_directory_markers_returned_as_objects() {
            let result = plan_obs_folder_split(
                uuid::Uuid::new_v4(),
                "s3://bucket/source/",
                2,
                Some("part"),
                vec![
                    object("s3://bucket/source/empty/"),
                    object("s3://bucket/source/file.txt"),
                ],
            )
            .unwrap();

            assert_eq!(result.object_count, 1);
            assert_eq!(result.folder_count, 1);
            assert_eq!(result.mappings.len(), 1);
            assert_eq!(result.mappings[0].source, "s3://bucket/source/file.txt");
        }

        #[test]
        fn split_plan_bounds_generated_object_identity_tracking() {
            let entries = (0..=super::MAX_OBS_SPLIT_PLAN_ITEMS)
                .map(|index| object(&format!("s3://bucket/source/part{index}/already.txt")))
                .collect::<Vec<_>>();
            let result = plan_obs_folder_split(
                uuid::Uuid::new_v4(),
                "s3://bucket/source/",
                100,
                Some("part"),
                entries,
            )
            .unwrap();

            assert!(result.truncated);
            assert_eq!(result.object_count, 0);
            assert_eq!(
                result.generated_objects_skipped,
                (super::MAX_OBS_SPLIT_PLAN_ITEMS + 1) as u64
            );
            assert!(result.mappings.is_empty());
        }

        #[test]
        fn split_plan_shares_identity_capacity_and_freezes_mixed_counts() {
            let ordinary_count = super::MAX_OBS_SPLIT_PLAN_ITEMS - 6;
            let mut builder =
                super::ObsSplitPlanBuilder::new("s3://bucket/source/", 100, Some("part")).unwrap();
            for index in 0..ordinary_count {
                builder
                    .push(object(&format!("s3://bucket/source/{index:04}.txt")))
                    .unwrap();
            }
            for index in 0..7 {
                builder
                    .push(object(&format!(
                        "s3://bucket/source/part{index}/already.txt"
                    )))
                    .unwrap();
            }

            builder.push(object("s3://bucket/source/0000.txt")).unwrap();
            builder
                .push(object("s3://bucket/source/later.txt"))
                .unwrap();
            builder
                .push(object("s3://bucket/source/part0/already.txt"))
                .unwrap();
            builder
                .push(object("s3://bucket/source/part8/already.txt"))
                .unwrap();

            let result = builder.finish(uuid::Uuid::new_v4());
            assert!(result.truncated);
            assert_eq!(result.object_count, ordinary_count as u64);
            assert_eq!(result.folder_count, ((ordinary_count - 1) / 100 + 1) as u64);
            assert_eq!(result.generated_objects_skipped, 7);
            assert_eq!(result.mappings.len(), 32);
        }

        #[test]
        fn split_plan_rejects_root_invalid_size_and_folder_prefix() {
            let object = vec![object("s3://bucket/source/a")];
            assert!(plan_obs_folder_split(
                uuid::Uuid::new_v4(),
                "s3://bucket/",
                1,
                None,
                object.clone()
            )
            .is_err());
            assert!(plan_obs_folder_split(
                uuid::Uuid::new_v4(),
                "s3://bucket/source/",
                0,
                None,
                object.clone()
            )
            .is_err());
            assert!(plan_obs_folder_split(
                uuid::Uuid::new_v4(),
                "s3://bucket/source/",
                1,
                Some("bad/name"),
                object
            )
            .is_err());
        }

        #[test]
        fn split_plan_marks_large_results_and_keeps_bounded_preview() {
            let mut entries = (0..=super::MAX_OBS_SPLIT_PLAN_ITEMS)
                .map(|index| object(&format!("s3://bucket/source/{index:04}.txt")))
                .collect::<Vec<_>>();
            entries.push(object("s3://bucket/source/0000.txt"));
            entries.extend(
                (super::MAX_OBS_SPLIT_PLAN_ITEMS + 1..=super::MAX_OBS_SPLIT_PLAN_ITEMS + 100)
                    .map(|index| object(&format!("s3://bucket/source/{index:04}.txt"))),
            );
            entries.push(object("s3://bucket/source/part1/already.txt"));
            entries.push(object("s3://bucket/source/part1/already.txt"));
            let result = plan_obs_folder_split(
                uuid::Uuid::new_v4(),
                "s3://bucket/source/",
                100,
                Some("part"),
                entries,
            )
            .expect("valid large split plan");
            assert!(result.truncated);
            assert_eq!(
                result.object_count,
                (super::MAX_OBS_SPLIT_PLAN_ITEMS + 1) as u64
            );
            assert_eq!(result.generated_objects_skipped, 0);
            assert_eq!(result.mappings.len(), 32);
            assert!(result
                .mappings
                .windows(2)
                .all(|pair| pair[0].source < pair[1].source));
            assert_eq!(
                result
                    .mappings
                    .iter()
                    .map(|mapping| mapping.source.as_str())
                    .collect::<std::collections::BTreeSet<_>>()
                    .len(),
                32
            );
        }

        #[cfg(windows)]
        #[test]
        fn external_cli_paths_remove_windows_verbatim_prefixes() {
            assert_eq!(
                external_obsutil_path(Path::new(r"\\?\D:\data\source")),
                r"D:\data\source"
            );
            assert_eq!(
                external_obsutil_path(Path::new(r"\\?\UNC\server\share\source")),
                r"\\server\share\source"
            );
        }
    }
}

#[cfg(any(test, debug_assertions))]
pub use legacy::*;
