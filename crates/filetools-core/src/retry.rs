use crate::error::{FileToolsError, Result};
use serde::{de::Error as _, Deserialize, Deserializer, Serialize};
use std::time::Duration;

pub trait Sleeper: Send + Sync {
    fn sleep(&self, duration: Duration);
}

#[derive(Debug, Default)]
pub struct ThreadSleeper;

impl Sleeper for ThreadSleeper {
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RetryPolicy {
    max_retries: u32,
    initial_delay_ms: u64,
    maximum_delay_ms: u64,
}

impl<'de> Deserialize<'de> for RetryPolicy {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RetryPolicyDto {
            max_retries: u32,
            initial_delay_ms: u64,
            maximum_delay_ms: u64,
        }

        let value = RetryPolicyDto::deserialize(deserializer)?;
        Self::new(
            value.max_retries,
            Duration::from_millis(value.initial_delay_ms),
            Duration::from_millis(value.maximum_delay_ms),
        )
        .map_err(D::Error::custom)
    }
}

impl RetryPolicy {
    pub fn new(max_retries: u32, initial_delay: Duration, maximum_delay: Duration) -> Result<Self> {
        if max_retries > 5 {
            return Err(FileToolsError::BadRequest(
                "max_retries must be between 0 and 5".into(),
            ));
        }
        if initial_delay.is_zero() || maximum_delay < initial_delay {
            return Err(FileToolsError::BadRequest(
                "retry delays must be positive and ordered".into(),
            ));
        }
        Ok(Self {
            max_retries,
            initial_delay_ms: initial_delay.as_millis().try_into().unwrap_or(u64::MAX),
            maximum_delay_ms: maximum_delay.as_millis().try_into().unwrap_or(u64::MAX),
        })
    }

    pub fn attempts(&self) -> u32 {
        self.max_retries.saturating_add(1)
    }

    pub fn delay_before(&self, retry_index: u32) -> Duration {
        let multiplier = 1_u64.checked_shl(retry_index.min(63)).unwrap_or(u64::MAX);
        Duration::from_millis(
            self.initial_delay_ms
                .saturating_mul(multiplier)
                .min(self.maximum_delay_ms),
        )
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_delay_ms: 250,
            maximum_delay_ms: 5_000,
        }
    }
}

pub fn retry<T, E>(
    policy: &RetryPolicy,
    sleeper: &dyn Sleeper,
    mut operation: impl FnMut(u32) -> std::result::Result<T, E>,
    mut should_retry: impl FnMut(&E, u32) -> bool,
) -> std::result::Result<T, E> {
    for attempt in 0..policy.attempts() {
        match operation(attempt) {
            Ok(value) => return Ok(value),
            Err(error) if attempt < policy.max_retries && should_retry(&error, attempt) => {
                sleeper.sleep(policy.delay_before(attempt));
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("retry loop always returns within the configured attempt count")
}
