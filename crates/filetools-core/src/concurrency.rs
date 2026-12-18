use crate::{
    domain::{ConcurrencyOverrides, ConcurrencySnapshot, ConcurrencyValues},
    error::{FileToolsError, Result},
};

pub const CONCURRENCY_POLICY_VERSION: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConcurrencyLimits {
    pub task_slots: usize,
    pub filesystem_workers: usize,
    pub hash_workers: usize,
    pub aws_s3_max_concurrent_requests: usize,
}

impl Default for ConcurrencyLimits {
    fn default() -> Self {
        Self {
            task_slots: 8,
            filesystem_workers: 32,
            hash_workers: 32,
            aws_s3_max_concurrent_requests: 32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcurrencyPolicy {
    cpu_threads: usize,
    limits: ConcurrencyLimits,
    recommended: ConcurrencyValues,
}

impl ConcurrencyPolicy {
    pub fn new(cpu_threads: usize, limits: ConcurrencyLimits) -> Self {
        let cpu_threads = cpu_threads.max(1);
        let limits = ConcurrencyLimits {
            task_slots: limits.task_slots.clamp(1, 32),
            filesystem_workers: limits.filesystem_workers.clamp(1, 64),
            hash_workers: limits.hash_workers.clamp(1, 64),
            aws_s3_max_concurrent_requests: limits.aws_s3_max_concurrent_requests.clamp(1, 32),
        };
        let ceil_div = |value: usize, divisor: usize| value.saturating_add(divisor - 1) / divisor;
        let recommended = ConcurrencyValues {
            // Task workers are I/O-bound (copy streams or one AWS CLI process
            // each), so keep a floor of two parallel tasks on small machines;
            // only queued admission waits, running tasks never block each other.
            task_slots: ceil_div(cpu_threads, 4).clamp(2, 8).min(limits.task_slots),
            filesystem_copy_workers: cpu_threads
                .saturating_mul(2)
                .max(1)
                .min(limits.filesystem_workers),
            filesystem_stats_workers: cpu_threads.max(1).min(limits.filesystem_workers),
            hash_workers: ceil_div(cpu_threads, 2).max(1).min(limits.hash_workers),
            aws_s3_max_concurrent_requests: cpu_threads
                .clamp(1, 32)
                .min(limits.aws_s3_max_concurrent_requests),
        };
        Self {
            cpu_threads,
            limits,
            recommended,
        }
    }

    pub fn for_current_system(limits: ConcurrencyLimits) -> Self {
        let cpu_threads = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        Self::new(cpu_threads, limits)
    }

    pub fn snapshot(&self, overrides: ConcurrencyOverrides) -> Result<ConcurrencySnapshot> {
        validate_override(
            "filesystem_workers",
            overrides.filesystem_workers,
            self.limits.filesystem_workers,
        )?;
        validate_override(
            "aws_s3_max_concurrent_requests",
            overrides.aws_s3_max_concurrent_requests,
            self.limits.aws_s3_max_concurrent_requests,
        )?;
        let mut resolved = self.recommended.clone();
        if let Some(value) = overrides.filesystem_workers {
            resolved.filesystem_copy_workers = value;
            resolved.filesystem_stats_workers = value;
        }
        if let Some(value) = overrides.aws_s3_max_concurrent_requests {
            resolved.aws_s3_max_concurrent_requests = value;
        }
        Ok(ConcurrencySnapshot {
            policy_version: CONCURRENCY_POLICY_VERSION,
            cpu_threads: self.cpu_threads,
            mode: if overrides == ConcurrencyOverrides::default() {
                "auto".into()
            } else {
                "bounded_override".into()
            },
            recommended: self.recommended.clone(),
            overrides,
            resolved,
        })
    }

    pub fn recommended(&self) -> &ConcurrencyValues {
        &self.recommended
    }
}

fn validate_override(name: &str, value: Option<usize>, maximum: usize) -> Result<()> {
    if let Some(value) = value {
        if !(1..=maximum).contains(&value) {
            return Err(FileToolsError::BadRequest(format!(
                "{name} must be between 1 and {maximum}"
            )));
        }
    }
    Ok(())
}
