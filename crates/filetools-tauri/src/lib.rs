#![deny(unsafe_op_in_unsafe_fn)]

pub mod aws_cli_manager;
pub mod commands;
mod drag;
#[cfg(test)]
mod obsutil_manager;
pub mod process;
pub mod secrets;
pub mod service;
pub mod updates;
pub mod windows;

pub use aws_cli_manager::{AwsCliManager, AwsCliManagerConfig};
pub use commands::*;
pub use secrets::PlatformSecretProtector;
pub use service::{
    completion_notification, should_notify_completion, AdapterConfig, AdapterService,
    DiskSpaceProbe, EventSink, SessionEnvelope, BACKGROUND_NOTIFICATION_THRESHOLD_MS,
};
pub use windows::{DpapiProtector, JobObjectControl};
