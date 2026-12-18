use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Statistics {
    pub discovered: u64,
    pub processed: u64,
    pub copied: u64,
    pub moved: u64,
    pub deleted: u64,
    pub skipped: u64,
    pub failed: u64,
    pub bytes: u64,
    pub total_bytes: u64,
    pub duration_ms: u64,
    pub speed_bytes_per_second: u64,
    pub retries: u64,
    pub directories: u64,
    pub reparse_skips: u64,
    pub extensions: BTreeMap<String, u64>,
}

impl Statistics {
    pub fn set_duration(&mut self, duration: Duration) {
        self.duration_ms = duration.as_millis().try_into().unwrap_or(u64::MAX);
        self.recalculate_speed();
    }

    pub fn recalculate_speed(&mut self) {
        self.speed_bytes_per_second = Self::calculate_speed(self.bytes, self.duration_ms);
    }

    pub fn record_retry(&mut self) {
        self.retries = self.retries.saturating_add(1);
    }

    pub fn calculate_speed(bytes: u64, duration_ms: u64) -> u64 {
        if duration_ms == 0 {
            return 0;
        }
        u64::try_from(u128::from(bytes).saturating_mul(1_000) / u128::from(duration_ms))
            .unwrap_or(u64::MAX)
    }

    pub fn merge(&mut self, other: &Self) {
        self.discovered = self.discovered.saturating_add(other.discovered);
        self.processed = self.processed.saturating_add(other.processed);
        self.copied = self.copied.saturating_add(other.copied);
        self.moved = self.moved.saturating_add(other.moved);
        self.deleted = self.deleted.saturating_add(other.deleted);
        self.skipped = self.skipped.saturating_add(other.skipped);
        self.failed = self.failed.saturating_add(other.failed);
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.total_bytes = self.total_bytes.saturating_add(other.total_bytes);
        self.duration_ms = self.duration_ms.saturating_add(other.duration_ms);
        self.retries = self.retries.saturating_add(other.retries);
        self.directories = self.directories.saturating_add(other.directories);
        self.reparse_skips = self.reparse_skips.saturating_add(other.reparse_skips);
        for (extension, count) in &other.extensions {
            let current = self.extensions.entry(extension.clone()).or_default();
            *current = current.saturating_add(*count);
        }
        self.recalculate_speed();
    }

    pub const fn is_success(&self) -> bool {
        self.failed == 0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressSnapshot {
    pub phase: String,
    pub current: u64,
    pub total: Option<u64>,
    pub statistics: Statistics,
}
