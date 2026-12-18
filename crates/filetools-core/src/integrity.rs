//! Read-only L0/L1 image integrity screening for OBS objects.
//!
//! L0 uses listing metadata alone: a zero-byte object or an object smaller
//! than the smallest legal JPEG/TIFF structure is corrupt without any range
//! reads. L1 screens structure with bounded range reads:
//!
//! - JPEG: verify the SOI magic (`FF D8`) at offset 0 and search for an EOI
//!   marker (`FF D9`) inside a tail window. Entropy-coded data cannot contain
//!   an unescaped `FF D9`, so a missing EOI strongly suggests truncation. The
//!   verdict stays `SuspectedTruncated` because only a full decode (L2) can
//!   prove truncation for exotic encoders.
//! - TIFF: parse the header and the main IFD chain, then check that every
//!   declared strip/tile extent (`offset + byte_count`) ends inside the
//!   object. A declared extent beyond the end of the object is proof of
//!   truncation, so TIFF bounds violations are reported as definitive
//!   `Truncated`.
//!
//! L1 never decodes pixels. Pixel-level corruption that still decodes is out
//! of scope here and belongs to a full-decode (L2) pass.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{FileToolsError, Result};

/// Maximum number of non-OK items retained in one scan result. Additional
/// problems are still counted, and the overflow is reported through
/// [`ObsIntegrityScanResult::problems_truncated`].
pub const MAX_OBS_INTEGRITY_PROBLEM_ITEMS: usize = 10_000;

/// Tail window scanned for the JPEG EOI marker.
pub const JPEG_TAIL_WINDOW_BYTES: usize = 4_096;

/// Initial contiguous head fetch used for TIFF IFD parsing.
pub const TIFF_HEAD_WINDOW_BYTES: usize = 65_536;

/// Smallest plausible image: `FF D8 FF D9` is the degenerate JPEG and the
/// classic TIFF header alone needs 8 bytes. Objects below this size cannot be
/// screened structurally and are corrupt by definition.
pub const MIN_SCREENABLE_IMAGE_BYTES: u64 = 4;

/// Maximum number of IFDs visited on the main NextIFD chain before the screen
/// gives up with [`IntegrityVerdict::Unsupported`].
const MAX_TIFF_IFD_CHAIN: usize = 32;

/// Maximum entries accepted in a single IFD before the screen gives up.
const MAX_TIFF_IFD_ENTRIES: usize = 4_096;

/// Maximum bytes accepted for one indirect strip/tile offset or byte-count
/// array before the screen gives up.
const MAX_TIFF_ARRAY_BYTES: usize = 4 * 1024 * 1024;

/// Per-object TIFF fetch budget: number of range reads and total bytes.
const MAX_TIFF_FETCHES: usize = 64;
const MAX_TIFF_FETCH_BYTES: usize = 8 * 1024 * 1024;

/// Image format family selected purely by key extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityFormat {
    Jpeg,
    Tiff,
}

impl IntegrityFormat {
    /// Classifies an OBS key by its ASCII extension, case-insensitively.
    /// Returns `None` for keys without a screened extension.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        let dot = key.rfind('.')?;
        let extension = &key[dot + 1..];
        if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") {
            Some(Self::Jpeg)
        } else if extension.eq_ignore_ascii_case("tif") || extension.eq_ignore_ascii_case("tiff") {
            Some(Self::Tiff)
        } else {
            None
        }
    }
}

/// L0/L1 screening verdict for one object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityVerdict {
    /// Structure screen passed. Pixel-level corruption is still possible.
    Ok,
    /// Object size is zero (L0).
    ZeroByte,
    /// Object is smaller than the smallest legal structure (L0).
    TooSmall,
    /// Magic bytes do not match the extension's format.
    NotImage,
    /// TIFF IFD declares image data beyond the end of the object (definitive).
    Truncated,
    /// JPEG EOI marker missing in the tail window (high-confidence screen).
    SuspectedTruncated,
    /// Structure exceeds L1 screening bounds (for example BigTIFF); needs L2.
    Unsupported,
    /// Range reads failed for this object; the scan itself continued.
    CheckFailed,
}

impl IntegrityVerdict {
    /// Whether the verdict represents a detected or suspected problem.
    #[must_use]
    pub const fn is_problem(self) -> bool {
        !matches!(self, Self::Ok)
    }
}

/// Screening outcome for one object: verdict plus a stable detail line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrityScreening {
    pub verdict: IntegrityVerdict,
    pub detail: Option<String>,
}

impl IntegrityScreening {
    fn ok() -> Self {
        Self {
            verdict: IntegrityVerdict::Ok,
            detail: None,
        }
    }

    fn problem(verdict: IntegrityVerdict, detail: impl Into<String>) -> Self {
        Self {
            verdict,
            detail: Some(detail.into()),
        }
    }
}

/// Screens a JPEG from its head bytes and a tail window.
///
/// `head` must start at object offset 0 and contain at least two bytes.
/// `tail` must end at the end of the object and `tail_offset` is the absolute
/// offset of `tail[0]`. Callers may pass the whole object as both `head` and
/// `tail` with `tail_offset == 0`.
///
/// Returns [`FileToolsError::BadRequest`] only for contract violations that
/// indicate caller bugs (head shorter than the SOI marker, or a tail window
/// that does not end exactly at the object size).
pub fn screen_jpeg(
    size: u64,
    head: &[u8],
    tail: &[u8],
    tail_offset: u64,
) -> Result<IntegrityScreening> {
    if head.len() < 2 {
        return Err(FileToolsError::BadRequest(
            "JPEG screen requires at least two head bytes".into(),
        ));
    }
    if tail_offset
        .checked_add(tail.len() as u64)
        .is_none_or(|end| end != size)
    {
        return Err(FileToolsError::BadRequest(
            "JPEG screen tail window must end exactly at the object size".into(),
        ));
    }
    if head[0] != 0xFF || head[1] != 0xD8 {
        return Ok(IntegrityScreening::problem(
            IntegrityVerdict::NotImage,
            "object does not start with the JPEG SOI marker FF D8",
        ));
    }
    if find_eoi_backward(tail).is_some() {
        Ok(IntegrityScreening::ok())
    } else {
        Ok(IntegrityScreening::problem(
            IntegrityVerdict::SuspectedTruncated,
            format!("JPEG EOI marker FF D9 not found in the final {JPEG_TAIL_WINDOW_BYTES} bytes"),
        ))
    }
}

/// Finds the last `FF D9` in `window`, scanning backwards.
fn find_eoi_backward(window: &[u8]) -> Option<usize> {
    if window.len() < 2 {
        return None;
    }
    let mut index = window.len() - 2;
    loop {
        if window[index] == 0xFF && window[index + 1] == 0xD9 {
            return Some(index);
        }
        if index == 0 {
            return None;
        }
        index -= 1;
    }
}

/// Bounded byte source used by TIFF screening. Implementations perform at
/// most one range read per call and may return fewer bytes than requested
/// when the read extends beyond the object; the parser treats short reads as
/// truncation evidence.
pub trait IntegrityRangeSource {
    /// Fetches up to `len` bytes starting at absolute `offset`.
    fn fetch_range(&mut self, offset: u64, len: usize) -> Result<Vec<u8>>;
}

/// Internal TIFF parse abort: either a definitive screening verdict or a
/// transport failure surfaced to the caller as [`IntegrityVerdict::CheckFailed`].
enum TiffAbort {
    Unsupported(String),
    Truncated(String),
    Transport(FileToolsError),
}

type TiffResult<T> = std::result::Result<T, TiffAbort>;

/// Remaining TIFF screening fetch budget.
#[derive(Debug, Clone, Copy)]
pub struct IntegrityFetchBudget {
    fetches: usize,
    bytes: usize,
}

impl IntegrityFetchBudget {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            fetches: MAX_TIFF_FETCHES,
            bytes: MAX_TIFF_FETCH_BYTES,
        }
    }

    fn spend(&mut self, len: usize) -> TiffResult<()> {
        if self.fetches == 0 || self.bytes < len {
            return Err(TiffAbort::Unsupported(
                "TIFF screening fetch budget exceeded".into(),
            ));
        }
        self.fetches -= 1;
        self.bytes -= len;
        Ok(())
    }
}

impl Default for IntegrityFetchBudget {
    fn default() -> Self {
        Self::new()
    }
}

/// Screens a classic TIFF (magic 42) by parsing the main IFD chain and
/// checking every declared strip/tile extent against `size`.
///
/// BigTIFF (magic 43) and structures exceeding the bounded fetch budget are
/// reported as [`IntegrityVerdict::Unsupported`] so they can be routed to a
/// full-decode pass. Transport failures surface as `Err` and the caller
/// records [`IntegrityVerdict::CheckFailed`] for the object.
pub fn screen_tiff<S: IntegrityRangeSource>(
    source: &mut S,
    size: u64,
    budget: &mut IntegrityFetchBudget,
) -> Result<IntegrityScreening> {
    match screen_tiff_inner(source, size, budget) {
        Ok(screening) => Ok(screening),
        Err(TiffAbort::Unsupported(detail)) => Ok(IntegrityScreening::problem(
            IntegrityVerdict::Unsupported,
            detail,
        )),
        Err(TiffAbort::Truncated(detail)) => Ok(IntegrityScreening::problem(
            IntegrityVerdict::Truncated,
            detail,
        )),
        Err(TiffAbort::Transport(error)) => Err(error),
    }
}

fn screen_tiff_inner<S: IntegrityRangeSource>(
    source: &mut S,
    size: u64,
    budget: &mut IntegrityFetchBudget,
) -> TiffResult<IntegrityScreening> {
    if size < 8 {
        return Ok(IntegrityScreening::problem(
            IntegrityVerdict::Truncated,
            "TIFF header truncated: object is smaller than the 8-byte header",
        ));
    }
    let header = fetch(source, size, budget, 0, 8)?;
    if header.len() < 8 {
        return Ok(IntegrityScreening::problem(
            IntegrityVerdict::Truncated,
            "TIFF header truncated: fewer than 8 bytes readable",
        ));
    }
    let order = match (&header[0], &header[1]) {
        (0x49, 0x49) => ByteOrder::Little,
        (0x4D, 0x4D) => ByteOrder::Big,
        _ => {
            return Ok(IntegrityScreening::problem(
                IntegrityVerdict::NotImage,
                "object does not start with a TIFF byte-order mark II or MM",
            ));
        }
    };
    let magic = read_u16(&header[2..4], order);
    if magic == 43 {
        return Ok(IntegrityScreening::problem(
            IntegrityVerdict::Unsupported,
            "BigTIFF is not screened at L1; run the L2 decode check",
        ));
    }
    if magic != 42 {
        return Ok(IntegrityScreening::problem(
            IntegrityVerdict::NotImage,
            "TIFF magic is not 42 or 43",
        ));
    }
    let first_ifd = u64::from(read_u32(&header[4..8], order));
    if first_ifd.checked_add(2).is_none_or(|end| end > size) {
        return Ok(IntegrityScreening::problem(
            IntegrityVerdict::Truncated,
            "TIFF first IFD offset points beyond the end of the object",
        ));
    }

    let mut ifd_offset = first_ifd;
    let mut visited = 0usize;
    let mut saw_offsets = false;
    while ifd_offset != 0 {
        visited += 1;
        if visited > MAX_TIFF_IFD_CHAIN {
            return Err(TiffAbort::Unsupported(
                "TIFF main IFD chain exceeds the L1 screening bound".into(),
            ));
        }
        let count_bytes = fetch(source, size, budget, ifd_offset, 2)?;
        if count_bytes.len() < 2 {
            return Ok(IntegrityScreening::problem(
                IntegrityVerdict::Truncated,
                "TIFF IFD entry count is cut off by the end of the object",
            ));
        }
        let entry_count = usize::from(read_u16(&count_bytes, order));
        if entry_count > MAX_TIFF_IFD_ENTRIES {
            return Err(TiffAbort::Unsupported(
                "TIFF IFD entry count exceeds the L1 screening bound".into(),
            ));
        }
        let entries_len = entry_count
            .checked_mul(12)
            .and_then(|entries| entries.checked_add(4))
            .ok_or_else(|| {
                TiffAbort::Unsupported("TIFF IFD entry table length overflowed".into())
            })?;
        let table = fetch(source, size, budget, ifd_offset + 2, entries_len)?;
        if table.len() < entries_len {
            return Ok(IntegrityScreening::problem(
                IntegrityVerdict::Truncated,
                "TIFF IFD entry table is cut off by the end of the object",
            ));
        }

        let mut strip_offsets: Option<Vec<u64>> = None;
        let mut strip_counts: Option<Vec<u64>> = None;
        let mut tile_offsets: Option<Vec<u64>> = None;
        let mut tile_counts: Option<Vec<u64>> = None;
        for index in 0..entry_count {
            let start = index * 12;
            let entry = &table[start..start + 12];
            let tag = read_u16(&entry[0..2], order);
            let field_type = read_u16(&entry[2..4], order);
            let count = u64::from(read_u32(&entry[4..8], order));
            let value = [entry[8], entry[9], entry[10], entry[11]];
            match tag {
                273 => {
                    strip_offsets = Some(read_extent_values(
                        source, size, budget, order, field_type, count, value,
                    )?)
                }
                279 => {
                    strip_counts = Some(read_extent_values(
                        source, size, budget, order, field_type, count, value,
                    )?)
                }
                324 => {
                    tile_offsets = Some(read_extent_values(
                        source, size, budget, order, field_type, count, value,
                    )?)
                }
                325 => {
                    tile_counts = Some(read_extent_values(
                        source, size, budget, order, field_type, count, value,
                    )?)
                }
                _ => continue,
            }
        }
        if check_extent_pairs(strip_offsets.as_deref(), strip_counts.as_deref(), size)? {
            saw_offsets = true;
        }
        if check_extent_pairs(tile_offsets.as_deref(), tile_counts.as_deref(), size)? {
            saw_offsets = true;
        }

        let next = read_u32(&table[entries_len - 4..entries_len], order);
        ifd_offset = u64::from(next);
    }

    if !saw_offsets {
        return Ok(IntegrityScreening::problem(
            IntegrityVerdict::Unsupported,
            "TIFF main IFD chain declares no strip/tile offsets; L1 is inconclusive",
        ));
    }
    Ok(IntegrityScreening::ok())
}

/// Checks one offset/count pair family. Returns whether any offsets were
/// declared. Declared starts beyond the object, or `offset + byte_count`
/// beyond the object, are definitive truncation.
fn check_extent_pairs(
    offsets: Option<&[u64]>,
    counts: Option<&[u64]>,
    size: u64,
) -> TiffResult<bool> {
    let Some(offsets) = offsets else {
        return Ok(false);
    };
    if offsets.is_empty() {
        return Ok(false);
    }
    for offset in offsets {
        if *offset >= size {
            return Err(TiffAbort::Truncated(
                "TIFF strip/tile offset points beyond the end of the object".into(),
            ));
        }
    }
    if let Some(counts) = counts {
        for (offset, count) in offsets.iter().zip(counts) {
            match offset.checked_add(*count) {
                None => {
                    return Err(TiffAbort::Truncated(
                        "TIFF strip/tile extent length overflowed".into(),
                    ));
                }
                Some(end) if end > size => {
                    return Err(TiffAbort::Truncated(
                        "TIFF declares image data beyond the end of the object".into(),
                    ));
                }
                Some(_) => {}
            }
        }
    }
    Ok(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteOrder {
    Little,
    Big,
}

fn read_u16(bytes: &[u8], order: ByteOrder) -> u16 {
    match order {
        ByteOrder::Little => u16::from_le_bytes([bytes[0], bytes[1]]),
        ByteOrder::Big => u16::from_be_bytes([bytes[0], bytes[1]]),
    }
}

fn read_u32(bytes: &[u8], order: ByteOrder) -> u32 {
    match order {
        ByteOrder::Little => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        ByteOrder::Big => u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
    }
}

/// Fetches with budget enforcement and short-read clamping.
fn fetch<S: IntegrityRangeSource>(
    source: &mut S,
    size: u64,
    budget: &mut IntegrityFetchBudget,
    offset: u64,
    len: usize,
) -> TiffResult<Vec<u8>> {
    if offset >= size {
        return Err(TiffAbort::Truncated(
            "TIFF structure offset points beyond the end of the object".into(),
        ));
    }
    budget.spend(len)?;
    let available = size - offset;
    let len = (len as u64).min(available).min(usize::MAX as u64) as usize;
    source
        .fetch_range(offset, len)
        .map_err(TiffAbort::Transport)
}

/// Reads a strip/tile offset or byte-count array, resolving inline values and
/// indirect arrays through bounded range reads.
fn read_extent_values<S: IntegrityRangeSource>(
    source: &mut S,
    size: u64,
    budget: &mut IntegrityFetchBudget,
    order: ByteOrder,
    field_type: u16,
    count: u64,
    value: [u8; 4],
) -> TiffResult<Vec<u64>> {
    let type_size = match field_type {
        3 => 2usize, // SHORT
        4 => 4usize, // LONG
        _ => {
            return Err(TiffAbort::Unsupported(format!(
                "TIFF strip/tile array field type {field_type} is not SHORT or LONG"
            )));
        }
    };
    let total = count
        .checked_mul(type_size as u64)
        .ok_or_else(|| TiffAbort::Unsupported("TIFF array length overflowed".into()))?;
    let bytes: Vec<u8> = if total <= 4 {
        value[..total as usize].to_vec()
    } else {
        if total as usize > MAX_TIFF_ARRAY_BYTES {
            return Err(TiffAbort::Unsupported(
                "TIFF strip/tile array exceeds the L1 screening bound".into(),
            ));
        }
        let array_offset = u64::from(read_u32(&value, order));
        fetch(source, size, budget, array_offset, total as usize)?
    };
    let mut values = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        let start = index * type_size;
        let value = match field_type {
            3 => u64::from(read_u16(&bytes[start..start + 2], order)),
            _ => u64::from(read_u32(&bytes[start..start + 4], order)),
        };
        values.push(value);
    }
    Ok(values)
}

/// Per-verdict counters for one scan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrityVerdictCounts {
    pub ok: u64,
    pub zero_byte: u64,
    pub too_small: u64,
    pub not_image: u64,
    pub truncated: u64,
    pub suspected_truncated: u64,
    pub unsupported: u64,
    pub check_failed: u64,
}

impl IntegrityVerdictCounts {
    /// Increments the counter for `verdict`.
    pub fn record(&mut self, verdict: IntegrityVerdict) {
        match verdict {
            IntegrityVerdict::Ok => self.ok = self.ok.saturating_add(1),
            IntegrityVerdict::ZeroByte => self.zero_byte = self.zero_byte.saturating_add(1),
            IntegrityVerdict::TooSmall => self.too_small = self.too_small.saturating_add(1),
            IntegrityVerdict::NotImage => self.not_image = self.not_image.saturating_add(1),
            IntegrityVerdict::Truncated => self.truncated = self.truncated.saturating_add(1),
            IntegrityVerdict::SuspectedTruncated => {
                self.suspected_truncated = self.suspected_truncated.saturating_add(1);
            }
            IntegrityVerdict::Unsupported => self.unsupported = self.unsupported.saturating_add(1),
            IntegrityVerdict::CheckFailed => {
                self.check_failed = self.check_failed.saturating_add(1);
            }
        }
    }

    /// Total number of recorded verdicts.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.ok
            .saturating_add(self.zero_byte)
            .saturating_add(self.too_small)
            .saturating_add(self.not_image)
            .saturating_add(self.truncated)
            .saturating_add(self.suspected_truncated)
            .saturating_add(self.unsupported)
            .saturating_add(self.check_failed)
    }
}

/// One screened object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsIntegrityScanItem {
    pub key: String,
    pub size: u64,
    pub etag: Option<String>,
    pub format: IntegrityFormat,
    pub verdict: IntegrityVerdict,
    pub detail: Option<String>,
}

/// Terminal result of one integrity scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsIntegrityScanResult {
    pub profile_id: uuid::Uuid,
    pub location: String,
    pub objects_listed: u64,
    pub objects_matched: u64,
    pub objects_skipped_extension: u64,
    pub probe_bytes_read: u64,
    pub counts: IntegrityVerdictCounts,
    pub problems: Vec<ObsIntegrityScanItem>,
    pub problems_truncated: u64,
}

/// Fast-path JPEG tail screen: one range GET. When the EOI marker is present
/// the object passes without reading its head, halving request volume for
/// healthy JPEG-heavy corpora. The trade-off: a foreign file whose tail
/// happens to contain `FF D9` is reported `Ok` instead of `NotImage`; the
/// distinction is only recoverable with the head read, which the caller
/// performs lazily when this screen fails.
pub fn screen_jpeg_tail_only(
    size: u64,
    tail: &[u8],
    tail_offset: u64,
) -> Result<IntegrityScreening> {
    if tail_offset
        .checked_add(tail.len() as u64)
        .is_none_or(|end| end != size)
    {
        return Err(FileToolsError::BadRequest(
            "JPEG tail screen window must end exactly at the object size".into(),
        ));
    }
    if find_eoi_backward(tail).is_some() {
        Ok(IntegrityScreening::ok())
    } else {
        Ok(IntegrityScreening::problem(
            IntegrityVerdict::SuspectedTruncated,
            format!("JPEG EOI marker FF D9 not found in the final {JPEG_TAIL_WINDOW_BYTES} bytes"),
        ))
    }
}

/// Persisted resume state for one interrupted integrity scan. One file per
/// (profile, location); `scan_id` guards against a second window taking over
/// the same target while the first is still running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsIntegrityScanCheckpoint {
    pub schema_version: u32,
    pub scan_id: uuid::Uuid,
    pub profile_id: uuid::Uuid,
    pub location: String,
    pub catalog_complete: bool,
    pub shards: Vec<ObsIntegrityShardCheckpoint>,
    pub objects_listed: u64,
    pub objects_matched: u64,
    pub objects_skipped_extension: u64,
    pub probe_bytes_read: u64,
    pub counts: IntegrityVerdictCounts,
    pub problems: Vec<ObsIntegrityScanItem>,
    pub problems_truncated: u64,
    pub saved_at: String,
}

/// Resume state for the whole recursive prefix. Legacy checkpoints can
/// contain one shard per first-level subfolder plus a direct-object shard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsIntegrityShardCheckpoint {
    /// Listing prefix of this shard, e.g. `photos/2024/`.
    pub prefix: String,
    /// `true` once the shard's listing has fully drained.
    pub done: bool,
    /// Continuation token for the next page of an unfinished shard.
    pub next_token: Option<String>,
    /// Objects listed by this shard so far.
    pub listed: u64,
}

impl ObsIntegrityScanCheckpoint {
    /// Version 2 uses one recursive listing. Version 1 stored one delimited
    /// direct-object shard followed by recursive subdirectory shards.
    pub const SCHEMA_VERSION: u32 = 2;

    /// Whether the checkpoint still has work to resume.
    #[must_use]
    pub fn is_resumable(&self) -> bool {
        !self.catalog_complete || self.shards.iter().any(|shard| !shard.done)
    }

    /// Progress ratio helper for display: done shards over total.
    #[must_use]
    pub fn shards_done(&self) -> u64 {
        self.shards.iter().filter(|shard| shard.done).count() as u64
    }
}

/// Lifecycle status of one integrity scan. Mirrors the cleanup scan states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsIntegrityScanStatus {
    Running,
    Cancelling,
    Succeeded,
    Failed,
    Cancelled,
}

impl ObsIntegrityScanStatus {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

/// Latest published state of one integrity scan. Problem items are attached
/// only on the terminal `Succeeded` snapshot so progress events stay small.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsIntegrityScanSnapshot {
    pub scan_id: uuid::Uuid,
    pub revision: u64,
    pub profile_id: uuid::Uuid,
    pub location: String,
    pub status: ObsIntegrityScanStatus,
    /// Whether this scan continued from a persisted checkpoint.
    pub resumed: bool,
    /// Total listing shards discovered by the catalog phase (0 before it).
    pub shards_total: u64,
    /// Listing shards fully drained so far.
    pub shards_done: u64,
    pub pages_listed: u64,
    pub objects_listed: u64,
    pub objects_matched: u64,
    pub objects_checked: u64,
    pub problems_found: u64,
    pub problems_retained: u64,
    pub probe_bytes_read: u64,
    pub elapsed_ms: u64,
    pub result: Option<ObsIntegrityScanResult>,
    pub error: Option<crate::domain::ErrorProjection>,
}

/// In-memory chunked range source that deduplicates overlapping range reads
/// by caching aligned 64 KiB chunks.
#[derive(Debug, Default)]
pub struct ChunkedRangeSource<F> {
    chunks: BTreeMap<u64, Vec<u8>>,
    fetch: F,
}

impl<F> ChunkedRangeSource<F>
where
    F: FnMut(u64, usize) -> Result<Vec<u8>>,
{
    #[must_use]
    pub fn new(fetch: F) -> Self {
        Self {
            chunks: BTreeMap::new(),
            fetch,
        }
    }

    /// Serves a read from cached chunks, fetching aligned 64 KiB chunks on
    /// demand. Returns the requested bytes plus the number of bytes actually
    /// served by the underlying source for this call.
    pub fn fetch_range_cached(&mut self, offset: u64, len: usize) -> Result<(Vec<u8>, usize)> {
        const CHUNK: u64 = 65_536;
        let mut served = Vec::with_capacity(len);
        let mut underlying = 0usize;
        let mut cursor = offset;
        let end = offset.saturating_add(len as u64);
        while cursor < end {
            let chunk_start = cursor - (cursor % CHUNK);
            if !self.chunks.contains_key(&chunk_start) {
                let chunk = (self.fetch)(chunk_start, CHUNK as usize)?;
                underlying += chunk.len();
                if chunk.is_empty() {
                    break;
                }
                self.chunks.insert(chunk_start, chunk);
            }
            let chunk = &self.chunks[&chunk_start];
            let in_chunk = (cursor - chunk_start) as usize;
            if in_chunk >= chunk.len() {
                break;
            }
            let take = (chunk.len() - in_chunk).min((end - cursor) as usize);
            served.extend_from_slice(&chunk[in_chunk..in_chunk + take]);
            cursor += take as u64;
        }
        Ok((served, underlying))
    }
}

impl<F> IntegrityRangeSource for ChunkedRangeSource<F>
where
    F: FnMut(u64, usize) -> Result<Vec<u8>>,
{
    fn fetch_range(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.fetch_range_cached(offset, len).map(|(bytes, _)| bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct VecSource {
        data: Vec<u8>,
    }

    impl IntegrityRangeSource for VecSource {
        fn fetch_range(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
            let offset = offset as usize;
            if offset >= self.data.len() {
                return Ok(Vec::new());
            }
            let end = (offset + len).min(self.data.len());
            Ok(self.data[offset..end].to_vec())
        }
    }

    fn screen_tiff_bytes(data: &[u8]) -> IntegrityScreening {
        let mut source = VecSource {
            data: data.to_vec(),
        };
        let mut budget = IntegrityFetchBudget::new();
        screen_tiff(&mut source, data.len() as u64, &mut budget).unwrap()
    }

    fn jpeg_with_tail_padding(padding: usize) -> Vec<u8> {
        let mut data = vec![0xFF, 0xD8];
        data.extend_from_slice(&[0x00; 64]);
        data.extend_from_slice(&[0xFF, 0xD9]);
        data.extend_from_slice(&vec![0x42; padding]);
        data
    }

    #[test]
    fn classifies_extensions_case_insensitively() {
        assert_eq!(
            IntegrityFormat::from_key("a/b/c.JPG"),
            Some(IntegrityFormat::Jpeg)
        );
        assert_eq!(
            IntegrityFormat::from_key("x.Jpeg"),
            Some(IntegrityFormat::Jpeg)
        );
        assert_eq!(
            IntegrityFormat::from_key("x.tif"),
            Some(IntegrityFormat::Tiff)
        );
        assert_eq!(
            IntegrityFormat::from_key("x.TIFF"),
            Some(IntegrityFormat::Tiff)
        );
        assert_eq!(IntegrityFormat::from_key("x.png"), None);
        assert_eq!(IntegrityFormat::from_key("noext"), None);
        assert_eq!(IntegrityFormat::from_key("a.tar.gz"), None);
    }

    #[test]
    fn screens_jpeg_ok_when_eoi_in_tail_window() {
        let data = jpeg_with_tail_padding(16);
        let verdict = screen_jpeg(data.len() as u64, &data, &data, 0).unwrap();
        assert_eq!(verdict.verdict, IntegrityVerdict::Ok);
    }

    #[test]
    fn screens_jpeg_truncated_when_eoi_missing() {
        let mut data = jpeg_with_tail_padding(0);
        data.pop();
        data.pop();
        let verdict = screen_jpeg(data.len() as u64, &data, &data, 0).unwrap();
        assert_eq!(verdict.verdict, IntegrityVerdict::SuspectedTruncated);
    }

    #[test]
    fn screens_jpeg_not_image_for_foreign_magic() {
        let data = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0xFF, 0xD9];
        let verdict = screen_jpeg(data.len() as u64, &data, &data, 0).unwrap();
        assert_eq!(verdict.verdict, IntegrityVerdict::NotImage);
    }

    #[test]
    fn screens_jpeg_with_split_head_and_tail_windows() {
        let data = jpeg_with_tail_padding(8);
        let head = &data[..2];
        let tail_offset = (data.len() - 64).max(2) as u64;
        let tail = &data[tail_offset as usize..];
        let verdict = screen_jpeg(data.len() as u64, head, tail, tail_offset).unwrap();
        assert_eq!(verdict.verdict, IntegrityVerdict::Ok);
    }

    #[test]
    fn screens_jpeg_rejects_misaligned_tail_window() {
        let data = jpeg_with_tail_padding(8);
        let tail = &data[data.len() - 16..];
        let error = screen_jpeg(data.len() as u64, &data[..2], tail, 4).unwrap_err();
        assert!(error.to_string().contains("tail window"));
    }

    fn push_u16(data: &mut Vec<u8>, value: u16) {
        data.extend_from_slice(&value.to_le_bytes());
    }

    fn push_u32(data: &mut Vec<u8>, value: u32) {
        data.extend_from_slice(&value.to_le_bytes());
    }

    /// Builds a minimal classic little-endian TIFF with one strip.
    fn build_tiff(image_len: u32) -> Vec<u8> {
        // Layout: header(8) IFD(2 + 12*3 + 4) image.
        let entry_count = 3u16;
        let ifd_len = 2 + 12 * entry_count as usize + 4;
        let image_offset = 8 + ifd_len;
        let mut data = Vec::new();
        data.extend_from_slice(b"II");
        push_u16(&mut data, 42);
        push_u32(&mut data, 8);
        push_u16(&mut data, entry_count);
        // ImageWidth = 1.
        push_u16(&mut data, 256);
        push_u16(&mut data, 3);
        push_u32(&mut data, 1);
        push_u16(&mut data, 1);
        push_u16(&mut data, 0);
        // StripOffsets = image_offset.
        push_u16(&mut data, 273);
        push_u16(&mut data, 4);
        push_u32(&mut data, 1);
        push_u32(&mut data, image_offset as u32);
        // StripByteCounts = image_len.
        push_u16(&mut data, 279);
        push_u16(&mut data, 4);
        push_u32(&mut data, 1);
        push_u32(&mut data, image_len);
        // NextIFD = 0.
        push_u32(&mut data, 0);
        debug_assert_eq!(data.len(), image_offset);
        data.extend(std::iter::repeat_n(0x7Fu8, image_len as usize));
        data
    }

    #[test]
    fn screens_tiff_ok_when_extents_fit() {
        let screening = screen_tiff_bytes(&build_tiff(16));
        assert_eq!(screening.verdict, IntegrityVerdict::Ok);
    }

    #[test]
    fn screens_tiff_truncated_when_extent_crosses_end() {
        // Cut 8 bytes off the strip payload: offset + count now exceeds size.
        let mut truncated = build_tiff(16);
        truncated.truncate(truncated.len() - 8);
        let screening = screen_tiff_bytes(&truncated);
        assert_eq!(screening.verdict, IntegrityVerdict::Truncated);
    }

    #[test]
    fn screens_tiff_truncated_when_strip_offset_beyond_size() {
        let mut corrupt = build_tiff(4);
        let field = 8 + 2 + 12 + 8; // header + count + first entry + value slot
        corrupt[field..field + 4].copy_from_slice(&1_000_000u32.to_le_bytes());
        let screening = screen_tiff_bytes(&corrupt);
        assert_eq!(screening.verdict, IntegrityVerdict::Truncated);
    }

    #[test]
    fn screens_tiff_ok_when_counts_missing_but_offsets_fit() {
        // Drop the StripByteCounts entry: only start-bounds are checkable.
        let full = build_tiff(16);
        let mut data = Vec::new();
        data.extend_from_slice(&full[..8]);
        push_u16(&mut data, 2);
        data.extend_from_slice(&full[8 + 2..8 + 2 + 24]);
        push_u32(&mut data, 0);
        data.extend_from_slice(&full[8 + 2 + 36..]);
        let screening = screen_tiff_bytes(&data);
        assert_eq!(screening.verdict, IntegrityVerdict::Ok);
    }

    #[test]
    fn screens_tiff_not_image_for_foreign_magic() {
        let mut data = vec![0x89, b'P', b'N', b'G'];
        data.extend_from_slice(&[0; 64]);
        let screening = screen_tiff_bytes(&data);
        assert_eq!(screening.verdict, IntegrityVerdict::NotImage);
    }

    #[test]
    fn screens_tiff_unsupported_for_bigtiff() {
        let mut data = Vec::new();
        data.extend_from_slice(b"II");
        push_u16(&mut data, 43);
        push_u32(&mut data, 16);
        data.extend_from_slice(&[0; 32]);
        let screening = screen_tiff_bytes(&data);
        assert_eq!(screening.verdict, IntegrityVerdict::Unsupported);
    }

    #[test]
    fn screens_tiff_unsupported_when_no_offsets_declared() {
        let mut data = Vec::new();
        data.extend_from_slice(b"II");
        push_u16(&mut data, 42);
        push_u32(&mut data, 8);
        push_u16(&mut data, 1);
        // ImageWidth only: no strip/tile offsets anywhere.
        push_u16(&mut data, 256);
        push_u16(&mut data, 3);
        push_u32(&mut data, 1);
        push_u16(&mut data, 1);
        push_u16(&mut data, 0);
        push_u32(&mut data, 0);
        data.extend_from_slice(&[0; 8]);
        let screening = screen_tiff_bytes(&data);
        assert_eq!(screening.verdict, IntegrityVerdict::Unsupported);
    }

    #[test]
    fn screens_tiff_truncated_when_ifd_cut_off() {
        let mut truncated = build_tiff(64);
        truncated.truncate(10);
        let screening = screen_tiff_bytes(&truncated);
        assert_eq!(screening.verdict, IntegrityVerdict::Truncated);
    }

    #[test]
    fn screens_tiff_with_indirect_offset_arrays() {
        let mut data = Vec::new();
        data.extend_from_slice(b"II");
        push_u16(&mut data, 42);
        push_u32(&mut data, 8);
        push_u16(&mut data, 2);
        let offsets_array_offset = 8 + 2 + 2 * 12 + 4;
        let image_offset = offsets_array_offset + 8 + 8;
        // StripOffsets: LONG[2] stored indirectly.
        push_u16(&mut data, 273);
        push_u16(&mut data, 4);
        push_u32(&mut data, 2);
        push_u32(&mut data, offsets_array_offset as u32);
        // StripByteCounts: LONG[2] stored indirectly.
        push_u16(&mut data, 279);
        push_u16(&mut data, 4);
        push_u32(&mut data, 2);
        push_u32(&mut data, offsets_array_offset as u32 + 8);
        push_u32(&mut data, 0);
        debug_assert_eq!(data.len(), offsets_array_offset);
        push_u32(&mut data, image_offset as u32);
        push_u32(&mut data, image_offset as u32 + 4);
        push_u32(&mut data, 4);
        push_u32(&mut data, 4);
        debug_assert_eq!(data.len(), image_offset);
        data.extend_from_slice(&[0xA5; 8]);
        let screening = screen_tiff_bytes(&data);
        assert_eq!(screening.verdict, IntegrityVerdict::Ok);
    }

    #[test]
    fn screens_tiff_budget_exhaustion_is_unsupported() {
        // A structure that needs more range reads than the budget allows is
        // reported as Unsupported instead of failing the whole scan.
        let mut data = Vec::new();
        data.extend_from_slice(b"II");
        push_u16(&mut data, 42);
        push_u32(&mut data, 8);
        data.extend_from_slice(&[0; 8]);
        let mut source = VecSource { data: data.clone() };
        let mut budget = IntegrityFetchBudget {
            fetches: 0,
            bytes: 0,
        };
        let screening = screen_tiff(&mut source, data.len() as u64, &mut budget).unwrap();
        assert_eq!(screening.verdict, IntegrityVerdict::Unsupported);
    }

    #[test]
    fn counts_record_every_verdict() {
        let mut counts = IntegrityVerdictCounts::default();
        for verdict in [
            IntegrityVerdict::Ok,
            IntegrityVerdict::ZeroByte,
            IntegrityVerdict::TooSmall,
            IntegrityVerdict::NotImage,
            IntegrityVerdict::Truncated,
            IntegrityVerdict::SuspectedTruncated,
            IntegrityVerdict::Unsupported,
            IntegrityVerdict::CheckFailed,
        ] {
            counts.record(verdict);
        }
        assert_eq!(counts.total(), 8);
        assert_eq!(counts.truncated, 1);
        assert_eq!(counts.ok, 1);
    }

    #[test]
    fn chunked_range_source_deduplicates_reads() {
        let reads = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let counter = reads.clone();
        let data: Vec<u8> = (0..128u8).collect();
        let backing = data.clone();
        let mut source = ChunkedRangeSource::new(move |offset, len| {
            counter.set(counter.get() + 1);
            let offset = offset as usize;
            let end = (offset + len).min(backing.len());
            Ok(backing[offset.min(backing.len())..end].to_vec())
        });
        let (first, served_first) = source.fetch_range_cached(0, 10).unwrap();
        assert_eq!(first, data[..10]);
        assert_eq!(served_first, data.len());
        let (second, served_second) = source.fetch_range_cached(5, 10).unwrap();
        assert_eq!(second, data[5..15]);
        assert_eq!(served_second, 0);
        assert_eq!(reads.get(), 1);
    }

    #[test]
    fn screens_jpeg_tail_only_fast_path() {
        let data = jpeg_with_tail_padding(16);
        let tail_offset = 2u64;
        let tail = &data[tail_offset as usize..];
        let screening = screen_jpeg_tail_only(data.len() as u64, tail, tail_offset).unwrap();
        assert_eq!(screening.verdict, IntegrityVerdict::Ok);

        let mut cut = jpeg_with_tail_padding(0);
        cut.pop();
        cut.pop();
        let screening = screen_jpeg_tail_only(cut.len() as u64, &cut[2..], 2).unwrap();
        assert_eq!(screening.verdict, IntegrityVerdict::SuspectedTruncated);
    }

    #[test]
    fn screens_jpeg_tail_only_rejects_misaligned_window() {
        let data = jpeg_with_tail_padding(8);
        let error = screen_jpeg_tail_only(data.len() as u64, &data[..8], 0).unwrap_err();
        assert!(error.to_string().contains("tail screen window"));
    }

    #[test]
    fn checkpoint_roundtrips_and_reports_resumability() {
        let checkpoint = ObsIntegrityScanCheckpoint {
            schema_version: ObsIntegrityScanCheckpoint::SCHEMA_VERSION,
            scan_id: uuid::Uuid::new_v4(),
            profile_id: uuid::Uuid::new_v4(),
            location: "s3://example-bucket/photos/".into(),
            catalog_complete: true,
            shards: vec![
                ObsIntegrityShardCheckpoint {
                    prefix: "photos/2024/".into(),
                    done: true,
                    next_token: None,
                    listed: 10,
                },
                ObsIntegrityShardCheckpoint {
                    prefix: "photos/2025/".into(),
                    done: false,
                    next_token: Some("token-2".into()),
                    listed: 4,
                },
            ],
            objects_listed: 14,
            objects_matched: 14,
            objects_skipped_extension: 0,
            probe_bytes_read: 4096,
            counts: IntegrityVerdictCounts::default(),
            problems: Vec::new(),
            problems_truncated: 0,
            saved_at: "2026-11-02T00:00:00Z".into(),
        };
        assert!(checkpoint.is_resumable());
        assert_eq!(checkpoint.shards_done(), 1);
        let encoded = serde_json::to_string(&checkpoint).unwrap();
        let decoded: ObsIntegrityScanCheckpoint = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, checkpoint);

        let mut finished = checkpoint.clone();
        finished.shards[1].done = true;
        assert!(!finished.is_resumable());
    }

    #[test]
    fn verdict_problem_flag_excludes_ok() {
        assert!(!IntegrityVerdict::Ok.is_problem());
        assert!(IntegrityVerdict::Truncated.is_problem());
        assert!(IntegrityVerdict::CheckFailed.is_problem());
    }
}
