use crate::{
    error::{FileToolsError, Result},
    paths::is_reparse_or_symlink,
};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

const LEGACY_DIRECTORY_NAME: &str = "Filetools";
const RESET_MARKER_CONTENT: &str = "filetools-tauri2-legacy-reset-v1\n";

#[derive(Debug, Clone)]
pub struct LegacyResetRequest {
    pub local_app_data: PathBuf,
    pub user_profile: PathBuf,
    pub workspace: PathBuf,
    pub data_dir_override: Option<PathBuf>,
    pub completion_marker: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyResetOutcome {
    AlreadyCompleted,
    LegacyDirectoryAbsent,
    Deleted { path: PathBuf },
}

#[derive(Debug, Default)]
pub struct LegacyResetService;

impl LegacyResetService {
    pub fn execute(request: &LegacyResetRequest) -> Result<LegacyResetOutcome> {
        if request.completion_marker.exists() {
            let marker = fs::read_to_string(&request.completion_marker).map_err(|error| {
                FileToolsError::LegacyResetUnsafe(format!(
                    "legacy reset marker cannot be read: {error}"
                ))
            })?;
            if marker != RESET_MARKER_CONTENT {
                return Err(FileToolsError::LegacyResetUnsafe(
                    "legacy reset marker content is invalid".into(),
                ));
            }
            return Ok(LegacyResetOutcome::AlreadyCompleted);
        }
        if request.data_dir_override.is_some() {
            return Err(FileToolsError::LegacyResetUnsafe(
                "FILETOOLS_DATA_DIR override is active".into(),
            ));
        }
        let local_app_data = canonical_directory(&request.local_app_data, "LOCALAPPDATA")?;
        let user_profile = canonical_directory(&request.user_profile, "user profile")?;
        let workspace = canonical_directory(&request.workspace, "workspace")?;
        let expected = local_app_data.join(LEGACY_DIRECTORY_NAME);
        if !expected.exists() {
            write_completion_marker(&request.completion_marker)?;
            return Ok(LegacyResetOutcome::LegacyDirectoryAbsent);
        }
        let metadata = fs::symlink_metadata(&expected)?;
        if !metadata.is_dir() || is_reparse_or_symlink(&metadata) {
            return Err(FileToolsError::LegacyResetUnsafe(
                "legacy path is not a normal directory".into(),
            ));
        }
        let canonical = fs::canonicalize(&expected)?;
        if canonical.parent() != Some(local_app_data.as_path())
            || canonical.file_name().and_then(|value| value.to_str()) != Some(LEGACY_DIRECTORY_NAME)
        {
            return Err(FileToolsError::LegacyResetUnsafe(
                "legacy path does not match the exact default directory".into(),
            ));
        }
        if canonical == local_app_data
            || canonical == user_profile
            || canonical == workspace
            || workspace.starts_with(&canonical)
            || canonical.starts_with(&workspace)
            || canonical.parent().is_none()
        {
            return Err(FileToolsError::LegacyResetUnsafe(
                "legacy path overlaps a protected directory".into(),
            ));
        }
        validate_legacy_markers(&canonical)?;
        fs::remove_dir_all(&canonical).map_err(|error| {
            FileToolsError::LegacyResetFailed(format!("{}: {error}", canonical.display()))
        })?;
        write_completion_marker(&request.completion_marker)?;
        Ok(LegacyResetOutcome::Deleted { path: canonical })
    }
}

fn canonical_directory(path: &Path, name: &str) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(FileToolsError::LegacyResetUnsafe(format!(
            "{name} path is not absolute"
        )));
    }
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| FileToolsError::LegacyResetUnsafe(format!("{name} path does not exist")))?;
    if !metadata.is_dir() || is_reparse_or_symlink(&metadata) {
        return Err(FileToolsError::LegacyResetUnsafe(format!(
            "{name} path is not a normal directory"
        )));
    }
    Ok(fs::canonicalize(path)?)
}

fn validate_legacy_markers(path: &Path) -> Result<()> {
    let database = path.join("filetools.db");
    if !database.is_file() {
        return Err(FileToolsError::LegacyResetUnsafe(
            "legacy database marker filetools.db is missing".into(),
        ));
    }
    let connection = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| {
            FileToolsError::LegacyResetUnsafe(format!(
                "legacy database is not valid SQLite: {error}"
            ))
        })?;
    for table in ["tasks", "task_events", "profiles"] {
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                [table],
                |row| row.get(0),
            )
            .map_err(|error| {
                FileToolsError::LegacyResetUnsafe(format!(
                    "legacy database marker query failed: {error}"
                ))
            })?;
        if count != 1 {
            return Err(FileToolsError::LegacyResetUnsafe(format!(
                "legacy database table marker {table} is missing"
            )));
        }
    }
    let allowed = [
        "filetools.db",
        "filetools.db-shm",
        "filetools.db-wal",
        "tasks",
        "runtime-config",
    ];
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !allowed.contains(&name.as_ref()) {
            return Err(FileToolsError::LegacyResetUnsafe(format!(
                "unexpected legacy marker: {name}"
            )));
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if is_reparse_or_symlink(&metadata) {
            return Err(FileToolsError::LegacyResetUnsafe(format!(
                "legacy directory contains a reparse point: {name}"
            )));
        }
        if metadata.is_dir() {
            validate_no_reparse_descendants(&entry.path())?;
        }
    }
    Ok(())
}

fn validate_no_reparse_descendants(root: &Path) -> Result<()> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let metadata = fs::symlink_metadata(entry.path())?;
            if is_reparse_or_symlink(&metadata) {
                return Err(FileToolsError::LegacyResetUnsafe(format!(
                    "legacy directory contains a nested reparse point: {}",
                    entry.path().display()
                )));
            }
            if metadata.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    Ok(())
}

fn write_completion_marker(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, RESET_MARKER_CONTENT)?;
    fs::rename(&temporary, path)?;
    Ok(())
}
