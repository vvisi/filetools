use crate::{
    error::{FileToolsError, Result},
    paths::is_reparse_or_symlink,
    statistics::Statistics,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

pub const TRANSFER_MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MAX_MANIFEST_ENTRY_BYTES: usize = 256 * 1024;
pub const MAX_MANIFEST_PAGE_SIZE: usize = 500;
pub const DEFAULT_MANIFEST_SEGMENT_ENTRIES: u64 = 100_000;
const MANIFEST_MAGIC: &[u8; 8] = b"FTMF0001";
const HEADER_CAPACITY: usize = 4096;
const PRELUDE_BYTES: u64 = (MANIFEST_MAGIC.len() + 4 + HEADER_CAPACITY) as u64;
const OWNER_FILE: &str = ".owner";
const TRANSFER_DATA_DIRECTORY: &str = "transfer-data";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferEngine {
    Local,
    AwsCli,
    #[serde(rename = "obsutil")]
    Obsutil,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferGenerationState {
    Active,
    Recoverable,
    Completed,
    Abandoned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManifestKind {
    Work,
    Result,
    Succeeded,
    Skipped,
    Failed,
    Warning,
}

impl ManifestKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Result => "result",
            Self::Succeeded => "succeeded",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
            Self::Warning => "warning",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferGeneration {
    pub schema_version: u32,
    pub task_id: Uuid,
    pub generation_id: Uuid,
    pub engine: TransferEngine,
    pub state: TransferGenerationState,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl TransferGeneration {
    pub fn new(task_id: Uuid, engine: TransferEngine, now: DateTime<Utc>) -> Self {
        Self {
            schema_version: TRANSFER_MANIFEST_SCHEMA_VERSION,
            task_id,
            generation_id: Uuid::new_v4(),
            engine,
            state: TransferGenerationState::Active,
            created_at: now,
            updated_at: now,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferCheckpoint {
    pub schema_version: u32,
    pub task_id: Uuid,
    pub generation_id: Uuid,
    pub revision: u64,
    pub committed_segments: u64,
    pub entry_count: u64,
    pub logical_bytes: u64,
    pub aggregate: Statistics,
    pub updated_at: DateTime<Utc>,
}

impl TransferCheckpoint {
    pub fn initial(task_id: Uuid, generation_id: Uuid, now: DateTime<Utc>) -> Self {
        Self {
            schema_version: TRANSFER_MANIFEST_SCHEMA_VERSION,
            task_id,
            generation_id,
            revision: 0,
            committed_segments: 0,
            entry_count: 0,
            logical_bytes: 0,
            aggregate: Statistics::default(),
            updated_at: now,
        }
    }

    pub fn digest(&self) -> Result<String> {
        let encoded = serde_json::to_vec(self)?;
        Ok(hex_lower(Sha256::digest(encoded)))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub schema_version: u32,
    pub sequence: u64,
    pub relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_relative_path: Option<String>,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_unix_millis: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub detail: Value,
}

impl ManifestEntry {
    pub fn new(sequence: u64, relative_path: impl Into<String>, bytes: u64) -> Self {
        Self {
            schema_version: TRANSFER_MANIFEST_SCHEMA_VERSION,
            sequence,
            relative_path: relative_path.into(),
            destination_relative_path: None,
            bytes,
            modified_unix_millis: None,
            checksum: None,
            detail: Value::Null,
        }
    }

    fn validate(&self) -> Result<()> {
        if self.schema_version != TRANSFER_MANIFEST_SCHEMA_VERSION {
            return Err(corrupt("unsupported entry schema version"));
        }
        validate_relative_string(&self.relative_path)?;
        if let Some(path) = self.destination_relative_path.as_deref() {
            validate_relative_string(path)?;
        }
        if self.checksum.as_ref().is_some_and(|value| {
            value.len() > 256 || value.is_empty() || value.chars().any(char::is_control)
        }) {
            return Err(corrupt("invalid entry checksum"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestHeader {
    pub schema_version: u32,
    pub task_id: Uuid,
    pub generation_id: Uuid,
    pub segment_id: Uuid,
    pub engine: TransferEngine,
    pub kind: ManifestKind,
    pub sequence: u64,
    pub relative_path: String,
    pub entry_count: u64,
    pub logical_bytes: u64,
    pub uncompressed_bytes: u64,
    pub compressed_bytes: u64,
    pub sha256: String,
    pub aggregate_delta: Statistics,
    pub created_at: DateTime<Utc>,
}

impl ManifestHeader {
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != TRANSFER_MANIFEST_SCHEMA_VERSION {
            return Err(corrupt("unsupported header schema version"));
        }
        validate_relative_string(&self.relative_path)?;
        if self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(corrupt("invalid fragment checksum"));
        }
        if self.compressed_bytes == 0 {
            return Err(corrupt("empty compressed payload"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestPage {
    pub items: Vec<ManifestEntry>,
    pub next_after: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestCursor {
    pub segment_sequence: u64,
    pub entry_sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransferManifestPage {
    pub items: Vec<ManifestEntry>,
    pub next_cursor: Option<ManifestCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentCommitOutcome {
    pub checkpoint: TransferCheckpoint,
    pub inserted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferCapacityPlan {
    pub total_entries: u64,
    pub max_entries_per_segment: u64,
    pub segment_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferStorageSnapshot {
    pub generation: TransferGeneration,
    pub checkpoint: TransferCheckpoint,
    pub segment_count: u64,
    pub manifest_entries: u64,
    pub manifest_compressed_bytes: u64,
    pub maximum_segment_sequence: u64,
    pub maximum_work_segment_entries: u64,
}

impl TransferCapacityPlan {
    pub fn for_entries(total_entries: u64, max_entries_per_segment: u64) -> Result<Self> {
        if max_entries_per_segment == 0 {
            return Err(FileToolsError::BadRequest(
                "manifest segment entry bound must be positive".into(),
            ));
        }
        let segment_count = total_entries
            .checked_add(max_entries_per_segment - 1)
            .ok_or_else(|| FileToolsError::BadRequest("manifest capacity plan overflow".into()))?
            / max_entries_per_segment;
        Ok(Self {
            total_entries,
            max_entries_per_segment,
            segment_count,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileDiagnostic {
    pub relative_path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub imported: u64,
    pub already_indexed: u64,
    pub quarantined_partial: u64,
    pub quarantined_corrupt: u64,
    pub diagnostics: Vec<ReconcileDiagnostic>,
}

#[derive(Debug, Clone)]
pub struct TransferDataRoot {
    task_id: Uuid,
    root: PathBuf,
}

impl TransferDataRoot {
    pub fn for_task(app_data_root: impl AsRef<Path>, task_id: Uuid) -> Result<Self> {
        let app_data_root = app_data_root.as_ref();
        if !app_data_root.is_absolute() {
            return Err(FileToolsError::BadRequest(
                "application data root must be absolute".into(),
            ));
        }
        fs::create_dir_all(app_data_root)?;
        ensure_existing_path_safe(app_data_root)?;
        let app_data_root = fs::canonicalize(app_data_root)?;
        let transfer_root = app_data_root.join(TRANSFER_DATA_DIRECTORY);
        fs::create_dir_all(&transfer_root)?;
        ensure_existing_path_safe(&transfer_root)?;
        let task_root = transfer_root.join(task_id.to_string());
        let created = match fs::create_dir(&task_root) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
            Err(error) => return Err(error.into()),
        };
        ensure_existing_path_safe(&task_root)?;
        let task_root = fs::canonicalize(task_root)?;
        let owner_path = task_root.join(OWNER_FILE);
        if created {
            let mut owner = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&owner_path)?;
            owner.write_all(task_id.to_string().as_bytes())?;
            owner.sync_all()?;
        } else {
            let metadata = fs::symlink_metadata(&owner_path).map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    FileToolsError::BadRequest("transfer data root has no trusted owner".into())
                } else {
                    error.into()
                }
            })?;
            if !metadata.is_file() || is_reparse_or_symlink(&metadata) {
                return Err(FileToolsError::SymlinkEscape(OWNER_FILE.into()));
            }
            let owner = fs::read_to_string(&owner_path)?;
            if owner != task_id.to_string() {
                return Err(FileToolsError::BadRequest(
                    "transfer data owner does not match task".into(),
                ));
            }
        }
        Ok(Self {
            task_id,
            root: task_root,
        })
    }

    pub(crate) fn reclaim(app_data_root: &Path, task_id: Uuid) -> Result<()> {
        let parent = app_data_root.join(TRANSFER_DATA_DIRECTORY);
        let path = parent.join(task_id.to_string());
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
            Ok(_) => (),
        }
        ensure_existing_path_safe(app_data_root)?;
        ensure_existing_path_safe(&parent)?;
        ensure_existing_path_safe(&path)?;
        if let Err(error) = fs::symlink_metadata(path.join(OWNER_FILE)) {
            if error.kind() != io::ErrorKind::NotFound {
                return Err(error.into());
            }
            // A previous pass may have removed the marker just before exiting.
            // remove_dir succeeds only for an empty directory in this queued UUID slot.
            return fs::remove_dir(&path).map_err(Into::into);
        }
        let root = Self::for_task(app_data_root, task_id)?;
        // Keep the ownership marker until every artifact has been removed, so an interrupted cleanup can retry.
        let owner = root.resolve_relative(OWNER_FILE)?;
        for entry in walkdir::WalkDir::new(root.path())
            .min_depth(1)
            .contents_first(true)
            .follow_links(false)
        {
            let entry = entry.map_err(|e| FileToolsError::Io(e.into()))?;
            if entry.path() == owner {
                continue;
            }
            ensure_owned_candidate_safe(root.path(), entry.path())?;
            if entry.file_type().is_dir() {
                fs::remove_dir(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        fs::remove_file(owner)?;
        fs::remove_dir(root.path())?;
        Ok(())
    }

    pub const fn task_id(&self) -> Uuid {
        self.task_id
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn resolve_relative(&self, relative_path: impl AsRef<Path>) -> Result<PathBuf> {
        let relative_path = relative_path.as_ref();
        validate_relative_path(relative_path)?;
        ensure_existing_path_safe(&self.root)?;
        let candidate = self.root.join(relative_path);
        ensure_owned_candidate_safe(&self.root, &candidate)?;
        Ok(candidate)
    }

    pub(crate) fn generation_directory(&self, generation_id: Uuid) -> Result<PathBuf> {
        self.resolve_relative(Path::new("manifests").join(generation_id.to_string()))
    }

    pub(crate) fn relative_path(&self, path: &Path) -> Result<String> {
        let relative = path.strip_prefix(&self.root).map_err(|_| {
            FileToolsError::BadRequest("transfer path is outside the task data root".into())
        })?;
        validate_relative_path(relative)?;
        Ok(path_to_manifest_string(relative))
    }

    pub(crate) fn quarantine(&self, path: &Path) -> Result<String> {
        ensure_owned_candidate_safe(&self.root, path)?;
        let quarantine = self.resolve_relative("quarantine")?;
        fs::create_dir_all(&quarantine)?;
        ensure_existing_path_safe(&quarantine)?;
        let file_name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("fragment");
        let target = quarantine.join(format!("{file_name}.quarantine-{}", Uuid::new_v4()));
        fs::rename(path, &target)?;
        self.relative_path(&target)
    }
}

struct DigestWriter<W> {
    inner: W,
    digest: Sha256,
    bytes: u64,
}

impl<W> DigestWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            digest: Sha256::new(),
            bytes: 0,
        }
    }
}

impl<W: Write> Write for DigestWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buffer)?;
        self.digest.update(&buffer[..written]);
        self.bytes = self.bytes.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub struct ManifestWriter {
    task_root: TransferDataRoot,
    generation: TransferGeneration,
    segment_id: Uuid,
    kind: ManifestKind,
    sequence: u64,
    relative_path: String,
    partial_path: PathBuf,
    final_path: PathBuf,
    encoder: Option<zstd::stream::write::Encoder<'static, DigestWriter<File>>>,
    entry_count: u64,
    logical_bytes: u64,
    uncompressed_bytes: u64,
    last_entry_sequence: Option<u64>,
    created_at: DateTime<Utc>,
}

impl ManifestWriter {
    pub fn create(
        task_root: TransferDataRoot,
        generation: &TransferGeneration,
        segment_id: Uuid,
        kind: ManifestKind,
        sequence: u64,
        created_at: DateTime<Utc>,
    ) -> Result<Self> {
        if generation.task_id != task_root.task_id() {
            return Err(FileToolsError::BadRequest(
                "generation does not belong to task data root".into(),
            ));
        }
        if generation.schema_version != TRANSFER_MANIFEST_SCHEMA_VERSION {
            return Err(FileToolsError::BadRequest(
                "unsupported transfer generation schema version".into(),
            ));
        }
        let directory = task_root.generation_directory(generation.generation_id)?;
        fs::create_dir_all(&directory)?;
        ensure_existing_path_safe(&directory)?;
        let file_name = format!("{}-{sequence:020}-{segment_id}.ftmf.zst", kind.as_str());
        let final_path = directory.join(file_name);
        let partial_path = final_path.with_extension("zst.partial");
        if final_path.exists() {
            return Err(FileToolsError::BadRequest(
                "sealed transfer fragment already exists".into(),
            ));
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&partial_path)?;
        file.write_all(MANIFEST_MAGIC)?;
        file.write_all(&0_u32.to_le_bytes())?;
        file.write_all(&vec![0_u8; HEADER_CAPACITY])?;
        let encoder = zstd::stream::write::Encoder::new(DigestWriter::new(file), 3)?;
        Ok(Self {
            task_root,
            generation: generation.clone(),
            segment_id,
            kind,
            sequence,
            relative_path: String::new(),
            partial_path,
            final_path,
            encoder: Some(encoder),
            entry_count: 0,
            logical_bytes: 0,
            uncompressed_bytes: 0,
            last_entry_sequence: None,
            created_at,
        })
    }

    pub fn write_entry(&mut self, entry: &ManifestEntry) -> Result<()> {
        entry.validate()?;
        if self
            .last_entry_sequence
            .is_some_and(|previous| entry.sequence <= previous)
        {
            return Err(FileToolsError::BadRequest(
                "manifest entry sequences must be strictly increasing".into(),
            ));
        }
        let mut encoded = serde_json::to_vec(entry)?;
        encoded.push(b'\n');
        if encoded.len() > MAX_MANIFEST_ENTRY_BYTES {
            return Err(FileToolsError::BadRequest(format!(
                "manifest entry exceeds {MAX_MANIFEST_ENTRY_BYTES} bytes"
            )));
        }
        self.encoder
            .as_mut()
            .ok_or_else(|| FileToolsError::Internal("manifest writer already sealed".into()))?
            .write_all(&encoded)?;
        self.entry_count = self.entry_count.saturating_add(1);
        self.logical_bytes = self.logical_bytes.saturating_add(entry.bytes);
        self.uncompressed_bytes = self.uncompressed_bytes.saturating_add(encoded.len() as u64);
        self.last_entry_sequence = Some(entry.sequence);
        Ok(())
    }

    pub fn seal(mut self, aggregate_delta: Statistics) -> Result<ManifestHeader> {
        let encoder = self
            .encoder
            .take()
            .ok_or_else(|| FileToolsError::Internal("manifest writer already sealed".into()))?;
        let digest_writer = encoder.finish()?;
        let DigestWriter {
            mut inner,
            digest,
            bytes,
        } = digest_writer;
        inner.flush()?;
        self.relative_path = self.task_root.relative_path(&self.final_path)?;
        let header = ManifestHeader {
            schema_version: TRANSFER_MANIFEST_SCHEMA_VERSION,
            task_id: self.generation.task_id,
            generation_id: self.generation.generation_id,
            segment_id: self.segment_id,
            engine: self.generation.engine,
            kind: self.kind,
            sequence: self.sequence,
            relative_path: self.relative_path.clone(),
            entry_count: self.entry_count,
            logical_bytes: self.logical_bytes,
            uncompressed_bytes: self.uncompressed_bytes,
            compressed_bytes: bytes,
            sha256: hex_lower(digest.finalize()),
            aggregate_delta,
            created_at: self.created_at,
        };
        header.validate()?;
        let encoded_header = serde_json::to_vec(&header)?;
        if encoded_header.len() > HEADER_CAPACITY {
            return Err(FileToolsError::Internal(
                "transfer fragment header exceeds reserved capacity".into(),
            ));
        }
        inner.seek(SeekFrom::Start(0))?;
        inner.write_all(MANIFEST_MAGIC)?;
        inner.write_all(&(encoded_header.len() as u32).to_le_bytes())?;
        inner.write_all(&encoded_header)?;
        let padding = HEADER_CAPACITY - encoded_header.len();
        write_zeros(&mut inner, padding)?;
        inner.flush()?;
        inner.sync_all()?;
        drop(inner);
        if self.final_path.exists() {
            return Err(FileToolsError::BadRequest(
                "sealed transfer fragment already exists".into(),
            ));
        }
        fs::rename(&self.partial_path, &self.final_path)?;
        Ok(header)
    }
}

#[derive(Debug, Clone)]
pub struct ManifestReader {
    task_root: TransferDataRoot,
    header: ManifestHeader,
}

impl ManifestReader {
    pub fn open(task_root: TransferDataRoot, expected: &ManifestHeader) -> Result<Self> {
        if task_root.task_id() != expected.task_id {
            return Err(FileToolsError::BadRequest(
                "manifest does not belong to task data root".into(),
            ));
        }
        expected.validate()?;
        let path = task_root.resolve_relative(&expected.relative_path)?;
        let actual = read_header(&path)?;
        if actual != *expected {
            return Err(corrupt("fragment header does not match durable index"));
        }
        verify_fragment(&path, &actual)?;
        Ok(Self {
            task_root,
            header: actual,
        })
    }

    pub(crate) fn inspect(task_root: TransferDataRoot, path: &Path) -> Result<Self> {
        let relative_path = task_root.relative_path(path)?;
        let header = read_header(path)?;
        if header.task_id != task_root.task_id() || header.relative_path != relative_path {
            return Err(corrupt("fragment ownership or relative path mismatch"));
        }
        verify_fragment(path, &header)?;
        Ok(Self { task_root, header })
    }

    pub fn header(&self) -> &ManifestHeader {
        &self.header
    }

    pub fn page(&self, after: Option<u64>, limit: usize) -> Result<ManifestPage> {
        if !(1..=MAX_MANIFEST_PAGE_SIZE).contains(&limit) {
            return Err(FileToolsError::BadRequest(format!(
                "manifest page limit must be between 1 and {MAX_MANIFEST_PAGE_SIZE}"
            )));
        }
        let path = self
            .task_root
            .resolve_relative(&self.header.relative_path)?;
        let mut reader = payload_reader(&path)?;
        let mut items = Vec::with_capacity(limit.min(MAX_MANIFEST_PAGE_SIZE));
        let mut has_more = false;
        loop {
            let Some((entry, _)) = read_entry(&mut reader)? else {
                break;
            };
            if after.is_some_and(|cursor| entry.sequence <= cursor) {
                continue;
            }
            if items.len() == limit {
                has_more = true;
                break;
            }
            items.push(entry);
        }
        let next_after = has_more
            .then(|| items.last().map(|entry| entry.sequence))
            .flatten();
        Ok(ManifestPage { items, next_after })
    }

    pub fn stream_export(&self, output: &mut impl Write) -> Result<u64> {
        let path = self
            .task_root
            .resolve_relative(&self.header.relative_path)?;
        let mut reader = payload_reader(&path)?;
        Ok(io::copy(&mut reader, output)?)
    }

    pub fn for_each(&self, mut visitor: impl FnMut(ManifestEntry) -> Result<()>) -> Result<()> {
        let path = self
            .task_root
            .resolve_relative(&self.header.relative_path)?;
        let mut reader = payload_reader(&path)?;
        while let Some((entry, _)) = read_entry(&mut reader)? {
            visitor(entry)?;
        }
        Ok(())
    }
}

fn verify_fragment(path: &Path, header: &ManifestHeader) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || is_reparse_or_symlink(&metadata) {
        return Err(FileToolsError::SymlinkEscape(
            "transfer fragment is not a regular owned file".into(),
        ));
    }
    let expected_length = PRELUDE_BYTES
        .checked_add(header.compressed_bytes)
        .ok_or_else(|| corrupt("fragment length overflow"))?;
    if metadata.len() != expected_length {
        return Err(corrupt("fragment length mismatch"));
    }
    let mut compressed = File::open(path)?;
    compressed.seek(SeekFrom::Start(PRELUDE_BYTES))?;
    let mut digest = Sha256::new();
    let mut remaining = header.compressed_bytes;
    let mut buffer = [0_u8; 64 * 1024];
    while remaining > 0 {
        let limit = usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
        let read = compressed.read(&mut buffer[..limit])?;
        if read == 0 {
            return Err(corrupt("fragment payload ended early"));
        }
        digest.update(&buffer[..read]);
        remaining -= read as u64;
    }
    if hex_lower(digest.finalize()) != header.sha256 {
        return Err(corrupt("fragment checksum mismatch"));
    }

    let mut reader = payload_reader(path)?;
    let mut entry_count = 0_u64;
    let mut logical_bytes = 0_u64;
    let mut uncompressed_bytes = 0_u64;
    let mut last_sequence = None;
    while let Some((entry, encoded_bytes)) = read_entry(&mut reader)? {
        if last_sequence.is_some_and(|previous| entry.sequence <= previous) {
            return Err(corrupt("fragment entry sequences are not increasing"));
        }
        last_sequence = Some(entry.sequence);
        entry_count = entry_count.saturating_add(1);
        logical_bytes = logical_bytes.saturating_add(entry.bytes);
        uncompressed_bytes = uncompressed_bytes.saturating_add(encoded_bytes as u64);
    }
    if entry_count != header.entry_count
        || logical_bytes != header.logical_bytes
        || uncompressed_bytes != header.uncompressed_bytes
    {
        return Err(corrupt("fragment aggregate metadata mismatch"));
    }
    Ok(())
}

fn payload_reader(
    path: &Path,
) -> Result<BufReader<zstd::stream::read::Decoder<'static, BufReader<File>>>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(PRELUDE_BYTES))?;
    let decoder = zstd::stream::read::Decoder::new(file)?;
    Ok(BufReader::new(decoder))
}

fn read_entry<R: BufRead>(reader: &mut R) -> Result<Option<(ManifestEntry, usize)>> {
    let mut encoded = Vec::with_capacity(1024);
    let read = {
        let mut bounded = reader.take((MAX_MANIFEST_ENTRY_BYTES + 1) as u64);
        bounded.read_until(b'\n', &mut encoded)?
    };
    if read == 0 {
        return Ok(None);
    }
    if encoded.len() > MAX_MANIFEST_ENTRY_BYTES || encoded.last() != Some(&b'\n') {
        return Err(corrupt("manifest entry exceeds the bounded line size"));
    }
    let entry: ManifestEntry = serde_json::from_slice(&encoded[..encoded.len() - 1])
        .map_err(|_| corrupt("manifest entry is not valid JSON"))?;
    entry.validate()?;
    Ok(Some((entry, read)))
}

fn read_header(path: &Path) -> Result<ManifestHeader> {
    let mut file = File::open(path)?;
    let mut magic = [0_u8; MANIFEST_MAGIC.len()];
    file.read_exact(&mut magic)?;
    if &magic != MANIFEST_MAGIC {
        return Err(corrupt("fragment magic mismatch"));
    }
    let mut length = [0_u8; 4];
    file.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > HEADER_CAPACITY {
        return Err(corrupt("fragment header length is invalid"));
    }
    let mut encoded = vec![0_u8; length];
    file.read_exact(&mut encoded)?;
    let header: ManifestHeader = serde_json::from_slice(&encoded)
        .map_err(|_| corrupt("fragment header is not valid JSON"))?;
    header.validate()?;
    Ok(header)
}

fn write_zeros(writer: &mut impl Write, mut bytes: usize) -> io::Result<()> {
    let buffer = [0_u8; 1024];
    while bytes > 0 {
        let length = bytes.min(buffer.len());
        writer.write_all(&buffer[..length])?;
        bytes -= length;
    }
    Ok(())
}

fn validate_relative_string(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 32 * 1024
        || value.chars().any(char::is_control)
        || value.contains('\\')
    {
        return Err(corrupt("invalid relative path"));
    }
    validate_relative_path(Path::new(value))
}

fn validate_relative_path(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(FileToolsError::BadRequest(
            "transfer data paths must be non-empty and relative".into(),
        ));
    }
    if path.components().any(|component| {
        !matches!(component, Component::Normal(_))
            || component.as_os_str().is_empty()
            || component
                .as_os_str()
                .to_string_lossy()
                .chars()
                .any(char::is_control)
    }) {
        return Err(FileToolsError::BadRequest(
            "transfer data paths cannot contain prefixes or dot segments".into(),
        ));
    }
    Ok(())
}

fn ensure_existing_path_safe(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if is_reparse_or_symlink(&metadata) {
        return Err(FileToolsError::SymlinkEscape(
            "transfer data path contains a link or reparse point".into(),
        ));
    }
    Ok(())
}

fn ensure_owned_candidate_safe(root: &Path, candidate: &Path) -> Result<()> {
    if !candidate.starts_with(root) {
        return Err(FileToolsError::BadRequest(
            "transfer data path escapes the task root".into(),
        ));
    }
    let relative = candidate.strip_prefix(root).map_err(|_| {
        FileToolsError::BadRequest("transfer data path escapes the task root".into())
    })?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if is_reparse_or_symlink(&metadata) => {
                return Err(FileToolsError::SymlinkEscape(
                    "transfer data path contains a link or reparse point".into(),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn path_to_manifest_string(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(value.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn corrupt(message: &str) -> FileToolsError {
    FileToolsError::ManifestCorrupt(message.into())
}
