use crate::{FileToolsError, Result};
#[cfg(any(test, debug_assertions))]
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
#[cfg(any(test, debug_assertions))]
use std::{cmp::Ordering, path::Path};

#[cfg(any(test, debug_assertions))]
pub const OBSUTIL_BASELINE_SCHEMA_VERSION: u32 = 1;
#[cfg(any(test, debug_assertions))]
pub const OBSUTIL_WINDOWS_AMD64_PLATFORM: &str = "windows-amd64";

#[cfg(any(test, debug_assertions))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsutilArtifactManifest {
    pub file_name: String,
    pub relative_path: String,
    pub size: u64,
    pub sha256: String,
}

#[cfg(any(test, debug_assertions))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsutilBaselineManifest {
    pub schema_version: u32,
    pub platform: String,
    pub version: String,
    pub obssdk_version: String,
    pub source_url: String,
    pub validated_at: DateTime<Utc>,
    pub archive: ObsutilArtifactManifest,
    pub executable: ObsutilArtifactManifest,
    pub license_files: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsutilManagerState {
    pub active_version: Option<String>,
    pub previous_version: Option<String>,
    pub previous_was_bundled: bool,
}

impl ObsutilManagerState {
    pub fn validate(&self) -> Result<()> {
        if let Some(version) = self.active_version.as_deref() {
            validate_legacy_manager_version(version)?;
        }
        if let Some(version) = self.previous_version.as_deref() {
            validate_legacy_manager_version(version)?;
        }
        if self.previous_was_bundled && self.previous_version.is_some() {
            return Err(FileToolsError::BadRequest(
                "legacy provider manager rollback state is inconsistent".into(),
            ));
        }
        Ok(())
    }
}

fn validate_legacy_manager_version(value: &str) -> Result<()> {
    let parts = value
        .split('.')
        .map(|part| part.parse::<u64>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| {
            FileToolsError::BadRequest("legacy provider manager version is invalid".into())
        })?;
    if parts.len() < 2 || parts.iter().all(|part| *part == 0) {
        return Err(FileToolsError::BadRequest(
            "legacy provider manager version is invalid".into(),
        ));
    }
    Ok(())
}

#[cfg(any(test, debug_assertions))]
impl ObsutilBaselineManifest {
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != OBSUTIL_BASELINE_SCHEMA_VERSION {
            return Err(FileToolsError::ObsutilIncompatible(format!(
                "unsupported obsutil baseline schema {}",
                self.schema_version
            )));
        }
        if self.platform != OBSUTIL_WINDOWS_AMD64_PLATFORM {
            return Err(FileToolsError::ObsutilIncompatible(format!(
                "unsupported obsutil baseline platform {}",
                self.platform
            )));
        }
        parse_version(&self.version)?;
        if self.obssdk_version.trim().is_empty() {
            return Err(FileToolsError::ObsutilIncompatible(
                "obsutil baseline SDK version is missing".into(),
            ));
        }
        let source = url::Url::parse(&self.source_url).map_err(|error| {
            FileToolsError::ObsutilIncompatible(format!(
                "obsutil baseline source URL is invalid: {error}"
            ))
        })?;
        if source.scheme() != "https" || source.host_str().is_none() {
            return Err(FileToolsError::ObsutilIncompatible(
                "obsutil baseline source URL must use HTTPS".into(),
            ));
        }
        validate_artifact(&self.archive, "archive")?;
        validate_artifact(&self.executable, "executable")?;
        if self.license_files.is_empty()
            || self.license_files.iter().any(|path| {
                path.trim().is_empty()
                    || Path::new(path).is_absolute()
                    || Path::new(path)
                        .components()
                        .any(|component| matches!(component, std::path::Component::ParentDir))
            })
        {
            return Err(FileToolsError::ObsutilIncompatible(
                "obsutil baseline license files are invalid".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(any(test, debug_assertions))]
pub fn compare_obsutil_versions(left: &str, right: &str) -> Result<Ordering> {
    Ok(parse_version(left)?.cmp(&parse_version(right)?))
}

#[cfg(any(test, debug_assertions))]
fn validate_artifact(artifact: &ObsutilArtifactManifest, name: &str) -> Result<()> {
    if artifact.file_name.trim().is_empty()
        || artifact.relative_path.trim().is_empty()
        || Path::new(&artifact.relative_path).is_absolute()
        || Path::new(&artifact.relative_path)
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
        || artifact.size == 0
        || !is_sha256(&artifact.sha256)
    {
        return Err(FileToolsError::ObsutilIncompatible(format!(
            "obsutil baseline {name} metadata is invalid"
        )));
    }
    Ok(())
}

#[cfg(any(test, debug_assertions))]
fn parse_version(value: &str) -> Result<Vec<u64>> {
    let parts = value
        .split('.')
        .map(|part| part.parse::<u64>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| {
            FileToolsError::ObsutilIncompatible(format!("obsutil version is invalid: {value}"))
        })?;
    if parts.len() < 2 || parts.iter().all(|part| *part == 0) {
        return Err(FileToolsError::ObsutilIncompatible(format!(
            "obsutil version is invalid: {value}"
        )));
    }
    Ok(parts)
}

#[cfg(any(test, debug_assertions))]
fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> ObsutilBaselineManifest {
        ObsutilBaselineManifest {
            schema_version: OBSUTIL_BASELINE_SCHEMA_VERSION,
            platform: OBSUTIL_WINDOWS_AMD64_PLATFORM.into(),
            version: "5.8.3".into(),
            obssdk_version: "3.24.12".into(),
            source_url: "https://obs.example.com/obsutil.zip".into(),
            validated_at: "2026-08-19T00:00:00Z".parse().unwrap(),
            archive: ObsutilArtifactManifest {
                file_name: "obsutil_windows_amd64.zip".into(),
                relative_path: "archives/obsutil_windows_amd64.zip".into(),
                size: 9_062_124,
                sha256: "3b32658a6dc6ce2b2ca60b5d9af821e7ef96a3805b3a85c1bd366ed7a8e82c8c".into(),
            },
            executable: ObsutilArtifactManifest {
                file_name: "obsutil.exe".into(),
                relative_path: "windows-amd64/5.8.3/obsutil.exe".into(),
                size: 17_199_104,
                sha256: "2b2eefcf0d530f1ff1f7df1d080cf20af0f3f10170dfe6ef9cdd5b8f8fa462c4".into(),
            },
            license_files: vec!["LICENSE-obsutil.txt".into(), "NOTICE-obsutil.txt".into()],
        }
    }

    #[test]
    fn validates_baseline_manifest_and_versions() {
        manifest().validate().unwrap();
        assert_eq!(
            compare_obsutil_versions("5.8.3", "5.7.9").unwrap(),
            Ordering::Greater
        );
    }

    #[test]
    fn rejects_untrusted_manifest_shapes() {
        let mut invalid = manifest();
        invalid.executable.relative_path = "../obsutil.exe".into();
        assert!(invalid.validate().is_err());

        let mut invalid = manifest();
        invalid.source_url = "http://obs.example.com/obsutil.zip".into();
        assert!(invalid.validate().is_err());

        let mut invalid = manifest();
        invalid.archive.sha256 = "not-a-hash".into();
        assert!(invalid.validate().is_err());
    }
}
