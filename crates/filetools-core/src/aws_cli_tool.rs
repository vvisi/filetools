use crate::{FileToolsError, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

pub const AWS_CLI_INSTALLER_SCHEMA_VERSION: u32 = 1;
pub const AWS_CLI_WINDOWS_X86_64_PLATFORM: &str = "windows-x86_64";
pub const AWS_CLI_OFFICIAL_USER_MSI: &str = "official-user-msi";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AwsCliArtifactManifest {
    pub file_name: String,
    pub relative_path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AwsCliInstallerManifest {
    pub schema_version: u32,
    pub platform: String,
    pub distribution: String,
    pub version: String,
    pub source_url: String,
    pub validated_at: DateTime<Utc>,
    pub installer: AwsCliArtifactManifest,
    pub publisher: String,
    pub certificate_thumbprint: String,
    pub license_files: Vec<AwsCliArtifactManifest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwsCliCompatibility {
    Compatible,
    Incompatible,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsCliVersionStatus {
    pub version: Option<String>,
    pub compatibility: AwsCliCompatibility,
    pub message: String,
}

impl AwsCliInstallerManifest {
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != AWS_CLI_INSTALLER_SCHEMA_VERSION {
            return Err(incompatible(format!(
                "unsupported installer schema {}",
                self.schema_version
            )));
        }
        if self.platform != AWS_CLI_WINDOWS_X86_64_PLATFORM
            || self.distribution != AWS_CLI_OFFICIAL_USER_MSI
        {
            return Err(incompatible("unsupported AWS CLI installer distribution"));
        }
        parse_aws_cli_version(&self.version)?;
        let source = url::Url::parse(&self.source_url)
            .map_err(|error| incompatible(format!("invalid installer source URL: {error}")))?;
        if source.scheme() != "https"
            || source.host_str() != Some("awscli.amazonaws.com")
            || !source.path().to_ascii_lowercase().ends_with(".msi")
        {
            return Err(incompatible(
                "installer source must be an official awscli.amazonaws.com HTTPS MSI",
            ));
        }
        validate_artifact(&self.installer, "installer")?;
        if !self
            .installer
            .file_name
            .to_ascii_lowercase()
            .ends_with(".msi")
        {
            return Err(incompatible("installer artifact must be an MSI"));
        }
        if self.publisher.trim().is_empty()
            || !is_hex(&self.certificate_thumbprint, 40)
            || self.license_files.is_empty()
        {
            return Err(incompatible("installer trust metadata is incomplete"));
        }
        for artifact in &self.license_files {
            validate_artifact(artifact, "attribution")?;
        }
        Ok(())
    }

    pub fn verify_resources(&self, root: impl AsRef<Path>) -> Result<PathBuf> {
        self.validate()?;
        let root = fs::canonicalize(root.as_ref()).map_err(|error| {
            incompatible(format!("AWS CLI resource root is unavailable: {error}"))
        })?;
        let installer = verify_resource(&root, &self.installer, "installer")?;
        for artifact in &self.license_files {
            verify_resource(&root, artifact, "attribution")?;
        }
        Ok(installer)
    }
}

pub fn compare_aws_cli_versions(left: &str, right: &str) -> Result<Ordering> {
    Ok(parse_aws_cli_version(left)?.cmp(&parse_aws_cli_version(right)?))
}

pub fn classify_aws_cli_version(output: &str) -> AwsCliVersionStatus {
    classify_aws_cli_version_for_platform(output, AwsCliRuntimePlatform::current())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwsCliRuntimePlatform {
    WindowsX64,
    LinuxX64,
    MacUniversal,
    Unsupported,
}

impl AwsCliRuntimePlatform {
    pub const fn current() -> Self {
        if cfg!(all(windows, target_arch = "x86_64")) {
            Self::WindowsX64
        } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            Self::LinuxX64
        } else if cfg!(target_os = "macos") {
            Self::MacUniversal
        } else {
            Self::Unsupported
        }
    }
}

pub fn classify_aws_cli_version_for_platform(
    output: &str,
    platform: AwsCliRuntimePlatform,
) -> AwsCliVersionStatus {
    match parse_aws_cli_version_output(output) {
        Some(version) => {
            let compatible = parse_aws_cli_version(&version)
                .ok()
                .is_some_and(|parts| parts.first() == Some(&2));
            let lowercase = output.to_ascii_lowercase();
            let architecture = lowercase.contains("amd64")
                || lowercase.contains("x86_64")
                || lowercase.contains("aarch64")
                || lowercase.contains("arm64");
            let platform_compatible = match platform {
                AwsCliRuntimePlatform::WindowsX64 => {
                    lowercase.contains("windows")
                        && (lowercase.contains("amd64") || lowercase.contains("x86_64"))
                }
                AwsCliRuntimePlatform::LinuxX64 => {
                    lowercase.contains("linux")
                        && (lowercase.contains("x86_64") || lowercase.contains("amd64"))
                }
                AwsCliRuntimePlatform::MacUniversal => {
                    (lowercase.contains("darwin") || lowercase.contains("macos")) && architecture
                }
                AwsCliRuntimePlatform::Unsupported => false,
            };
            if compatible && platform_compatible {
                AwsCliVersionStatus {
                    version: Some(version.clone()),
                    compatibility: AwsCliCompatibility::Compatible,
                    message: format!("AWS CLI {version} is compatible"),
                }
            } else {
                AwsCliVersionStatus {
                    version: Some(version.clone()),
                    compatibility: AwsCliCompatibility::Incompatible,
                    message: format!("AWS CLI {version} is incompatible with the current platform"),
                }
            }
        }
        None => AwsCliVersionStatus {
            version: None,
            compatibility: AwsCliCompatibility::Incompatible,
            message: "AWS CLI version output is not recognized".into(),
        },
    }
}

fn parse_aws_cli_version_output(output: &str) -> Option<String> {
    output.split_whitespace().find_map(|token| {
        token
            .strip_prefix("aws-cli/")
            .filter(|value| parse_aws_cli_version(value).is_ok())
            .map(str::to_string)
    })
}

fn parse_aws_cli_version(value: &str) -> Result<Vec<u64>> {
    let parts = value
        .split('.')
        .map(|part| part.parse::<u64>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| incompatible(format!("invalid AWS CLI version: {value}")))?;
    if parts.len() < 2 || parts.iter().all(|part| *part == 0) {
        return Err(incompatible(format!("invalid AWS CLI version: {value}")));
    }
    Ok(parts)
}

fn validate_artifact(artifact: &AwsCliArtifactManifest, name: &str) -> Result<()> {
    let relative = Path::new(&artifact.relative_path);
    if artifact.file_name.trim().is_empty()
        || artifact.relative_path.trim().is_empty()
        || relative.is_absolute()
        || relative
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
        || artifact.size == 0
        || !is_hex(&artifact.sha256, 64)
    {
        return Err(incompatible(format!("invalid {name} artifact metadata")));
    }
    Ok(())
}

fn verify_resource(root: &Path, artifact: &AwsCliArtifactManifest, name: &str) -> Result<PathBuf> {
    let path = fs::canonicalize(root.join(&artifact.relative_path)).map_err(|error| {
        incompatible(format!("AWS CLI {name} resource is unavailable: {error}"))
    })?;
    let metadata = fs::symlink_metadata(&path).map_err(|error| {
        incompatible(format!("AWS CLI {name} metadata is unavailable: {error}"))
    })?;
    if !path.starts_with(root)
        || path.file_name().and_then(|value| value.to_str()) != Some(&artifact.file_name)
        || !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() != artifact.size
    {
        return Err(incompatible(format!(
            "AWS CLI {name} resource identity does not match the manifest"
        )));
    }
    let mut file = File::open(&path).map_err(|error| {
        incompatible(format!("AWS CLI {name} resource cannot be read: {error}"))
    })?;
    let mut hasher = Sha256::new();
    // Keep release/bootstrap hashing off the small Windows GUI main-thread stack.
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| incompatible(format!("AWS CLI {name} hashing failed: {error}")))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let actual = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if !actual.eq_ignore_ascii_case(&artifact.sha256) {
        return Err(incompatible(format!(
            "AWS CLI {name} resource SHA-256 does not match the manifest"
        )));
    }
    Ok(path)
}

fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn incompatible(message: impl Into<String>) -> FileToolsError {
    FileToolsError::AwsCliIncompatible(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact(name: &str, path: &str) -> AwsCliArtifactManifest {
        AwsCliArtifactManifest {
            file_name: name.into(),
            relative_path: path.into(),
            size: 42,
            sha256: "a".repeat(64),
        }
    }

    fn manifest() -> AwsCliInstallerManifest {
        AwsCliInstallerManifest {
            schema_version: AWS_CLI_INSTALLER_SCHEMA_VERSION,
            platform: AWS_CLI_WINDOWS_X86_64_PLATFORM.into(),
            distribution: AWS_CLI_OFFICIAL_USER_MSI.into(),
            version: "2.36.34".into(),
            source_url: "https://awscli.amazonaws.com/AWSCLIV2-2.36.34.msi".into(),
            validated_at: "2026-08-31T00:00:00Z".parse().unwrap(),
            installer: artifact("AWSCLIV2-User.msi", "AWSCLIV2-User.msi"),
            publisher: "Amazon Web Services, Inc.".into(),
            certificate_thumbprint: "b".repeat(40),
            license_files: vec![artifact("LICENSE.txt", "LICENSE.txt")],
        }
    }

    #[test]
    fn validates_official_installer_and_windows_v2_runtime() {
        manifest().validate().unwrap();
        assert_eq!(
            compare_aws_cli_versions("2.36.34", "2.27.54").unwrap(),
            Ordering::Greater
        );
        let status = classify_aws_cli_version_for_platform(
            "aws-cli/2.36.34 Python/3.14.6 Windows/11 exe/AMD64",
            AwsCliRuntimePlatform::WindowsX64,
        );
        assert_eq!(status.compatibility, AwsCliCompatibility::Compatible);
    }

    #[test]
    fn recognizes_native_cli_v2_versions_and_rejects_other_platforms() {
        use AwsCliRuntimePlatform::{LinuxX64, MacUniversal, WindowsX64};

        for (output, expected) in [
            (
                "aws-cli/2.36.34 Python/3 Linux/6.8 exe/x86_64.ubuntu.24",
                LinuxX64,
            ),
            (
                "aws-cli/2.36.34 Python/3 Darwin/24.4 exe/arm64",
                MacUniversal,
            ),
            (
                "aws-cli/2.36.34 Python/3 Darwin/24.4 exe/x86_64",
                MacUniversal,
            ),
            ("aws-cli/2.36.34 Python/3 Windows/11 exe/AMD64", WindowsX64),
        ] {
            for platform in [WindowsX64, LinuxX64, MacUniversal] {
                let status = classify_aws_cli_version_for_platform(output, platform);
                assert_eq!(
                    status.compatibility == AwsCliCompatibility::Compatible,
                    platform == expected
                );
            }
        }
    }

    #[test]
    fn rejects_unofficial_or_legacy_installers_and_runtimes() {
        let mut value = manifest();
        value.source_url = "https://example.com/AWSCLIV2.msi".into();
        assert!(value.validate().is_err());

        let status = classify_aws_cli_version("aws-cli/1.32.0 Python/3 Windows/11 exe/AMD64");
        assert_eq!(status.compatibility, AwsCliCompatibility::Incompatible);
    }

    #[test]
    fn verifies_the_checked_in_official_user_msi_resources() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("release/aws-cli/windows-x86_64");
        let manifest: AwsCliInstallerManifest = serde_json::from_str(
            &fs::read_to_string(root.join("installer-manifest.json")).unwrap(),
        )
        .unwrap();
        let installer = manifest.verify_resources(&root).unwrap();
        assert_eq!(
            installer.file_name().and_then(|value| value.to_str()),
            Some("AWSCLIV2-User.msi")
        );
    }
}
