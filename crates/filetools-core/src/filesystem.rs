use crate::{
    error::{FileToolsError, Result},
    execution::Cancellation,
    paths::{is_reparse_or_symlink, LocalLocation, LocalRoot},
    statistics::Statistics,
};
use chrono::{DateTime, Utc};
use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;
use walkdir::WalkDir;

const COPY_BUFFER_BYTES: usize = 1024 * 1024;
const MAX_READ_BYTES: u64 = 20 * 1024 * 1024;
pub const DEFAULT_LOCAL_COPY_SEGMENT_ENTRIES: usize = 10_000;
pub const MAX_LOCAL_COPY_SEGMENT_ENTRIES: usize = 50_000;
const MAX_REPARSE_SKIP_DETAILS: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReparseSkip {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalEntry {
    pub path: PathBuf,
    pub relative_path: PathBuf,
    pub is_directory: bool,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalOperationOutcome {
    pub statistics: Statistics,
    pub entries: Vec<LocalEntry>,
    pub reparse_skips: Vec<ReparseSkip>,
    #[serde(default)]
    pub pipeline: LocalCopyPipelineMetrics,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalCopyStatus {
    Succeeded,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalCopyRecord {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub relative_path: PathBuf,
    pub bytes: u64,
    pub status: LocalCopyStatus,
    pub completed_at: DateTime<Utc>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalCopyWorkItem {
    pub relative_path: PathBuf,
    pub bytes: u64,
    pub modified_unix_millis: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalCopyPipelineLimits {
    pub segment_entries: usize,
}

impl Default for LocalCopyPipelineLimits {
    fn default() -> Self {
        Self {
            segment_entries: DEFAULT_LOCAL_COPY_SEGMENT_ENTRIES,
        }
    }
}

impl LocalCopyPipelineLimits {
    fn validate(self) -> Result<Self> {
        if !(1..=MAX_LOCAL_COPY_SEGMENT_ENTRIES).contains(&self.segment_entries) {
            return Err(FileToolsError::BadRequest(format!(
                "local copy segment entries must be between 1 and {MAX_LOCAL_COPY_SEGMENT_ENTRIES}"
            )));
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalCopyPipelineMetrics {
    pub sealed_work_segments: u64,
    pub committed_result_segments: u64,
    pub work_segment_high_water: usize,
    pub job_queue_high_water: usize,
    pub result_buffer_high_water: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalCopyCapacityPlan {
    pub total_entries: u64,
    pub segment_count: u64,
    pub segment_entries: usize,
    pub estimated_peak_bytes: u64,
}

impl LocalCopyCapacityPlan {
    pub fn project(
        total_entries: u64,
        average_path_bytes: usize,
        limits: LocalCopyPipelineLimits,
        copy_workers: usize,
    ) -> Result<Self> {
        let limits = limits.validate()?;
        if copy_workers == 0 {
            return Err(FileToolsError::BadRequest(
                "copy worker count must be positive".into(),
            ));
        }
        let segment_entries = u64::try_from(limits.segment_entries)
            .map_err(|_| FileToolsError::BadRequest("segment entry bound is too large".into()))?;
        let segment_count = total_entries
            .checked_add(segment_entries - 1)
            .ok_or_else(|| FileToolsError::BadRequest("capacity plan overflow".into()))?
            / segment_entries;
        let path_storage = average_path_bytes
            .checked_mul(7)
            .and_then(|value| value.checked_add(512))
            .and_then(|value| value.checked_mul(limits.segment_entries))
            .ok_or_else(|| {
                FileToolsError::BadRequest("capacity memory estimate overflow".into())
            })?;
        let worker_buffers = COPY_BUFFER_BYTES
            .checked_mul(copy_workers)
            .and_then(|value| value.checked_mul(2))
            .ok_or_else(|| FileToolsError::BadRequest("worker memory estimate overflow".into()))?;
        let estimated_peak_bytes =
            u64::try_from(path_storage.saturating_add(worker_buffers)).unwrap_or(u64::MAX);
        Ok(Self {
            total_entries,
            segment_count,
            segment_entries: limits.segment_entries,
            estimated_peak_bytes,
        })
    }
}

pub trait LocalCopyPipelineSink: Sync {
    fn before_segment(&self, _segment_sequence: u64) -> Result<()> {
        Ok(())
    }

    fn seal_work_segment(&self, segment_sequence: u64, entries: &[LocalCopyWorkItem])
        -> Result<()>;

    fn commit_result_segment(
        &self,
        segment_sequence: u64,
        records: &[LocalCopyRecord],
        aggregate_delta: &Statistics,
    ) -> Result<()>;
}

pub trait LocalCopyCompletedFilter {
    fn should_skip(&self, relative_path: &Path, metadata: &fs::Metadata) -> Result<bool>;
}

impl<F> LocalCopyCompletedFilter for F
where
    F: Fn(&Path, &fs::Metadata) -> Result<bool>,
{
    fn should_skip(&self, relative_path: &Path, metadata: &fs::Metadata) -> Result<bool> {
        self(relative_path, metadata)
    }
}

pub type LocalCopyProgressCallback<'a> = dyn FnMut(&Statistics) -> Result<()> + 'a;

pub struct LocalCopyOptions<'a> {
    pub source_root: &'a LocalRoot,
    pub source: &'a Path,
    pub destination_root: &'a LocalRoot,
    pub destination: &'a Path,
    pub copy_workers: usize,
    pub hash_workers: usize,
    pub cancellation: &'a dyn Cancellation,
    pub reporter: &'a (dyn Fn(LocalCopyRecord) -> Result<()> + Sync),
    /// Runs on the discovery thread; checkpoint commits remain independent.
    pub on_progress: Option<&'a mut LocalCopyProgressCallback<'a>>,
    pub pipeline_limits: LocalCopyPipelineLimits,
    pub pipeline_sink: Option<&'a dyn LocalCopyPipelineSink>,
    pub initial_statistics: Statistics,
    pub skip_completed: Option<&'a dyn LocalCopyCompletedFilter>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionStatistics {
    pub count: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalStatisticsOutcome {
    pub path: PathBuf,
    pub scanned_roots: u64,
    pub files: u64,
    pub directories: u64,
    pub bytes: u64,
    pub duration_ms: u64,
    pub access_errors: u64,
    pub reparse_skips: u64,
    pub extensions: BTreeMap<String, ExtensionStatistics>,
}

impl LocalStatisticsOutcome {
    fn merge_subtree(&mut self, other: Self) {
        self.files = self.files.saturating_add(other.files);
        self.directories = self.directories.saturating_add(other.directories);
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.access_errors = self.access_errors.saturating_add(other.access_errors);
        self.reparse_skips = self.reparse_skips.saturating_add(other.reparse_skips);
        for (extension, stats) in other.extensions {
            let total = self.extensions.entry(extension).or_default();
            total.count = total.count.saturating_add(stats.count);
            total.bytes = total.bytes.saturating_add(stats.bytes);
        }
    }

    pub fn task_statistics(&self) -> Statistics {
        let mut statistics = Statistics {
            discovered: self.files,
            processed: self.files,
            bytes: self.bytes,
            total_bytes: self.bytes,
            duration_ms: self.duration_ms,
            directories: self.directories,
            reparse_skips: self.reparse_skips,
            extensions: self
                .extensions
                .iter()
                .map(|(extension, value)| (extension.clone(), value.count))
                .collect(),
            ..Statistics::default()
        };
        statistics.recalculate_speed();
        statistics
    }
}

#[derive(Debug, Clone)]
pub struct LocalFileService {
    root: LocalRoot,
}

impl LocalFileService {
    pub fn new(root: LocalRoot) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &LocalRoot {
        &self.root
    }

    pub fn stat(&self, path: impl AsRef<Path>) -> Result<LocalEntry> {
        let location = self.root.resolve_existing(path)?;
        let metadata = fs::metadata(location.path())?;
        Ok(local_entry(&location, &metadata))
    }

    pub fn statistics(
        &self,
        path: impl AsRef<Path>,
        cancellation: &dyn Cancellation,
    ) -> Result<LocalStatisticsOutcome> {
        self.statistics_scoped(path, true, cancellation)
    }

    pub fn statistics_scoped(
        &self,
        path: impl AsRef<Path>,
        recursive: bool,
        cancellation: &dyn Cancellation,
    ) -> Result<LocalStatisticsOutcome> {
        self.statistics_with_workers(path, recursive, 1, cancellation)
    }

    pub fn statistics_with_workers(
        &self,
        path: impl AsRef<Path>,
        recursive: bool,
        workers: usize,
        cancellation: &dyn Cancellation,
    ) -> Result<LocalStatisticsOutcome> {
        if !(1..=64).contains(&workers) {
            return Err(FileToolsError::BadRequest(
                "invalid statistics worker count".into(),
            ));
        }
        cancellation.check()?;
        let location = self.root.resolve_existing(path)?;
        let started = std::time::Instant::now();
        let metadata = fs::symlink_metadata(location.path())?;
        let mut outcome = LocalStatisticsOutcome {
            path: location.path().to_path_buf(),
            scanned_roots: 1,
            ..Default::default()
        };
        if metadata.is_file() {
            record_statistics_file(location.path(), metadata.len(), &mut outcome);
            outcome.duration_ms = duration_millis(started.elapsed());
            return Ok(outcome);
        }
        if !metadata.is_dir() {
            return Err(FileToolsError::BadRequest(
                "statistics path must be a regular file or directory".into(),
            ));
        }

        // Split at directory boundaries. The caller scans inline if the queue
        // fills, so neither memory nor the number of workers scales with files.
        let workers = if recursive { workers } else { 1 };
        let (sender, receiver) = mpsc::sync_channel::<PathBuf>(workers);
        let receiver = Mutex::new(receiver);
        std::thread::scope(|scope| -> Result<()> {
            let mut handles = Vec::new();
            let scan = scan_statistics_tree(
                location.path(),
                recursive,
                cancellation,
                &mut outcome,
                &mut |directory| {
                    if workers == 1 {
                        return Ok(false);
                    }
                    if handles.len() < workers - 1 {
                        let handle =
                            std::thread::Builder::new().spawn_scoped(scope, || -> Result<_> {
                                let mut totals = LocalStatisticsOutcome::default();
                                loop {
                                    let Ok(path) = receiver.lock().recv() else {
                                        break;
                                    };
                                    cancellation.check()?;
                                    // The directory may have changed while queued. Check
                                    // every ancestor again before opening a new walk root.
                                    match self.root.resolve_existing(&path) {
                                        Ok(_) => {}
                                        Err(FileToolsError::SymlinkEscape(_)) => {
                                            totals.reparse_skips += 1;
                                            continue;
                                        }
                                        Err(_) => {
                                            totals.access_errors += 1;
                                            continue;
                                        }
                                    }
                                    scan_statistics_tree(
                                        &path,
                                        true,
                                        cancellation,
                                        &mut totals,
                                        &mut |_| Ok(false),
                                    )?;
                                }
                                Ok(totals)
                            })?;
                        handles.push(handle);
                    }
                    Ok(sender.try_send(directory.to_path_buf()).is_ok())
                },
            );
            drop(sender);
            scan?;
            for handle in handles {
                let totals = handle
                    .join()
                    .map_err(|_| FileToolsError::Internal("statistics worker panicked".into()))??;
                outcome.merge_subtree(totals);
            }
            cancellation.check()
        })?;
        outcome.duration_ms = duration_millis(started.elapsed());
        Ok(outcome)
    }

    pub fn list(
        &self,
        path: impl AsRef<Path>,
        recursive: bool,
        limit: usize,
    ) -> Result<LocalOperationOutcome> {
        if limit == 0 {
            return Err(FileToolsError::BadRequest(
                "list limit must be positive".into(),
            ));
        }
        let location = self.root.resolve_existing(path)?;
        if !fs::metadata(location.path())?.is_dir() {
            return Err(FileToolsError::BadRequest(
                "list path must be a directory".into(),
            ));
        }
        self.list_resolved(&location, recursive, limit, None)
    }

    pub fn list_copy_source(
        source_root: &LocalRoot,
        source: impl AsRef<Path>,
        destination_root: &LocalRoot,
        destination: impl AsRef<Path>,
        limit: usize,
    ) -> Result<LocalOperationOutcome> {
        Self::list_copy_source_scoped(
            source_root,
            source,
            destination_root,
            destination,
            true,
            limit,
        )
    }

    pub fn list_copy_source_scoped(
        source_root: &LocalRoot,
        source: impl AsRef<Path>,
        destination_root: &LocalRoot,
        destination: impl AsRef<Path>,
        recursive: bool,
        limit: usize,
    ) -> Result<LocalOperationOutcome> {
        if limit == 0 {
            return Err(FileToolsError::BadRequest(
                "list limit must be positive".into(),
            ));
        }
        let boundary = resolve_local_copy_boundary(
            source_root,
            source.as_ref(),
            destination_root,
            destination.as_ref(),
        )?;
        if !fs::metadata(boundary.source.path())?.is_dir() {
            return Err(FileToolsError::BadRequest(
                "copy source listing requires a directory".into(),
            ));
        }
        if boundary.destination.path().exists() && !boundary.destination.path().is_dir() {
            return Err(FileToolsError::TargetConflict(
                boundary.destination.path().display().to_string(),
            ));
        }
        Self::new(source_root.clone()).list_resolved_with_scan_budget(
            &boundary.source,
            recursive,
            limit,
            boundary.excluded_destination.as_deref(),
            Some(limit),
        )
    }

    /// Metadata-only preview; directories and skipped links also consume the budget.
    pub fn list_sample(
        &self,
        path: impl AsRef<Path>,
        limit: usize,
    ) -> Result<LocalOperationOutcome> {
        self.list_sample_scoped(path, true, limit)
    }

    pub fn list_sample_scoped(
        &self,
        path: impl AsRef<Path>,
        recursive: bool,
        limit: usize,
    ) -> Result<LocalOperationOutcome> {
        if limit == 0 {
            return Err(FileToolsError::BadRequest(
                "sample limit must be positive".into(),
            ));
        }
        let location = self.root.resolve_existing(path)?;
        if !fs::metadata(location.path())?.is_dir() {
            return Err(FileToolsError::BadRequest(
                "sample path must be a directory".into(),
            ));
        }
        self.list_resolved_with_scan_budget(&location, recursive, limit, None, Some(limit))
    }

    pub fn scan_files_in_segments(
        &self,
        path: impl AsRef<Path>,
        cancellation: &dyn Cancellation,
        limits: LocalCopyPipelineLimits,
        on_segment: &mut dyn FnMut(u64, &[LocalCopyWorkItem]) -> Result<()>,
    ) -> Result<Statistics> {
        let limits = limits.validate()?;
        cancellation.check()?;
        let location = self.root.resolve_existing(path)?;

        let mut statistics = Statistics::default();
        let mut segment = Vec::with_capacity(limits.segment_entries);
        let mut segment_sequence = 0_u64;
        let mut walker = WalkDir::new(location.path())
            .follow_links(false)
            .follow_root_links(false)
            .into_iter();
        loop {
            cancellation.check()?;
            let Some(entry) = walker.next() else { break };
            let entry = entry.map_err(|error| FileToolsError::Io(error.into()))?;
            let metadata = entry
                .metadata()
                .map_err(|error| FileToolsError::Io(error.into()))?;
            let reparse = is_reparse_or_symlink(&metadata);
            if entry.depth() == 0 {
                if reparse {
                    return Err(FileToolsError::SymlinkEscape(
                        entry.path().display().to_string(),
                    ));
                }
                if !metadata.is_dir() {
                    return Err(FileToolsError::BadRequest(
                        "segmented file scan requires a directory".into(),
                    ));
                }
                continue;
            }
            if reparse {
                if entry.file_type().is_dir() && !entry.path_is_symlink() {
                    walker.skip_current_dir();
                }
                statistics.reparse_skips = statistics.reparse_skips.saturating_add(1);
                continue;
            }
            if metadata.is_dir() {
                let directory = self.root.resolve_existing(entry.path())?;
                if !location.contains(&directory) {
                    return Err(FileToolsError::LocalBoundaryConflict(
                        directory.path().display().to_string(),
                    ));
                }
                statistics.directories = statistics.directories.saturating_add(1);
                continue;
            }
            if !metadata.is_file() {
                continue;
            }

            let (resolved, metadata) = self.root.inspect_walked_file(entry.path())?;
            let relative_path = resolved
                .strip_prefix(location.path())
                .map_err(|_| FileToolsError::LocalBoundaryConflict(resolved.display().to_string()))?
                .to_path_buf();
            segment.push(LocalCopyWorkItem {
                relative_path,
                bytes: metadata.len(),
                modified_unix_millis: modified_unix_millis(&metadata),
            });
            statistics.discovered = statistics.discovered.saturating_add(1);
            statistics.total_bytes = statistics.total_bytes.saturating_add(metadata.len());

            if segment.len() == limits.segment_entries {
                on_segment(segment_sequence, &segment)?;
                segment.clear();
                segment_sequence = segment_sequence.checked_add(1).ok_or_else(|| {
                    FileToolsError::Internal("file scan segment sequence overflow".into())
                })?;
            }
        }
        if !segment.is_empty() {
            on_segment(segment_sequence, &segment)?;
        }
        Ok(statistics)
    }

    fn list_resolved(
        &self,
        location: &LocalLocation,
        recursive: bool,
        limit: usize,
        excluded_root: Option<&Path>,
    ) -> Result<LocalOperationOutcome> {
        self.list_resolved_with_scan_budget(location, recursive, limit, excluded_root, None)
    }

    fn list_resolved_with_scan_budget(
        &self,
        location: &LocalLocation,
        recursive: bool,
        limit: usize,
        excluded_root: Option<&Path>,
        scan_limit: Option<usize>,
    ) -> Result<LocalOperationOutcome> {
        let mut outcome = LocalOperationOutcome {
            statistics: Statistics::default(),
            entries: Vec::new(),
            reparse_skips: Vec::new(),
            pipeline: LocalCopyPipelineMetrics::default(),
        };
        let depth = if recursive { usize::MAX } else { 1 };
        let mut walker = WalkDir::new(location.path())
            .follow_links(false)
            .follow_root_links(false)
            .min_depth(1)
            .max_depth(depth)
            .into_iter();
        loop {
            if outcome.entries.len() >= limit
                || scan_limit.is_some_and(|limit| {
                    (outcome.entries.len() as u64).saturating_add(outcome.statistics.reparse_skips)
                        >= limit as u64
                })
            {
                break;
            }
            let Some(entry) = walker.next() else { break };
            let entry = entry.map_err(|error| FileToolsError::Io(error.into()))?;
            if path_is_excluded(entry.path(), excluded_root) {
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                continue;
            }
            let metadata = entry
                .metadata()
                .map_err(|error| FileToolsError::Io(error.into()))?;
            if is_reparse_or_symlink(&metadata) {
                if entry.file_type().is_dir() && !entry.path_is_symlink() {
                    walker.skip_current_dir();
                }
                outcome.statistics.reparse_skips =
                    outcome.statistics.reparse_skips.saturating_add(1);
                outcome.reparse_skips.push(ReparseSkip {
                    path: entry.path().to_path_buf(),
                    reason: "symlink, junction, or reparse point skipped".into(),
                });
                continue;
            }
            let resolved = self.root.resolve_existing(entry.path())?;
            let item = local_entry(&resolved, &metadata);
            outcome.statistics.discovered = outcome.statistics.discovered.saturating_add(1);
            outcome.statistics.bytes = outcome.statistics.bytes.saturating_add(item.bytes);
            if item.is_directory {
                outcome.statistics.directories = outcome.statistics.directories.saturating_add(1);
            } else if let Some(extension) = item.path.extension().and_then(|value| value.to_str()) {
                let count = outcome
                    .statistics
                    .extensions
                    .entry(extension.to_ascii_lowercase())
                    .or_default();
                *count = count.saturating_add(1);
            }
            outcome.entries.push(item);
        }
        Ok(outcome)
    }

    pub fn read(&self, path: impl AsRef<Path>, maximum_bytes: Option<u64>) -> Result<Vec<u8>> {
        let location = self.root.resolve_existing(path)?;
        let metadata = fs::metadata(location.path())?;
        if !metadata.is_file() {
            return Err(FileToolsError::BadRequest(
                "read path must be a regular file".into(),
            ));
        }
        let maximum = maximum_bytes.unwrap_or(MAX_READ_BYTES).min(MAX_READ_BYTES);
        if metadata.len() > maximum {
            return Err(FileToolsError::BadRequest(format!(
                "file exceeds read limit of {maximum} bytes"
            )));
        }
        Ok(fs::read(location.path())?)
    }

    pub fn mkdir(&self, path: impl AsRef<Path>) -> Result<()> {
        let location = self.root.resolve_target(path)?;
        reject_root(&location)?;
        if location.path().exists() {
            return Err(FileToolsError::TargetConflict(
                location.path().display().to_string(),
            ));
        }
        fs::create_dir(location.path())?;
        Ok(())
    }

    pub fn copy(
        &self,
        source: impl AsRef<Path>,
        destination: impl AsRef<Path>,
        cancellation: &dyn Cancellation,
    ) -> Result<LocalOperationOutcome> {
        Self::copy_between(&self.root, source, &self.root, destination, cancellation)
    }

    pub fn copy_between(
        source_root: &LocalRoot,
        source: impl AsRef<Path>,
        destination_root: &LocalRoot,
        destination: impl AsRef<Path>,
        cancellation: &dyn Cancellation,
    ) -> Result<LocalOperationOutcome> {
        Self::copy_between_with_workers(
            source_root,
            source,
            destination_root,
            destination,
            1,
            1,
            cancellation,
        )
    }

    pub fn copy_between_with_workers(
        source_root: &LocalRoot,
        source: impl AsRef<Path>,
        destination_root: &LocalRoot,
        destination: impl AsRef<Path>,
        copy_workers: usize,
        hash_workers: usize,
        cancellation: &dyn Cancellation,
    ) -> Result<LocalOperationOutcome> {
        let source = source.as_ref();
        let destination = destination.as_ref();
        Self::copy_between_with_workers_and_reporter(LocalCopyOptions {
            source_root,
            source,
            destination_root,
            destination,
            copy_workers,
            hash_workers,
            cancellation,
            reporter: &|_| Ok(()),
            on_progress: None,
            pipeline_limits: LocalCopyPipelineLimits::default(),
            pipeline_sink: None,
            initial_statistics: Statistics::default(),
            skip_completed: None,
        })
    }

    pub fn copy_between_with_workers_and_reporter(
        options: LocalCopyOptions<'_>,
    ) -> Result<LocalOperationOutcome> {
        Self::copy_between_scoped(options, true)
    }

    pub fn copy_between_scoped(
        options: LocalCopyOptions<'_>,
        recursive: bool,
    ) -> Result<LocalOperationOutcome> {
        let LocalCopyOptions {
            source_root,
            source,
            destination_root,
            destination,
            copy_workers,
            hash_workers,
            cancellation,
            reporter,
            mut on_progress,
            pipeline_limits,
            pipeline_sink,
            initial_statistics,
            skip_completed,
        } = options;
        if copy_workers == 0 || hash_workers == 0 {
            return Err(FileToolsError::BadRequest(
                "copy and hash worker counts must be positive".into(),
            ));
        }
        let pipeline_limits = pipeline_limits.validate()?;
        let boundary =
            resolve_local_copy_boundary(source_root, source, destination_root, destination)?;
        let source = boundary.source;
        let destination = boundary.destination;
        let excluded_destination = boundary.excluded_destination;
        cancellation.check()?;
        let mut outcome = LocalOperationOutcome {
            statistics: initial_statistics,
            entries: Vec::new(),
            reparse_skips: Vec::new(),
            pipeline: LocalCopyPipelineMetrics::default(),
        };
        let started = Instant::now();
        let initial_duration = Duration::from_millis(outcome.statistics.duration_ms);
        let initial_bytes = outcome.statistics.bytes;
        let metadata = fs::metadata(source.path())?;
        if metadata.is_file() {
            if let Some(skip) = skip_completed {
                if skip.should_skip(source.relative_path(), &metadata)? {
                    return Ok(outcome);
                }
            }
            if destination.path().exists() && !destination.path().is_dir() {
                return Err(FileToolsError::TargetConflict(
                    destination.path().display().to_string(),
                ));
            }
            let file_name = source.path().file_name().ok_or_else(|| {
                FileToolsError::BadRequest("copy source file must have a file name".into())
            })?;
            let target = destination_root.resolve_target(destination.path().join(file_name))?;
            if target.path() == source.path() {
                return Err(FileToolsError::TargetConflict(
                    "destination directory resolves to the source file".into(),
                ));
            }
            cancellation.check()?;
            if let Some(sink) = pipeline_sink {
                sink.before_segment(0)?;
            }
            fs::create_dir_all(destination.path())?;
            let hash_gate = HashGate::new(1);
            let bytes = metadata.len();
            outcome.statistics.discovered = outcome.statistics.discovered.saturating_add(1);
            outcome.statistics.total_bytes = outcome.statistics.total_bytes.saturating_add(bytes);
            if let Some(sink) = pipeline_sink {
                sink.seal_work_segment(
                    0,
                    &[LocalCopyWorkItem {
                        relative_path: source.relative_path().to_path_buf(),
                        bytes,
                        modified_unix_millis: modified_unix_millis(&metadata),
                    }],
                )?;
                outcome.pipeline.sealed_work_segments = 1;
                outcome.pipeline.work_segment_high_water = 1;
                outcome.pipeline.job_queue_high_water = 1;
            }
            if let Some(on_progress) = on_progress.as_mut() {
                on_progress(&outcome.statistics)?;
            }
            let mut live_statistics = outcome.statistics.clone();
            let mut last_progress: Option<Instant> = None;
            let result = copy_one(
                source.path(),
                target.path(),
                (bytes, modified_unix_millis(&metadata)),
                &hash_gate,
                cancellation,
                &mut outcome.statistics,
                &mut |bytes| {
                    live_statistics.bytes = live_statistics.bytes.saturating_add(bytes);
                    if last_progress.is_none_or(|last| last.elapsed() >= Duration::from_millis(200))
                    {
                        live_statistics.set_duration(initial_duration + started.elapsed());
                        if let Some(on_progress) = on_progress.as_mut() {
                            on_progress(&live_statistics)?;
                        }
                        last_progress = Some(Instant::now());
                    }
                    Ok(())
                },
            );
            let record = local_copy_record(
                source.path(),
                target.path(),
                source.relative_path(),
                bytes,
                &result,
            );
            if result.is_ok() {
                if let Some(sink) = pipeline_sink {
                    sink.commit_result_segment(
                        0,
                        std::slice::from_ref(&record),
                        &outcome.statistics,
                    )?;
                    outcome.pipeline.committed_result_segments = 1;
                    outcome.pipeline.result_buffer_high_water = 1;
                }
            }
            reporter(record)?;
            result?;
            outcome
                .statistics
                .set_duration(initial_duration + started.elapsed());
            if let Some(on_progress) = on_progress.as_mut() {
                on_progress(&outcome.statistics)?;
            }
            return Ok(outcome);
        }
        if destination.path().exists() && !destination.path().is_dir() {
            return Err(FileToolsError::TargetConflict(
                destination.path().display().to_string(),
            ));
        }
        if let Some(sink) = pipeline_sink {
            sink.before_segment(0)?;
        }
        fs::create_dir_all(destination.path())?;
        let hash_gate = HashGate::new(hash_workers);
        let stopped = AtomicBool::new(false);
        let worker_cancellation = WorkerCancellation {
            external: cancellation,
            stopped: &stopped,
        };
        let queue_capacity = copy_workers
            .saturating_mul(2)
            .min(pipeline_limits.segment_entries)
            .max(1);
        let jobs = LocalCopyQueue::new(queue_capacity);
        let (result_sender, result_receiver) = mpsc::sync_channel(queue_capacity);
        let transferred_bytes = AtomicU64::new(0);
        let mut walker = WalkDir::new(source.path())
            .max_depth(if recursive { usize::MAX } else { 1 })
            .follow_links(false)
            .follow_root_links(false)
            .min_depth(1)
            .into_iter();
        std::thread::scope(|scope| -> Result<()> {
            let mut pipeline = StreamingLocalCopy {
                jobs: &jobs,
                results: result_receiver,
                cancellation,
                stopped: &stopped,
                reporter,
                on_progress,
                sink: pipeline_sink,
                outcome: &mut outcome,
                work: Vec::with_capacity(pipeline_limits.segment_entries),
                records: Vec::with_capacity(pipeline_limits.segment_entries),
                scan_delta: Statistics::default(),
                copied_delta: Statistics::default(),
                outstanding: 0,
                sequence: 0,
                first_error: None,
                last_progress: None,
                last_progress_processed: 0,
                failed: 0,
                transferred_bytes: &transferred_bytes,
                initial_bytes,
                started,
                initial_duration,
            };
            for _ in 0..copy_workers.min(pipeline_limits.segment_entries) {
                let sender = result_sender.clone();
                let jobs = &jobs;
                let hash_gate = &hash_gate;
                let worker_cancellation = &worker_cancellation;
                let transferred_bytes = &transferred_bytes;
                std::thread::Builder::new().spawn_scoped(scope, move || {
                    while let Some(job) = jobs.next() {
                        let mut statistics = Statistics::default();
                        let result = source_root
                            .resolve_existing(&job.source)
                            .and_then(|source| {
                                destination_root.resolve_target(&job.destination).and_then(
                                    |destination| {
                                        copy_one(
                                            source.path(),
                                            destination.path(),
                                            (job.bytes, job.modified_unix_millis),
                                            hash_gate,
                                            worker_cancellation,
                                            &mut statistics,
                                            &mut |bytes| {
                                                transferred_bytes
                                                    .fetch_add(bytes, Ordering::Relaxed);
                                                Ok(())
                                            },
                                        )
                                    },
                                )
                            });
                        let record = local_copy_record(
                            &job.source,
                            &job.destination,
                            &job.relative_path,
                            job.bytes,
                            &result,
                        );
                        if sender
                            .send(LocalCopyResult {
                                record,
                                statistics,
                                error: result.err(),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })?;
            }
            drop(result_sender);
            let mut finalization_failed = false;
            let scan_result = (|| -> Result<()> {
                while let Some(entry) = walker.next() {
                    pipeline.drain_ready()?;
                    pipeline.check_dispatch()?;
                    pipeline.publish_progress(false)?;
                    let entry = entry.map_err(|error| FileToolsError::Io(error.into()))?;
                    if path_is_excluded(entry.path(), excluded_destination.as_deref()) {
                        if entry.file_type().is_dir() {
                            walker.skip_current_dir();
                        }
                        continue;
                    }
                    let metadata = entry
                        .metadata()
                        .map_err(|error| FileToolsError::Io(error.into()))?;
                    let relative = entry.path().strip_prefix(source.path()).map_err(|_| {
                        FileToolsError::LocalBoundaryConflict(entry.path().display().to_string())
                    })?;
                    if is_reparse_or_symlink(&metadata) {
                        if entry.file_type().is_dir() && !entry.path_is_symlink() {
                            walker.skip_current_dir();
                        }
                        pipeline.scan_delta.reparse_skips =
                            pipeline.scan_delta.reparse_skips.saturating_add(1);
                        if pipeline.outcome.reparse_skips.len() < MAX_REPARSE_SKIP_DETAILS {
                            pipeline.outcome.reparse_skips.push(ReparseSkip {
                                path: entry.path().to_path_buf(),
                                reason: "symlink, junction, or reparse point skipped".into(),
                            });
                        }
                    } else if metadata.is_dir() {
                        if !recursive {
                            continue;
                        }
                        source_root.resolve_existing(entry.path())?;
                        let target =
                            destination_root.resolve_target(destination.path().join(relative))?;
                        fs::create_dir_all(target.path())?;
                        pipeline.scan_delta.directories =
                            pipeline.scan_delta.directories.saturating_add(1);
                    } else if metadata.is_file() {
                        let (file, metadata) = source_root.inspect_walked_file(entry.path())?;
                        if let Some(skip) = skip_completed {
                            if skip.should_skip(relative, &metadata)? {
                                continue;
                            }
                        }
                        let target = destination_root
                            .inspect_walked_target(destination.path().join(relative))?;
                        pipeline.submit(LocalCopyJob {
                            source: file,
                            destination: target,
                            relative_path: relative.to_path_buf(),
                            bytes: metadata.len(),
                            modified_unix_millis: modified_unix_millis(&metadata),
                        })?;
                        if pipeline.work.len() == pipeline_limits.segment_entries {
                            if let Err(error) = pipeline.finish_segment() {
                                finalization_failed = true;
                                return Err(error);
                            }
                        }
                    }
                }
                Ok(())
            })();
            if finalization_failed {
                // Results were already drained. Never reseal/recommit a
                // segment whose persistence or final callback failed.
                return scan_result;
            }
            if let Err(error) = scan_result {
                pipeline.stop(error);
            }
            pipeline.finish_segment()
        })?;
        outcome
            .statistics
            .set_duration(initial_duration + started.elapsed());
        Ok(outcome)
    }

    pub fn move_path(&self, source: impl AsRef<Path>, destination: impl AsRef<Path>) -> Result<()> {
        let source = self.root.resolve_existing(source)?;
        let destination = self.root.resolve_target(destination)?;
        reject_root(&source)?;
        reject_root(&destination)?;
        if source.contains(&destination) {
            return Err(FileToolsError::TargetConflict(
                "destination cannot be inside the source".into(),
            ));
        }
        if destination.path().exists() {
            return Err(FileToolsError::TargetConflict(
                destination.path().display().to_string(),
            ));
        }
        fs::rename(source.path(), destination.path())?;
        Ok(())
    }

    pub fn rename(&self, source: impl AsRef<Path>, file_name: &str) -> Result<PathBuf> {
        if file_name.is_empty() || Path::new(file_name).components().count() != 1 {
            return Err(FileToolsError::BadRequest(
                "file_name must be one path component".into(),
            ));
        }
        let source = self.root.resolve_existing(source)?;
        reject_root(&source)?;
        let parent = source.path().parent().ok_or_else(|| {
            FileToolsError::LocalBoundaryConflict(source.path().display().to_string())
        })?;
        let destination = self.root.resolve_target(parent.join(file_name))?;
        if destination.path().exists() {
            return Err(FileToolsError::TargetConflict(
                destination.path().display().to_string(),
            ));
        }
        fs::rename(source.path(), destination.path())?;
        Ok(destination.path().to_path_buf())
    }

    pub fn delete(&self, path: impl AsRef<Path>, recursive: bool) -> Result<()> {
        let location = self.root.resolve_existing(path)?;
        reject_root(&location)?;
        let metadata = fs::metadata(location.path())?;
        if metadata.is_dir() {
            if recursive {
                fs::remove_dir_all(location.path())?;
            } else {
                fs::remove_dir(location.path())?;
            }
        } else {
            fs::remove_file(location.path())?;
        }
        Ok(())
    }
}

struct WorkerCancellation<'a> {
    external: &'a dyn Cancellation,
    stopped: &'a AtomicBool,
}

struct HashGate {
    available: Mutex<usize>,
    ready: Condvar,
}

impl HashGate {
    fn new(workers: usize) -> Self {
        Self {
            available: Mutex::new(workers),
            ready: Condvar::new(),
        }
    }

    fn acquire<'a>(&'a self, cancellation: &dyn Cancellation) -> Result<HashPermit<'a>> {
        let mut available = self.available.lock();
        while *available == 0 {
            cancellation.check()?;
            self.ready
                .wait_for(&mut available, Duration::from_millis(50));
        }
        *available -= 1;
        Ok(HashPermit { gate: self })
    }
}

struct HashPermit<'a> {
    gate: &'a HashGate,
}

impl Drop for HashPermit<'_> {
    fn drop(&mut self) {
        *self.gate.available.lock() += 1;
        self.gate.ready.notify_one();
    }
}

impl Cancellation for WorkerCancellation<'_> {
    fn is_cancelled(&self) -> bool {
        self.external.is_cancelled() || self.stopped.load(Ordering::Acquire)
    }
}

fn local_entry(location: &LocalLocation, metadata: &fs::Metadata) -> LocalEntry {
    LocalEntry {
        path: location.path().to_path_buf(),
        relative_path: location.relative_path().to_path_buf(),
        is_directory: metadata.is_dir(),
        bytes: if metadata.is_file() {
            metadata.len()
        } else {
            0
        },
    }
}

struct LocalCopyJob {
    source: PathBuf,
    destination: PathBuf,
    relative_path: PathBuf,
    bytes: u64,
    modified_unix_millis: Option<i64>,
}

struct LocalCopyQueue {
    state: Mutex<(VecDeque<LocalCopyJob>, bool)>,
    ready: Condvar,
    capacity: usize,
}

impl LocalCopyQueue {
    fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new((VecDeque::with_capacity(capacity), false)),
            ready: Condvar::new(),
            capacity,
        }
    }

    fn next(&self) -> Option<LocalCopyJob> {
        let mut state = self.state.lock();
        loop {
            if let Some(job) = state.0.pop_front() {
                return Some(job);
            }
            if state.1 {
                return None;
            }
            self.ready.wait(&mut state);
        }
    }

    fn close(&self) {
        self.state.lock().1 = true;
        self.ready.notify_all();
    }
}

struct LocalCopyResult {
    record: LocalCopyRecord,
    statistics: Statistics,
    error: Option<FileToolsError>,
}

struct StreamingLocalCopy<'a, 'p> {
    jobs: &'a LocalCopyQueue,
    results: Receiver<LocalCopyResult>,
    cancellation: &'a dyn Cancellation,
    stopped: &'a AtomicBool,
    reporter: &'a (dyn Fn(LocalCopyRecord) -> Result<()> + Sync),
    on_progress: Option<&'p mut LocalCopyProgressCallback<'p>>,
    sink: Option<&'a dyn LocalCopyPipelineSink>,
    outcome: &'a mut LocalOperationOutcome,
    work: Vec<LocalCopyWorkItem>,
    records: Vec<LocalCopyRecord>,
    scan_delta: Statistics,
    copied_delta: Statistics,
    outstanding: usize,
    sequence: u64,
    first_error: Option<FileToolsError>,
    last_progress: Option<Instant>,
    last_progress_processed: u64,
    failed: u64,
    transferred_bytes: &'a AtomicU64,
    initial_bytes: u64,
    started: Instant,
    initial_duration: Duration,
}

impl StreamingLocalCopy<'_, '_> {
    fn stop(&mut self, error: FileToolsError) {
        if self.first_error.is_none() {
            self.first_error = Some(error);
        }
        self.stopped.store(true, Ordering::Release);
    }

    fn check_dispatch(&self) -> Result<()> {
        self.cancellation.check()?;
        if self.stopped.load(Ordering::Acquire) {
            return Err(FileToolsError::Cancelled);
        }
        Ok(())
    }

    fn submit(&mut self, job: LocalCopyJob) -> Result<()> {
        self.drain_ready()?;
        self.check_dispatch()?;
        if self.work.is_empty() {
            if let Some(sink) = self.sink {
                sink.before_segment(self.sequence)?;
            }
        }
        let work = LocalCopyWorkItem {
            relative_path: job.relative_path.clone(),
            bytes: job.bytes,
            modified_unix_millis: job.modified_unix_millis,
        };
        loop {
            self.check_dispatch()?;
            let mut state = self.jobs.state.lock();
            if state.0.len() < self.jobs.capacity {
                state.0.push_back(job);
                self.outcome.pipeline.job_queue_high_water = self
                    .outcome
                    .pipeline
                    .job_queue_high_water
                    .max(state.0.len());
                self.jobs.ready.notify_one();
                break;
            }
            drop(state);
            // Consume results while applying backpressure: workers must never
            // block on a full result channel while discovery waits for a slot.
            self.receive_result()?;
        }
        self.outstanding += 1;
        self.scan_delta.discovered = self.scan_delta.discovered.saturating_add(1);
        self.scan_delta.total_bytes = self.scan_delta.total_bytes.saturating_add(work.bytes);
        self.work.push(work);
        self.outcome.pipeline.work_segment_high_water = self
            .outcome
            .pipeline
            .work_segment_high_water
            .max(self.work.len());
        Ok(())
    }

    fn drain_ready(&mut self) -> Result<()> {
        loop {
            match self.results.try_recv() {
                Ok(result) => self.accept_result(result),
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) if self.outstanding == 0 => return Ok(()),
                Err(TryRecvError::Disconnected) => {
                    return Err(FileToolsError::Internal(
                        "local copy workers disconnected".into(),
                    ));
                }
            }
        }
    }

    fn receive_result(&mut self) -> Result<()> {
        match self.results.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => self.accept_result(result),
            Err(RecvTimeoutError::Timeout) => {
                if self.cancellation.is_cancelled() {
                    self.stop(FileToolsError::Cancelled);
                }
                if let Err(error) = self.publish_progress(false) {
                    self.stop(error);
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(FileToolsError::Internal(
                    "local copy workers disconnected".into(),
                ));
            }
        }
        Ok(())
    }

    fn accept_result(&mut self, result: LocalCopyResult) {
        self.outstanding -= 1;
        if let Some(error) = result.error {
            if error.code() == crate::error::ErrorCode::FtCancelled {
                // Queued jobs drained after cancellation were not failed
                // transfers. Keep them eligible for a later rescan.
                self.stop(error);
                return;
            }
            self.failed = self.failed.saturating_add(1);
            self.stop(error);
        } else {
            self.copied_delta.merge(&result.statistics);
            self.records.push(result.record.clone());
            self.outcome.pipeline.result_buffer_high_water = self
                .outcome
                .pipeline
                .result_buffer_high_water
                .max(self.records.len());
        }
        if let Err(error) = (self.reporter)(result.record) {
            self.stop(error);
        }
        if let Err(error) = self.publish_progress(false) {
            self.stop(error);
        }
    }

    fn publish_progress(&mut self, force: bool) -> Result<()> {
        let processed = self
            .outcome
            .statistics
            .processed
            .saturating_add(self.copied_delta.processed);
        if self.on_progress.is_none()
            || (!force
                && (self.last_progress_processed > 0 || processed == 0)
                && self
                    .last_progress
                    .is_some_and(|last| last.elapsed() < Duration::from_millis(200))
                && processed.saturating_sub(self.last_progress_processed) < 64)
        {
            return Ok(());
        }
        let mut statistics = self.outcome.statistics.clone();
        statistics.merge(&self.scan_delta);
        statistics.merge(&self.copied_delta);
        statistics.failed = statistics.failed.saturating_add(self.failed);
        // Live bytes include in-flight writes; checkpoints retain only committed files.
        statistics.bytes = statistics.bytes.max(
            self.initial_bytes
                .saturating_add(self.transferred_bytes.load(Ordering::Relaxed)),
        );
        statistics.set_duration(self.initial_duration + self.started.elapsed());
        if let Some(on_progress) = self.on_progress.as_mut() {
            on_progress(&statistics)?;
        }
        self.last_progress = Some(Instant::now());
        self.last_progress_processed = statistics.processed;
        Ok(())
    }

    fn finish_segment(&mut self) -> Result<()> {
        // Cancellation stops new work, but all dispatched results are drained.
        // Persist successes even if later traversal or a sibling copy failed.
        while self.outstanding > 0 {
            self.receive_result()?;
        }
        if !self.work.is_empty() || !statistics_is_empty(&self.scan_delta) {
            if let Some(sink) = self.sink {
                if !self.work.is_empty() {
                    sink.seal_work_segment(self.sequence, &self.work)?;
                    self.outcome.pipeline.sealed_work_segments += 1;
                }
            }
            self.records
                .sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
            let mut aggregate = std::mem::take(&mut self.scan_delta);
            // Unfinished jobs must not inflate the resumable aggregate: they
            // will be rediscovered when the checkpoint is resumed.
            aggregate.discovered = self.records.len() as u64;
            aggregate.total_bytes = self
                .records
                .iter()
                .fold(0_u64, |total, record| total.saturating_add(record.bytes));
            aggregate.merge(&std::mem::take(&mut self.copied_delta));
            if !self.records.is_empty() || !statistics_is_empty(&aggregate) {
                if let Some(sink) = self.sink {
                    sink.commit_result_segment(self.sequence, &self.records, &aggregate)?;
                    self.outcome.pipeline.committed_result_segments += 1;
                }
                self.outcome.statistics.merge(&aggregate);
            }
            self.work.clear();
            self.records.clear();
            self.sequence = self.sequence.checked_add(1).ok_or_else(|| {
                FileToolsError::Internal("local copy segment sequence overflow".into())
            })?;
        }
        if let Err(error) = self.publish_progress(true) {
            self.stop(error);
        }
        if let Some(error) = self.first_error.take() {
            return Err(error);
        }
        self.cancellation.check()
    }
}

impl Drop for StreamingLocalCopy<'_, '_> {
    fn drop(&mut self) {
        // Wake idle workers. Dropping the result receiver also releases a
        // worker blocked on send if traversal or a callback unwinds.
        self.stopped.store(true, Ordering::Release);
        self.jobs.close();
    }
}

fn modified_unix_millis(metadata: &fs::Metadata) -> Option<i64> {
    metadata
        .modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .map(|value| value.timestamp_millis())
}

fn statistics_is_empty(statistics: &Statistics) -> bool {
    statistics == &Statistics::default()
}

struct LocalCopyBoundary {
    source: LocalLocation,
    destination: LocalLocation,
    excluded_destination: Option<PathBuf>,
}

fn resolve_local_copy_boundary(
    source_root: &LocalRoot,
    source: &Path,
    destination_root: &LocalRoot,
    destination: &Path,
) -> Result<LocalCopyBoundary> {
    let source = source_root.resolve_existing(source)?;
    let destination = destination_root.resolve_target(destination)?;
    reject_root(&source)?;
    reject_root(&destination)?;
    if source.path() == destination.path() {
        return Err(FileToolsError::TargetConflict(
            "destination cannot be the same as the source".into(),
        ));
    }
    let excluded_destination = destination
        .path()
        .starts_with(source.path())
        .then(|| destination.path().to_path_buf());
    Ok(LocalCopyBoundary {
        source,
        destination,
        excluded_destination,
    })
}

fn path_is_excluded(path: &Path, excluded_root: Option<&Path>) -> bool {
    excluded_root.is_some_and(|excluded_root| path.starts_with(excluded_root))
}

fn reject_root(location: &LocalLocation) -> Result<()> {
    if location.is_root() {
        Err(FileToolsError::LocalBoundaryConflict(
            "selected local root cannot be mutated".into(),
        ))
    } else {
        Ok(())
    }
}

fn copy_one(
    source: &Path,
    destination: &Path,
    expected: (u64, Option<i64>),
    hash_gate: &HashGate,
    cancellation: &dyn Cancellation,
    statistics: &mut Statistics,
    on_activity: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<LocalCopyStatus> {
    cancellation.check()?;
    let source_metadata = fs::symlink_metadata(source)?;
    if !source_metadata.is_file() || is_reparse_or_symlink(&source_metadata) {
        return Err(source_changed(source));
    }
    if (
        source_metadata.len(),
        modified_unix_millis(&source_metadata),
    ) != expected
    {
        return Err(source_changed(source));
    }
    let destination_metadata = match fs::symlink_metadata(destination) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(destination_metadata) = destination_metadata {
        if !destination_metadata.is_file() || is_reparse_or_symlink(&destination_metadata) {
            return Err(FileToolsError::TargetConflict(
                destination.display().to_string(),
            ));
        }
        if source_metadata.len() == destination_metadata.len() {
            let _permit = hash_gate.acquire(cancellation)?;
            if files_equal(
                source,
                destination,
                source_metadata.len(),
                cancellation,
                on_activity,
            )? {
                verify_unchanged(source, &source_metadata)?;
                verify_unchanged(destination, &destination_metadata)?;
                statistics.skipped = statistics.skipped.saturating_add(1);
                statistics.processed = statistics.processed.saturating_add(1);
                return Ok(LocalCopyStatus::Skipped);
            }
        }
    }
    // The single-file path and the recursive walker both create the parent
    // before dispatch. A disappeared directory must be validated again.
    let temporary =
        destination.with_file_name(format!(".filetools-{}.tmp", Uuid::new_v4().simple()));
    let writer = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    let result: Result<u64> = (|| {
        let written = copy_chunks(source, writer, expected.0, cancellation, on_activity)?;
        verify_unchanged(source, &source_metadata)?;
        cancellation.check()?;
        // Same-directory rename replaces the existing file in one filesystem operation.
        fs::rename(&temporary, destination)?;
        Ok(written)
    })();
    let written = result.inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })?;
    statistics.copied = statistics.copied.saturating_add(1);
    statistics.processed = statistics.processed.saturating_add(1);
    statistics.bytes = statistics.bytes.saturating_add(written);
    Ok(LocalCopyStatus::Succeeded)
}

fn local_copy_record(
    source: &Path,
    destination: &Path,
    relative_path: &Path,
    bytes: u64,
    result: &Result<LocalCopyStatus>,
) -> LocalCopyRecord {
    let (status, message) = match result {
        Ok(status) => (*status, None),
        Err(error) => (LocalCopyStatus::Failed, Some(error.to_string())),
    };
    LocalCopyRecord {
        source: source.to_path_buf(),
        destination: destination.to_path_buf(),
        relative_path: relative_path.to_path_buf(),
        bytes,
        status,
        completed_at: Utc::now(),
        message,
    }
}

fn scan_statistics_tree(
    path: &Path,
    recursive: bool,
    cancellation: &dyn Cancellation,
    outcome: &mut LocalStatisticsOutcome,
    delegate: &mut dyn FnMut(&Path) -> Result<bool>,
) -> Result<()> {
    // WalkDir reuses the directory enumeration metadata on Windows. Calling
    // symlink_metadata for each file would issue an additional filesystem query.
    let mut walker = WalkDir::new(path)
        .max_depth(if recursive { usize::MAX } else { 1 })
        .follow_links(false)
        .follow_root_links(false)
        .min_depth(1)
        .into_iter();
    while let Some(entry) = walker.next() {
        cancellation.check()?;
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                outcome.access_errors = outcome.access_errors.saturating_add(1);
                continue;
            }
        };
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => {
                outcome.access_errors = outcome.access_errors.saturating_add(1);
                continue;
            }
        };
        if is_reparse_or_symlink(&metadata) {
            if entry.file_type().is_dir() && !entry.path_is_symlink() {
                walker.skip_current_dir();
            }
            outcome.reparse_skips = outcome.reparse_skips.saturating_add(1);
            continue;
        }
        if metadata.is_dir() {
            outcome.directories = outcome.directories.saturating_add(1);
            if recursive && delegate(entry.path())? {
                walker.skip_current_dir();
            }
        } else if metadata.is_file() {
            record_statistics_file(entry.path(), metadata.len(), outcome);
        }
    }
    Ok(())
}

fn record_statistics_file(path: &Path, bytes: u64, outcome: &mut LocalStatisticsOutcome) {
    outcome.files = outcome.files.saturating_add(1);
    outcome.bytes = outcome.bytes.saturating_add(bytes);
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .map(|value| format!(".{}", value.to_ascii_lowercase()))
        .unwrap_or_else(|| "（无扩展名）".into());
    let current = outcome.extensions.entry(extension).or_default();
    current.count = current.count.saturating_add(1);
    current.bytes = current.bytes.saturating_add(bytes);
}

fn duration_millis(duration: Duration) -> u64 {
    duration.as_millis().try_into().unwrap_or(u64::MAX)
}

fn source_changed(path: &Path) -> FileToolsError {
    FileToolsError::TargetConflict(format!(
        "文件在复制或校验期间发生变化，请重试：{}",
        path.display()
    ))
}

fn verify_unchanged(path: &Path, before: &fs::Metadata) -> Result<()> {
    let after = fs::symlink_metadata(path)?;
    if !after.is_file()
        || is_reparse_or_symlink(&after)
        || before.len() != after.len()
        || before.modified()? != after.modified()?
    {
        return Err(source_changed(path));
    }
    Ok(())
}

fn copy_chunks(
    source: &Path,
    mut writer: File,
    expected: u64,
    cancellation: &dyn Cancellation,
    on_activity: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<u64> {
    let mut reader = File::open(source)?;
    let mut written = 0;
    let mut buffer = vec![0_u8; expected.clamp(1, COPY_BUFFER_BYTES as u64) as usize];
    loop {
        cancellation.check()?;
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        written += count as u64;
        if written > expected {
            return Err(source_changed(source));
        }
        writer.write_all(&buffer[..count])?;
        on_activity(count as u64)?;
    }
    if written != expected {
        return Err(source_changed(source));
    }
    writer.sync_all()?;
    Ok(written)
}

fn files_equal(
    source: &Path,
    destination: &Path,
    mut remaining: u64,
    cancellation: &dyn Cancellation,
    on_activity: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<bool> {
    let mut left = File::open(source)?;
    let mut right = File::open(destination)?;
    let size = remaining.min(COPY_BUFFER_BYTES as u64) as usize;
    let mut a = vec![0; size];
    let mut b = vec![0; size];
    while remaining > 0 {
        cancellation.check()?;
        let count = remaining.min(size as u64) as usize;
        left.read_exact(&mut a[..count])?;
        right.read_exact(&mut b[..count])?;
        on_activity(0)?;
        if a[..count] != b[..count] {
            return Ok(false);
        }
        remaining -= count as u64;
    }
    Ok(true)
}
