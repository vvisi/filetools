use serde::{Deserialize, Serialize};

use crate::{
    error::{FileToolsError, Result},
    filesystem::{LocalCopyCapacityPlan, LocalCopyPipelineLimits},
};

pub const TRANSFER_CAPACITY_SCHEMA_VERSION: u32 = 1;
pub const LARGE_TRANSFER_ITEM_THRESHOLD: u64 = 100_000;
pub const RUNTIME_HARD_RESERVE_BYTES: u64 = 512 * 1024 * 1024;

const SQLITE_BASE_BYTES: u64 = 64 * 1024 * 1024;
const SQLITE_WAL_TEMP_BYTES: u64 = 64 * 1024 * 1024;
const LOCAL_MANIFEST_BYTES_PER_ITEM: u64 = 1_536;
const OBS_MANIFEST_BYTES_PER_ITEM: u64 = 1_024;
const FAILURE_DETAIL_BYTES_PER_ITEM: u64 = 768;
const OBS_RUNTIME_BYTES_PER_ITEM: u64 = 512;
const CHECKPOINT_BYTES_PER_SEGMENT: u64 = 4 * 1024;
const SAFETY_MARGIN_NUMERATOR: u64 = 1;
const SAFETY_MARGIN_DENOMINATOR: u64 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferCapacityEngine {
    Local,
    /// AWS CLI v2 backed OBS transfer. Keep the serde alias solely for
    /// decoding historical capacity snapshots.
    #[serde(alias = "obsutil")]
    AwsCli,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferCapacityBasis {
    ExactItemCount,
    LargeScaleMinimum,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferCapacityBreakdown {
    pub manifest_bytes: u64,
    pub checkpoint_bytes: u64,
    pub sqlite_wal_bytes: u64,
    pub failure_detail_bytes: u64,
    pub obs_runtime_bytes: u64,
    pub safety_margin_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferCapacityEstimate {
    pub schema_version: u32,
    pub engine: TransferCapacityEngine,
    pub basis: TransferCapacityBasis,
    pub item_count: Option<u64>,
    pub large_mode: bool,
    pub estimated_peak_memory_bytes: u64,
    pub required_bytes: u64,
    pub runtime_hard_reserve_bytes: u64,
    pub available_bytes: Option<u64>,
    pub sufficient: Option<bool>,
    pub task_data_root: String,
    #[serde(default)]
    pub destinations: Vec<DestinationCapacity>,
    pub breakdown: TransferCapacityBreakdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationCapacity {
    #[serde(default)]
    pub shares_task_volume: bool,
    pub path: String,
    pub required_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
}

impl TransferCapacityEstimate {
    pub fn project(
        item_count: Option<u64>,
        engine: TransferCapacityEngine,
        average_path_bytes: usize,
        copy_workers: usize,
    ) -> Result<Self> {
        let segment_entries = match engine {
            TransferCapacityEngine::Local => LocalCopyPipelineLimits::default().segment_entries,
            TransferCapacityEngine::AwsCli => 100_000,
        };
        let segment_entries_u64 = u64::try_from(segment_entries).map_err(|_| {
            FileToolsError::BadRequest("capacity segment entry bound is too large".into())
        })?;
        let projected_items = item_count.unwrap_or(segment_entries_u64);
        let segment_count = projected_items
            .checked_add(segment_entries_u64.saturating_sub(1))
            .ok_or_else(|| FileToolsError::BadRequest("capacity item count overflow".into()))?
            / segment_entries_u64;
        let manifest_per_item = match engine {
            TransferCapacityEngine::Local => LOCAL_MANIFEST_BYTES_PER_ITEM,
            TransferCapacityEngine::AwsCli => OBS_MANIFEST_BYTES_PER_ITEM,
        };
        let manifest_bytes = projected_items.saturating_mul(manifest_per_item);
        let checkpoint_bytes = segment_count.saturating_mul(CHECKPOINT_BYTES_PER_SEGMENT);
        let sqlite_wal_bytes = SQLITE_BASE_BYTES.saturating_add(SQLITE_WAL_TEMP_BYTES);
        let failure_detail_bytes = projected_items.saturating_mul(FAILURE_DETAIL_BYTES_PER_ITEM);
        let obs_runtime_bytes = match engine {
            TransferCapacityEngine::Local => 0,
            TransferCapacityEngine::AwsCli => {
                projected_items.saturating_mul(OBS_RUNTIME_BYTES_PER_ITEM)
            }
        };
        let subtotal = manifest_bytes
            .saturating_add(checkpoint_bytes)
            .saturating_add(sqlite_wal_bytes)
            .saturating_add(failure_detail_bytes)
            .saturating_add(obs_runtime_bytes)
            .saturating_add(RUNTIME_HARD_RESERVE_BYTES);
        let safety_margin_bytes =
            subtotal.saturating_mul(SAFETY_MARGIN_NUMERATOR) / SAFETY_MARGIN_DENOMINATOR;
        let required_bytes = subtotal.saturating_add(safety_margin_bytes);
        let basis = if item_count.is_some() {
            TransferCapacityBasis::ExactItemCount
        } else {
            TransferCapacityBasis::LargeScaleMinimum
        };
        let estimated_peak_memory_bytes = LocalCopyCapacityPlan::project(
            projected_items,
            average_path_bytes,
            LocalCopyPipelineLimits::default(),
            copy_workers.max(1),
        )?
        .estimated_peak_bytes;
        Ok(Self {
            schema_version: TRANSFER_CAPACITY_SCHEMA_VERSION,
            engine,
            basis,
            item_count,
            large_mode: item_count.is_none_or(|count| count >= LARGE_TRANSFER_ITEM_THRESHOLD),
            estimated_peak_memory_bytes,
            required_bytes,
            runtime_hard_reserve_bytes: RUNTIME_HARD_RESERVE_BYTES,
            available_bytes: None,
            sufficient: None,
            task_data_root: String::new(),
            destinations: Vec::new(),
            breakdown: TransferCapacityBreakdown {
                manifest_bytes,
                checkpoint_bytes,
                sqlite_wal_bytes,
                failure_detail_bytes,
                obs_runtime_bytes,
                safety_margin_bytes,
            },
        })
    }

    pub fn bind_environment(
        mut self,
        task_data_root: impl Into<String>,
        available_bytes: Option<u64>,
    ) -> Self {
        self.task_data_root = task_data_root.into();
        self.available_bytes = available_bytes;
        self.sufficient = available_bytes.map(|available| available >= self.required_bytes);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_capacity_is_memory_bounded_across_scale_tiers() {
        let tiers = [100_000, 1_000_000, 10_000_000, 100_000_000];
        let plans = tiers
            .into_iter()
            .map(|items| {
                TransferCapacityEstimate::project(
                    Some(items),
                    TransferCapacityEngine::Local,
                    260,
                    32,
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        assert!(plans
            .iter()
            .all(|plan| plan.estimated_peak_memory_bytes <= 512 * 1024 * 1024));
        assert_eq!(
            plans.first().unwrap().estimated_peak_memory_bytes,
            plans.last().unwrap().estimated_peak_memory_bytes
        );
        assert!(plans
            .windows(2)
            .all(|pair| pair[1].required_bytes > pair[0].required_bytes));
    }

    #[test]
    fn unknown_workloads_use_a_large_scale_minimum_reserve() {
        let plan = TransferCapacityEstimate::project(None, TransferCapacityEngine::AwsCli, 260, 32)
            .unwrap()
            .bind_environment("C:\\app\\transfer-data", Some(1024));
        assert_eq!(plan.basis, TransferCapacityBasis::LargeScaleMinimum);
        assert!(plan.large_mode);
        let one_segment = TransferCapacityEstimate::project(
            Some(100_000),
            TransferCapacityEngine::AwsCli,
            260,
            32,
        )
        .unwrap();
        assert_eq!(plan.required_bytes, one_segment.required_bytes);
        assert_eq!(plan.sufficient, Some(false));
    }
}
