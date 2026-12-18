use serde::{Deserialize, Serialize};
use thiserror::Error;

pub type Result<T> = std::result::Result<T, FileToolsError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    FtBadRequest,
    FtNotFound,
    FtTaskQueueFull,
    FtShuttingDown,
    FtSessionUnauthorized,
    FtConfirmationRequired,
    FtConfirmationInvalid,
    FtObsBoundaryConflict,
    FtTransferUnsupported,
    FtObsVerifyUnsupported,
    FtAwsCliIncompatible,
    FtAwsCliInstallFailed,
    FtObsutilIncompatible,
    FtObsutilUpdateFailed,
    FtObsAccessDenied,
    FtObsServiceError,
    FtLocalBoundaryConflict,
    FtSymlinkEscape,
    FtTargetConflict,
    FtManifestCorrupt,
    FtInsufficientStorage,
    FtCancelled,
    FtTimeout,
    FtSecretUnavailable,
    FtDatabaseError,
    FtExportError,
    FtLegacyResetUnsafe,
    FtLegacyResetFailed,
    FtIoError,
    FtInternalError,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FtBadRequest => "FT_BAD_REQUEST",
            Self::FtNotFound => "FT_NOT_FOUND",
            Self::FtTaskQueueFull => "FT_TASK_QUEUE_FULL",
            Self::FtShuttingDown => "FT_SHUTTING_DOWN",
            Self::FtSessionUnauthorized => "FT_SESSION_UNAUTHORIZED",
            Self::FtConfirmationRequired => "FT_CONFIRMATION_REQUIRED",
            Self::FtConfirmationInvalid => "FT_CONFIRMATION_INVALID",
            Self::FtObsBoundaryConflict => "FT_OBS_BOUNDARY_CONFLICT",
            Self::FtTransferUnsupported => "FT_TRANSFER_UNSUPPORTED",
            Self::FtObsVerifyUnsupported => "FT_OBS_VERIFY_UNSUPPORTED",
            Self::FtAwsCliIncompatible => "FT_AWS_CLI_INCOMPATIBLE",
            Self::FtAwsCliInstallFailed => "FT_AWS_CLI_INSTALL_FAILED",
            Self::FtObsutilIncompatible => "FT_OBSUTIL_INCOMPATIBLE",
            Self::FtObsutilUpdateFailed => "FT_OBSUTIL_UPDATE_FAILED",
            Self::FtObsAccessDenied => "FT_OBS_ACCESS_DENIED",
            Self::FtObsServiceError => "FT_OBS_SERVICE_ERROR",
            Self::FtLocalBoundaryConflict => "FT_LOCAL_BOUNDARY_CONFLICT",
            Self::FtSymlinkEscape => "FT_SYMLINK_ESCAPE",
            Self::FtTargetConflict => "FT_TARGET_CONFLICT",
            Self::FtManifestCorrupt => "FT_MANIFEST_CORRUPT",
            Self::FtInsufficientStorage => "FT_INSUFFICIENT_STORAGE",
            Self::FtCancelled => "FT_CANCELLED",
            Self::FtTimeout => "FT_TIMEOUT",
            Self::FtSecretUnavailable => "FT_SECRET_UNAVAILABLE",
            Self::FtDatabaseError => "FT_DATABASE_ERROR",
            Self::FtExportError => "FT_EXPORT_ERROR",
            Self::FtLegacyResetUnsafe => "FT_LEGACY_RESET_UNSAFE",
            Self::FtLegacyResetFailed => "FT_LEGACY_RESET_FAILED",
            Self::FtIoError => "FT_IO_ERROR",
            Self::FtInternalError => "FT_INTERNAL_ERROR",
        }
    }
}

#[derive(Debug, Error)]
pub enum FileToolsError {
    #[error("invalid request: {0}")]
    BadRequest(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("task queue is full")]
    TaskQueueFull,
    #[error("service is shutting down")]
    ShuttingDown,
    #[error("session authentication failed")]
    Unauthorized,
    #[error("confirmation required: {0}")]
    ConfirmationRequired(String),
    #[error("invalid confirmation: {0}")]
    InvalidConfirmation(String),
    #[error("OBS boundary conflict: {0}")]
    ObsBoundaryConflict(String),
    #[error("unsupported transfer: {0}")]
    UnsupportedTransfer(String),
    #[error("unsupported OBS verification: {0}")]
    ObsVerificationUnsupported(String),
    #[error("AWS CLI is not compatible: {0}")]
    AwsCliIncompatible(String),
    #[error("AWS CLI installation failed: {0}")]
    AwsCliInstall(String),
    #[cfg(any(test, debug_assertions))]
    #[error("obsutil is not executable: {0}")]
    ObsutilIncompatible(String),
    #[cfg(any(test, debug_assertions))]
    #[error("obsutil update failed: {0}")]
    ObsutilUpdate(String),
    #[error("OBS access denied: {0}")]
    ObsAccessDenied(String),
    #[error("OBS service error: {0}")]
    ObsServiceError(String),
    #[error("local path boundary conflict: {0}")]
    LocalBoundaryConflict(String),
    #[error("symbolic link or reparse-point escape is forbidden: {0}")]
    SymlinkEscape(String),
    #[error("target conflict: {0}")]
    TargetConflict(String),
    #[error("transfer manifest is corrupt: {0}")]
    ManifestCorrupt(String),
    #[error("insufficient task storage: {0}")]
    InsufficientStorage(String),
    #[error("operation cancelled")]
    Cancelled,
    #[error("operation timed out: {0}")]
    Timeout(String),
    #[error("secret unavailable: {0}")]
    SecretUnavailable(String),
    #[error("export failed: {0}")]
    Export(String),
    #[error("legacy reset refused: {0}")]
    LegacyResetUnsafe(String),
    #[error("legacy reset failed: {0}")]
    LegacyResetFailed(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("internal error: {0}")]
    Internal(String),
}

impl FileToolsError {
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::BadRequest(_) => ErrorCode::FtBadRequest,
            Self::NotFound(_) => ErrorCode::FtNotFound,
            Self::TaskQueueFull => ErrorCode::FtTaskQueueFull,
            Self::ShuttingDown => ErrorCode::FtShuttingDown,
            Self::Unauthorized => ErrorCode::FtSessionUnauthorized,
            Self::ConfirmationRequired(_) => ErrorCode::FtConfirmationRequired,
            Self::InvalidConfirmation(_) => ErrorCode::FtConfirmationInvalid,
            Self::ObsBoundaryConflict(_) => ErrorCode::FtObsBoundaryConflict,
            Self::UnsupportedTransfer(_) => ErrorCode::FtTransferUnsupported,
            Self::ObsVerificationUnsupported(_) => ErrorCode::FtObsVerifyUnsupported,
            Self::AwsCliIncompatible(_) => ErrorCode::FtAwsCliIncompatible,
            Self::AwsCliInstall(_) => ErrorCode::FtAwsCliInstallFailed,
            #[cfg(any(test, debug_assertions))]
            Self::ObsutilIncompatible(_) => ErrorCode::FtObsutilIncompatible,
            #[cfg(any(test, debug_assertions))]
            Self::ObsutilUpdate(_) => ErrorCode::FtObsutilUpdateFailed,
            Self::ObsAccessDenied(_) => ErrorCode::FtObsAccessDenied,
            Self::ObsServiceError(_) => ErrorCode::FtObsServiceError,
            Self::LocalBoundaryConflict(_) => ErrorCode::FtLocalBoundaryConflict,
            Self::SymlinkEscape(_) => ErrorCode::FtSymlinkEscape,
            Self::TargetConflict(_) => ErrorCode::FtTargetConflict,
            Self::ManifestCorrupt(_) => ErrorCode::FtManifestCorrupt,
            Self::InsufficientStorage(_) => ErrorCode::FtInsufficientStorage,
            Self::Cancelled => ErrorCode::FtCancelled,
            Self::Timeout(_) => ErrorCode::FtTimeout,
            Self::SecretUnavailable(_) => ErrorCode::FtSecretUnavailable,
            Self::Export(_) => ErrorCode::FtExportError,
            Self::LegacyResetUnsafe(_) => ErrorCode::FtLegacyResetUnsafe,
            Self::LegacyResetFailed(_) => ErrorCode::FtLegacyResetFailed,
            Self::Sqlite(_) => ErrorCode::FtDatabaseError,
            Self::Io(_) => ErrorCode::FtIoError,
            Self::Json(_) | Self::Internal(_) => ErrorCode::FtInternalError,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_errors_map_to_a_dedicated_code() {
        let crc_error = FileToolsError::Io(std::io::Error::from_raw_os_error(23));
        assert_eq!(crc_error.code(), ErrorCode::FtIoError);
        assert_eq!(crc_error.code().as_str(), "FT_IO_ERROR");

        assert_eq!(
            FileToolsError::Internal("boom".into()).code(),
            ErrorCode::FtInternalError
        );
        assert_eq!(
            FileToolsError::Json(serde_json::Error::io(std::io::Error::other("boom"))).code(),
            ErrorCode::FtInternalError
        );
    }
}
