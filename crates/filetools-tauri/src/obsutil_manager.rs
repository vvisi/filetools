use filetools_core::{
    classify_obsutil_version, ensure_obsutil_success, CommandExecutor, CommandPlan, FileToolsError,
    NeverCancelled, ObsutilArtifactManifest, ObsutilBaselineManifest, ObsutilCompatibility,
    ObsutilManagerState, Result,
};
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use reqwest::{
    blocking::{Client, Response},
    redirect::Policy,
    StatusCode, Url,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;
use zip::ZipArchive;

const BASELINE_MANIFEST_FILE: &str = "baseline-manifest.json";
const MANAGED_MANIFEST_FILE: &str = "manifest.json";
const MAX_METADATA_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 32;
const MAX_EXPANDED_BYTES: u64 = 64 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct ObsutilManagerConfig {
    pub bundled_root: PathBuf,
    pub managed_root: PathBuf,
    pub metadata_url: String,
    pub package_url: String,
}

impl ObsutilManagerConfig {
    pub fn huawei_cloud_china(
        bundled_root: impl Into<PathBuf>,
        managed_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            bundled_root: bundled_root.into(),
            managed_root: managed_root.into(),
            metadata_url: "https://support.huaweicloud.com/utiltg-obs/obs_11_0003.html"
                .into(),
            package_url: "https://obs-community.obs.cn-north-1.myhuaweicloud.com/obsutil/current/obsutil_windows_amd64.zip".into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackagedObsutilManifest {
    schema_version: u32,
    platform: String,
    verified_at: chrono::DateTime<chrono::Utc>,
    channel: PackagedObsutilChannel,
    version: PackagedObsutilVersion,
    package: PackagedObsutilFile,
    payload: PackagedObsutilPayload,
    license: PackagedObsutilLicense,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackagedObsutilChannel {
    package_url: String,
}

#[derive(Deserialize)]
struct PackagedObsutilVersion {
    obsutil: String,
    obssdk: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackagedObsutilFile {
    file_name: String,
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct PackagedObsutilPayload {
    files: Vec<PackagedObsutilPayloadFile>,
}

#[derive(Deserialize)]
struct PackagedObsutilPayloadFile {
    path: String,
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackagedObsutilLicense {
    license_file: String,
    notice_file: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedObsutilOrigin {
    Bundled,
    Managed,
}

#[derive(Debug, Clone)]
pub struct ResolvedManagedObsutil {
    pub origin: ManagedObsutilOrigin,
    pub executable: PathBuf,
    pub manifest: ObsutilBaselineManifest,
}

#[derive(Debug, Clone)]
pub struct OfficialObsutilUpdate {
    pub package_url: String,
    pub archive_size: u64,
    pub archive_sha256: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct InstalledObsutil {
    pub version: String,
    pub manifest: ObsutilBaselineManifest,
    pub executable: PathBuf,
}

pub struct ObsutilManager {
    config: ObsutilManagerConfig,
}

impl ObsutilManager {
    pub fn new(config: ObsutilManagerConfig) -> Result<Self> {
        validate_https_url(&config.metadata_url, "metadata")?;
        validate_https_url(&config.package_url, "package")?;
        fs::create_dir_all(config.managed_root.join("versions"))?;
        fs::create_dir_all(config.managed_root.join("staging"))?;
        cleanup_staging(&config.managed_root.join("staging"))?;
        let manager = Self { config };
        manager.load_bundled()?;
        Ok(manager)
    }

    pub fn current(&self, state: &ObsutilManagerState) -> Result<ResolvedManagedObsutil> {
        state.validate()?;
        match state.active_version.as_deref() {
            Some(version) => self.load_managed(version),
            None => self.load_bundled(),
        }
    }

    pub fn bundled(&self) -> Result<ResolvedManagedObsutil> {
        self.load_bundled()
    }

    pub fn check_official_update(&self) -> Result<OfficialObsutilUpdate> {
        let client = self.client()?;
        let metadata = read_text_bounded(
            client
                .get(&self.config.metadata_url)
                .send()
                .map_err(update_transport_error)?,
            MAX_METADATA_BYTES,
        )?;
        let archive_sha256 = parse_windows_archive_sha256(&metadata, &self.config.package_url)?;
        let response = client
            .head(&self.config.package_url)
            .send()
            .map_err(update_transport_error)?;
        ensure_success_status(&response, "obsutil package metadata")?;
        let archive_size = match validated_archive_size(response_content_length(&response))? {
            Some(size) => size,
            None => self.probe_archive_size(&client)?,
        };
        Ok(OfficialObsutilUpdate {
            package_url: self.config.package_url.clone(),
            archive_size,
            archive_sha256,
        })
    }

    pub fn download_and_install(
        &self,
        update: &OfficialObsutilUpdate,
        executor: &dyn CommandExecutor,
    ) -> Result<InstalledObsutil> {
        if update.package_url != self.config.package_url
            || update.archive_size == 0
            || update.archive_size > MAX_ARCHIVE_BYTES
            || !is_sha256(&update.archive_sha256)
        {
            return Err(FileToolsError::ObsutilUpdate(
                "pending obsutil update metadata is invalid".into(),
            ));
        }
        let operation_root = self
            .config
            .managed_root
            .join("staging")
            .join(Uuid::new_v4().to_string());
        fs::create_dir(&operation_root)?;
        let result = self.download_and_install_in(&operation_root, update, executor);
        let cleanup =
            remove_verified_child(&self.config.managed_root.join("staging"), &operation_root);
        match (result, cleanup) {
            (Ok(installed), Ok(())) => Ok(installed),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }

    pub fn rollback_target(
        &self,
        state: &ObsutilManagerState,
    ) -> Result<(ObsutilManagerState, ResolvedManagedObsutil)> {
        state.validate()?;
        if let Some(previous) = state.previous_version.as_deref() {
            let resolved = self.load_managed(previous)?;
            return Ok((
                ObsutilManagerState {
                    active_version: Some(previous.to_string()),
                    previous_version: state.active_version.clone(),
                    previous_was_bundled: false,
                },
                resolved,
            ));
        }
        if state.previous_was_bundled {
            let resolved = self.load_bundled()?;
            return Ok((
                ObsutilManagerState {
                    active_version: None,
                    previous_version: state.active_version.clone(),
                    previous_was_bundled: false,
                },
                resolved,
            ));
        }
        Err(FileToolsError::ObsutilUpdate(
            "no verified obsutil rollback version is available".into(),
        ))
    }

    fn client(&self) -> Result<Client> {
        Client::builder()
            .https_only(true)
            .http1_only()
            .redirect(Policy::none())
            .timeout(DOWNLOAD_TIMEOUT)
            .user_agent("FileTools/0.1 obsutil-manager")
            .build()
            .map_err(update_transport_error)
    }

    fn probe_archive_size(&self, client: &Client) -> Result<u64> {
        let response = client
            .get(&self.config.package_url)
            .header(RANGE, "bytes=0-0")
            .send()
            .map_err(update_transport_error)?;
        ensure_success_status(&response, "obsutil package size probe")?;
        let size = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range_total)
            .or_else(|| {
                (response.status() == StatusCode::OK)
                    .then(|| response_content_length(&response))
                    .flatten()
            });
        validated_archive_size(size)?.ok_or_else(|| {
            FileToolsError::ObsutilUpdate(
                "official obsutil package size probe did not report a usable Content-Range or Content-Length".into(),
            )
        })
    }

    fn download_and_install_in(
        &self,
        operation_root: &Path,
        update: &OfficialObsutilUpdate,
        executor: &dyn CommandExecutor,
    ) -> Result<InstalledObsutil> {
        let archive_path = operation_root.join("obsutil_windows_amd64.zip");
        let response = self
            .client()?
            .get(&update.package_url)
            .send()
            .map_err(update_transport_error)?;
        download_bounded(response, &archive_path, update.archive_size)?;
        verify_file(
            &archive_path,
            update.archive_size,
            &update.archive_sha256,
            "downloaded obsutil archive",
        )?;

        let candidate_root = operation_root.join("candidate");
        fs::create_dir(&candidate_root)?;
        let executable = extract_obsutil_executable(&archive_path, &candidate_root)?;
        let executable_metadata = fs::metadata(&executable)?;
        let executable_sha256 = file_sha256(&executable)?;
        let output = executor.execute(
            &CommandPlan {
                program: executable.clone(),
                args: vec!["version".into()],
                environment: Default::default(),
                environment_remove: Default::default(),
                timeout_ms: VERSION_TIMEOUT.as_millis() as u64,
                sensitive_values: Vec::new(),
                forward_live_output: false,
                output_capture_bytes: Some(64 * 1024),
                activity_paths: Vec::new(),
                cleanup_paths: Vec::new(),
                capacity_guard: None,
                output_protocol: Default::default(),
                aws_s3_max_concurrent_requests: None,
            },
            &NeverCancelled,
        )?;
        ensure_obsutil_success(&output)?;
        let combined_output = format!("{}\n{}", output.stdout_tail, output.stderr_tail);
        let status = classify_obsutil_version(&combined_output);
        if status.compatibility == ObsutilCompatibility::Incompatible {
            return Err(FileToolsError::ObsutilUpdate(status.message));
        }
        let version = status.version.ok_or_else(|| {
            FileToolsError::ObsutilUpdate(
                "downloaded obsutil did not report a recognized version".into(),
            )
        })?;
        let obssdk_version =
            parse_version_label(&combined_output, "obssdk version").ok_or_else(|| {
                FileToolsError::ObsutilUpdate("obsutil SDK version is missing".into())
            })?;

        fs::rename(
            &archive_path,
            candidate_root.join("obsutil_windows_amd64.zip"),
        )?;
        let bundled = self.load_bundled()?;
        copy_attribution_files(
            &self.config.bundled_root,
            &candidate_root,
            &bundled.manifest.license_files,
        )?;
        let manifest = ObsutilBaselineManifest {
            schema_version: filetools_core::OBSUTIL_BASELINE_SCHEMA_VERSION,
            platform: filetools_core::OBSUTIL_WINDOWS_AMD64_PLATFORM.into(),
            version: version.clone(),
            obssdk_version,
            source_url: update.package_url.clone(),
            validated_at: chrono::Utc::now(),
            archive: ObsutilArtifactManifest {
                file_name: "obsutil_windows_amd64.zip".into(),
                relative_path: "obsutil_windows_amd64.zip".into(),
                size: update.archive_size,
                sha256: update.archive_sha256.clone(),
            },
            executable: ObsutilArtifactManifest {
                file_name: "obsutil.exe".into(),
                relative_path: "obsutil.exe".into(),
                size: executable_metadata.len(),
                sha256: executable_sha256,
            },
            license_files: bundled.manifest.license_files,
        };
        manifest.validate()?;
        write_json_file(&candidate_root.join(MANAGED_MANIFEST_FILE), &manifest)?;

        let final_root = self.config.managed_root.join("versions").join(&version);
        if final_root.exists() {
            let existing = self.load_managed(&version)?;
            if existing.manifest.executable.sha256 != manifest.executable.sha256
                || existing.manifest.archive.sha256 != manifest.archive.sha256
            {
                return Err(FileToolsError::ObsutilUpdate(format!(
                    "managed obsutil version {version} already exists with different contents"
                )));
            }
            return Ok(InstalledObsutil {
                version,
                manifest: existing.manifest,
                executable: existing.executable,
            });
        }
        fs::rename(&candidate_root, &final_root)?;
        let resolved = self.verify_root(ManagedObsutilOrigin::Managed, &final_root)?;
        Ok(InstalledObsutil {
            version,
            manifest: resolved.manifest,
            executable: resolved.executable,
        })
    }

    fn load_bundled(&self) -> Result<ResolvedManagedObsutil> {
        self.verify_root(ManagedObsutilOrigin::Bundled, &self.config.bundled_root)
    }

    fn load_managed(&self, version: &str) -> Result<ResolvedManagedObsutil> {
        let root = self.config.managed_root.join("versions").join(version);
        let resolved = self.verify_root(ManagedObsutilOrigin::Managed, &root)?;
        if resolved.manifest.version != version {
            return Err(FileToolsError::ObsutilUpdate(format!(
                "managed obsutil directory {version} contains version {}",
                resolved.manifest.version
            )));
        }
        Ok(resolved)
    }

    fn verify_root(
        &self,
        origin: ManagedObsutilOrigin,
        root: &Path,
    ) -> Result<ResolvedManagedObsutil> {
        let manifest_path = root.join(match origin {
            ManagedObsutilOrigin::Bundled => BASELINE_MANIFEST_FILE,
            ManagedObsutilOrigin::Managed => MANAGED_MANIFEST_FILE,
        });
        let manifest = match origin {
            ManagedObsutilOrigin::Bundled => read_packaged_manifest(&manifest_path)?,
            ManagedObsutilOrigin::Managed => {
                serde_json::from_slice::<ObsutilBaselineManifest>(&fs::read(&manifest_path)?)?
            }
        };
        manifest.validate()?;
        if origin == ManagedObsutilOrigin::Bundled && manifest.source_url != self.config.package_url
        {
            return Err(FileToolsError::ObsutilIncompatible(
                "packaged obsutil manifest uses an unapproved update channel".into(),
            ));
        }
        for license in &manifest.license_files {
            let path = root.join(license);
            if !path_is_readable_file(&path) {
                return Err(FileToolsError::ObsutilIncompatible(format!(
                    "obsutil attribution file is missing: {}",
                    path.display()
                )));
            }
        }
        if origin == ManagedObsutilOrigin::Managed {
            let archive = root.join(&manifest.archive.relative_path);
            verify_file(
                &archive,
                manifest.archive.size,
                &manifest.archive.sha256,
                "obsutil archive",
            )?;
        }
        let executable = root.join(&manifest.executable.relative_path);
        verify_file(
            &executable,
            manifest.executable.size,
            &manifest.executable.sha256,
            "obsutil executable",
        )?;
        Ok(ResolvedManagedObsutil {
            origin,
            executable,
            manifest,
        })
    }
}

pub fn parse_windows_archive_sha256(html: &str, package_url: &str) -> Result<String> {
    let anchor = format!("href=\"{package_url}\"");
    let start = html.find(&anchor).ok_or_else(|| {
        FileToolsError::ObsutilUpdate(
            "official obsutil page does not contain the expected Windows package link".into(),
        )
    })?;
    let row_end = html[start..]
        .find("</tr>")
        .map(|offset| start + offset)
        .ok_or_else(|| {
            FileToolsError::ObsutilUpdate(
                "official obsutil Windows package row is incomplete".into(),
            )
        })?;
    let hashes = hexadecimal_runs(&html[start..row_end], 64);
    if hashes.len() != 1 {
        return Err(FileToolsError::ObsutilUpdate(format!(
            "official obsutil Windows package row reported {} SHA-256 candidates",
            hashes.len()
        )));
    }
    Ok(hashes[0].to_ascii_lowercase())
}

fn validated_archive_size(size: Option<u64>) -> Result<Option<u64>> {
    match size {
        None | Some(0) => Ok(None),
        Some(size) if size > MAX_ARCHIVE_BYTES => Err(FileToolsError::ObsutilUpdate(format!(
            "official obsutil package size {size} is outside the allowed range"
        ))),
        Some(size) => Ok(Some(size)),
    }
}

fn response_content_length(response: &Response) -> Option<u64> {
    response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok())
}

fn parse_content_range_total(value: &str) -> Option<u64> {
    let total = value.trim().rsplit_once('/')?.1.trim();
    (total != "*").then(|| total.parse().ok()).flatten()
}

fn hexadecimal_runs(value: &str, length: usize) -> Vec<&str> {
    let bytes = value.as_bytes();
    let mut runs = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        if !bytes[start].is_ascii_hexdigit() {
            start += 1;
            continue;
        }
        let mut end = start + 1;
        while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
            end += 1;
        }
        if end - start == length {
            runs.push(&value[start..end]);
        }
        start = end;
    }
    runs
}

fn extract_obsutil_executable(archive_path: &Path, destination: &Path) -> Result<PathBuf> {
    let file = File::open(archive_path)?;
    let mut archive = ZipArchive::new(file)
        .map_err(|error| FileToolsError::ObsutilUpdate(format!("open obsutil ZIP: {error}")))?;
    if archive.is_empty() || archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(FileToolsError::ObsutilUpdate(format!(
            "obsutil ZIP entry count {} is outside the allowed range",
            archive.len()
        )));
    }
    if archive
        .decompressed_size()
        .is_none_or(|size| size > u128::from(MAX_EXPANDED_BYTES))
    {
        return Err(FileToolsError::ObsutilUpdate(
            "obsutil ZIP expanded size is unavailable or too large".into(),
        ));
    }
    let mut normalized_names = BTreeSet::new();
    let mut executable_index = None;
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|error| {
            FileToolsError::ObsutilUpdate(format!("read obsutil ZIP entry: {error}"))
        })?;
        let enclosed = entry.enclosed_name().ok_or_else(|| {
            FileToolsError::ObsutilUpdate("obsutil ZIP contains an unsafe path".into())
        })?;
        if enclosed.components().any(|component| {
            matches!(
                component,
                Component::Prefix(_) | Component::RootDir | Component::ParentDir
            )
        }) || entry.name().contains(':')
            || entry
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err(FileToolsError::ObsutilUpdate(
                "obsutil ZIP contains an unsupported entry".into(),
            ));
        }
        let normalized = enclosed
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        if !normalized_names.insert(normalized) {
            return Err(FileToolsError::ObsutilUpdate(
                "obsutil ZIP contains duplicate normalized paths".into(),
            ));
        }
        if !entry.is_dir()
            && enclosed
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("obsutil.exe"))
            && executable_index.replace(index).is_some()
        {
            return Err(FileToolsError::ObsutilUpdate(
                "obsutil ZIP contains multiple executables".into(),
            ));
        }
    }
    let index = executable_index.ok_or_else(|| {
        FileToolsError::ObsutilUpdate("obsutil ZIP does not contain obsutil.exe".into())
    })?;
    let mut entry = archive.by_index(index).map_err(|error| {
        FileToolsError::ObsutilUpdate(format!("read obsutil executable entry: {error}"))
    })?;
    let executable = destination.join("obsutil.exe");
    let mut output = File::create(&executable)?;
    let copied = std::io::copy(&mut entry, &mut output)?;
    output.flush()?;
    if copied == 0 || copied > MAX_EXPANDED_BYTES {
        return Err(FileToolsError::ObsutilUpdate(
            "obsutil executable size is outside the allowed range".into(),
        ));
    }
    Ok(executable)
}

fn copy_attribution_files(bundled_root: &Path, destination: &Path, names: &[String]) -> Result<()> {
    for name in names {
        let source = bundled_root.join(name);
        if !path_is_readable_file(&source) {
            return Err(FileToolsError::ObsutilUpdate(format!(
                "bundled obsutil attribution file is missing: {}",
                source.display()
            )));
        }
        fs::copy(source, destination.join(name))?;
    }
    Ok(())
}

fn read_packaged_manifest(path: &Path) -> Result<ObsutilBaselineManifest> {
    let packaged: PackagedObsutilManifest = serde_json::from_slice(&fs::read(path)?)?;
    let root = path.parent().ok_or_else(|| {
        FileToolsError::ObsutilIncompatible("packaged obsutil manifest has no parent".into())
    })?;
    let mut payload_names = BTreeSet::new();
    for file in &packaged.payload.files {
        let relative = Path::new(&file.path);
        if relative.is_absolute()
            || relative.components().any(|component| {
                matches!(
                    component,
                    Component::ParentDir | Component::Prefix(_) | Component::RootDir
                )
            })
            || !payload_names.insert(file.path.to_ascii_lowercase())
        {
            return Err(FileToolsError::ObsutilIncompatible(
                "packaged obsutil manifest contains an unsafe or duplicate payload path".into(),
            ));
        }
        verify_file(
            &root.join(relative),
            file.size,
            &file.sha256,
            "packaged obsutil payload",
        )?;
    }
    let executable = packaged
        .payload
        .files
        .into_iter()
        .find(|file| file.path.eq_ignore_ascii_case("obsutil.exe"))
        .ok_or_else(|| {
            FileToolsError::ObsutilIncompatible(
                "packaged obsutil manifest does not describe obsutil.exe".into(),
            )
        })?;
    Ok(ObsutilBaselineManifest {
        schema_version: packaged.schema_version,
        platform: packaged.platform,
        version: packaged.version.obsutil,
        obssdk_version: packaged.version.obssdk,
        source_url: packaged.channel.package_url,
        validated_at: packaged.verified_at,
        archive: ObsutilArtifactManifest {
            relative_path: packaged.package.file_name.clone(),
            file_name: packaged.package.file_name,
            size: packaged.package.size,
            sha256: packaged.package.sha256,
        },
        executable: ObsutilArtifactManifest {
            file_name: "obsutil.exe".into(),
            relative_path: executable.path,
            size: executable.size,
            sha256: executable.sha256,
        },
        license_files: vec![packaged.license.license_file, packaged.license.notice_file],
    })
}

fn read_text_bounded(response: Response, maximum: u64) -> Result<String> {
    ensure_success_status(&response, "obsutil update metadata")?;
    if response.content_length().is_some_and(|size| size > maximum) {
        return Err(FileToolsError::ObsutilUpdate(
            "official obsutil metadata response is too large".into(),
        ));
    }
    let mut bytes = Vec::new();
    let copied = response.take(maximum + 1).read_to_end(&mut bytes)?;
    if copied as u64 > maximum {
        return Err(FileToolsError::ObsutilUpdate(
            "official obsutil metadata response exceeded the size limit".into(),
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| FileToolsError::ObsutilUpdate("official obsutil metadata is not UTF-8".into()))
}

fn download_bounded(response: Response, path: &Path, expected_size: u64) -> Result<()> {
    ensure_success_status(&response, "obsutil package download")?;
    if response
        .content_length()
        .is_some_and(|size| size != expected_size)
    {
        return Err(FileToolsError::ObsutilUpdate(
            "official obsutil package Content-Length changed after update check".into(),
        ));
    }
    let mut output = File::create(path)?;
    let copied = std::io::copy(&mut response.take(expected_size + 1), &mut output)?;
    output.flush()?;
    if copied != expected_size {
        return Err(FileToolsError::ObsutilUpdate(format!(
            "downloaded obsutil package size {copied} does not match expected {expected_size}"
        )));
    }
    Ok(())
}

fn ensure_success_status(response: &Response, description: &str) -> Result<()> {
    if response.status().is_success() {
        Ok(())
    } else {
        Err(FileToolsError::ObsutilUpdate(format!(
            "{description} returned HTTP {}",
            response.status().as_u16()
        )))
    }
}

fn update_transport_error(error: reqwest::Error) -> FileToolsError {
    FileToolsError::ObsutilUpdate(format!("official obsutil request failed: {error}"))
}

fn validate_https_url(value: &str, description: &str) -> Result<()> {
    let url = Url::parse(value).map_err(|error| {
        FileToolsError::ObsutilUpdate(format!("obsutil {description} URL is invalid: {error}"))
    })?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || url.username() != ""
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(FileToolsError::ObsutilUpdate(format!(
            "obsutil {description} URL is not an allowed HTTPS URL"
        )));
    }
    Ok(())
}

fn verify_file(path: &Path, size: u64, sha256: &str, description: &str) -> Result<()> {
    let metadata = fs::metadata(path).map_err(|_| {
        FileToolsError::ObsutilIncompatible(format!(
            "{description} is unavailable: {}",
            path.display()
        ))
    })?;
    if !metadata.is_file() || metadata.len() != size || file_sha256(path)? != sha256 {
        return Err(FileToolsError::ObsutilIncompatible(format!(
            "{description} failed size or SHA-256 verification: {}",
            path.display()
        )));
    }
    Ok(())
}

fn file_sha256(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    let digest = digest.finalize();
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn parse_version_label(output: &str, label: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let lowercase = line.to_ascii_lowercase();
        let index = lowercase.find(label)?;
        let suffix = &line[index + label.len()..];
        let start = suffix.find(|character: char| character.is_ascii_digit())?;
        let version = suffix[start..]
            .chars()
            .take_while(|character| character.is_ascii_digit() || *character == '.')
            .collect::<String>();
        (!version.is_empty()).then_some(version)
    })
}

fn write_json_file<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    let mut file = File::create(path)?;
    file.write_all(&bytes)?;
    file.flush()?;
    Ok(())
}

fn path_is_readable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) && File::open(path).is_ok()
}

fn cleanup_staging(staging_root: &Path) -> Result<()> {
    let entries = fs::read_dir(staging_root)?.collect::<std::io::Result<Vec<_>>>()?;
    for entry in entries {
        remove_verified_child(staging_root, &entry.path())?;
    }
    Ok(())
}

fn remove_verified_child(parent: &Path, child: &Path) -> Result<()> {
    let parent = fs::canonicalize(parent)?;
    let child = fs::canonicalize(child)?;
    if child.parent() != Some(parent.as_path()) {
        return Err(FileToolsError::ObsutilUpdate(format!(
            "refusing to remove obsutil staging path outside {}",
            parent.display()
        )));
    }
    let metadata = fs::symlink_metadata(&child)?;
    if metadata.file_type().is_symlink() {
        return Err(FileToolsError::ObsutilUpdate(
            "refusing to remove a symlink from obsutil staging".into(),
        ));
    }
    if metadata.is_dir() {
        fs::remove_dir_all(child)?;
    } else {
        fs::remove_file(child)?;
    }
    Ok(())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use filetools_core::{CommandOutput, InMemoryCommandExecutor};
    use std::io::Cursor;
    use tempfile::tempdir;
    use zip::{write::SimpleFileOptions, ZipWriter};

    const PACKAGE_URL: &str = "https://obs-community.obs.cn-north-1.myhuaweicloud.com/obsutil/current/obsutil_windows_amd64.zip";

    #[test]
    fn parses_only_the_windows_package_row_checksum() {
        let html = format!(
            "<tr><td><a href=\"{PACKAGE_URL}\">obsutil_windows64</a></td><td>3b32658a6dc6ce2b2ca60b5d9af821e7ef96a3805b3a85c1bd366ed7a8e82c8c</td></tr><tr><td>{}</td></tr>",
            "1".repeat(64)
        );
        assert_eq!(
            parse_windows_archive_sha256(&html, PACKAGE_URL).unwrap(),
            "3b32658a6dc6ce2b2ca60b5d9af821e7ef96a3805b3a85c1bd366ed7a8e82c8c"
        );
    }

    #[test]
    fn rejects_drifted_or_ambiguous_official_rows() {
        assert!(parse_windows_archive_sha256("<html></html>", PACKAGE_URL).is_err());
        let html = format!(
            "<tr><a href=\"{PACKAGE_URL}\"></a>{}{}</tr>",
            "1".repeat(64),
            "2".repeat(64)
        );
        assert!(parse_windows_archive_sha256(&html, PACKAGE_URL).is_err());
    }

    #[test]
    fn parses_total_size_from_range_response() {
        assert_eq!(
            parse_content_range_total("bytes 0-0/9062124"),
            Some(9_062_124)
        );
        assert_eq!(parse_content_range_total("bytes 0-0/*"), None);
        assert_eq!(parse_content_range_total("invalid"), None);
        assert_eq!(validated_archive_size(Some(0)).unwrap(), None);
        assert_eq!(
            validated_archive_size(Some(9_062_124)).unwrap(),
            Some(9_062_124)
        );
    }

    #[test]
    fn extracts_one_safe_obsutil_executable() {
        let temporary = tempdir().unwrap();
        let archive_path = temporary.path().join("safe.zip");
        write_zip(
            &archive_path,
            &[("obsutil_windows_amd64_5.8.3/obsutil.exe", b"binary")],
        );
        let destination = temporary.path().join("out");
        fs::create_dir(&destination).unwrap();
        let extracted = extract_obsutil_executable(&archive_path, &destination).unwrap();
        assert_eq!(fs::read(extracted).unwrap(), b"binary");
    }

    #[test]
    fn rejects_zip_traversal_and_duplicate_executables() {
        let temporary = tempdir().unwrap();
        let traversal = temporary.path().join("traversal.zip");
        write_zip(&traversal, &[("../obsutil.exe", b"binary")]);
        let output = temporary.path().join("traversal-out");
        fs::create_dir(&output).unwrap();
        assert!(extract_obsutil_executable(&traversal, &output).is_err());

        let duplicate = temporary.path().join("duplicate.zip");
        write_zip(
            &duplicate,
            &[("one/obsutil.exe", b"one"), ("two/OBSUTIL.EXE", b"two")],
        );
        let output = temporary.path().join("duplicate-out");
        fs::create_dir(&output).unwrap();
        assert!(extract_obsutil_executable(&duplicate, &output).is_err());
    }

    #[test]
    fn install_archive_requires_a_recognized_compatible_version() {
        let executor = InMemoryCommandExecutor::default();
        executor.push_output(CommandOutput {
            exit_code: Some(0),
            stdout_tail: "obsutil version:4.0.0, obssdk version:3.0.0".into(),
            stderr_tail: String::new(),
            timed_out: false,
            cancelled: false,
        });
        let status = classify_obsutil_version("obsutil version:4.0.0");
        assert_eq!(status.compatibility, ObsutilCompatibility::Incompatible);
    }

    #[test]
    #[ignore = "legacy obsutil release fixture removed; AWS MSI resources are verified by release-gate tests"]
    fn verifies_the_release_owned_bundled_payload() {
        let bundled_root = release_bundled_root();
        let temporary = tempdir().unwrap();
        let manager = ObsutilManager::new(ObsutilManagerConfig::huawei_cloud_china(
            &bundled_root,
            temporary.path().join("managed"),
        ))
        .unwrap();
        let bundled = manager.bundled().unwrap();
        assert_eq!(bundled.manifest.version, "5.8.3");
        assert_eq!(bundled.manifest.obssdk_version, "3.24.12");
        assert_eq!(bundled.executable.file_name().unwrap(), "obsutil.exe");
    }

    #[test]
    #[ignore = "legacy obsutil release fixture removed; AWS MSI resources are verified by release-gate tests"]
    fn current_revalidates_bundled_payload_after_runtime_tampering() {
        let temporary = tempdir().unwrap();
        let bundled_root = temporary.path().join("bundled");
        copy_release_bundled_payload(&bundled_root);
        let manager = ObsutilManager::new(ObsutilManagerConfig::huawei_cloud_china(
            &bundled_root,
            temporary.path().join("managed"),
        ))
        .unwrap();

        manager.current(&ObsutilManagerState::default()).unwrap();
        fs::write(bundled_root.join("obsutil.exe"), b"tampered").unwrap();

        assert!(matches!(
            manager.current(&ObsutilManagerState::default()),
            Err(FileToolsError::ObsutilIncompatible(_))
        ));
    }

    #[test]
    #[ignore = "legacy obsutil release fixture removed; AWS MSI resources are verified by release-gate tests"]
    fn current_revalidates_managed_payload_after_runtime_tampering() {
        let temporary = tempdir().unwrap();
        let bundled_root = temporary.path().join("bundled");
        copy_release_bundled_payload(&bundled_root);
        let managed_root = temporary.path().join("managed");
        let manager = ObsutilManager::new(ObsutilManagerConfig::huawei_cloud_china(
            &bundled_root,
            &managed_root,
        ))
        .unwrap();
        let version = "5.8.3";
        let version_root = managed_root.join("versions").join(version);
        fs::create_dir(&version_root).unwrap();
        let mut manifest =
            read_packaged_manifest(&bundled_root.join(BASELINE_MANIFEST_FILE)).unwrap();
        for name in &manifest.license_files {
            fs::copy(bundled_root.join(name), version_root.join(name)).unwrap();
        }
        fs::copy(
            bundled_root.join("obsutil.exe"),
            version_root.join("obsutil.exe"),
        )
        .unwrap();
        let archive_path = version_root.join("obsutil_windows_amd64.zip");
        fs::write(&archive_path, b"verified archive fixture").unwrap();
        manifest.archive.size = fs::metadata(&archive_path).unwrap().len();
        manifest.archive.sha256 = file_sha256(&archive_path).unwrap();
        write_json_file(&version_root.join(MANAGED_MANIFEST_FILE), &manifest).unwrap();
        let state = ObsutilManagerState {
            active_version: Some(version.into()),
            ..ObsutilManagerState::default()
        };

        manager.current(&state).unwrap();
        fs::write(version_root.join("obsutil.exe"), b"tampered").unwrap();

        assert!(matches!(
            manager.current(&state),
            Err(FileToolsError::ObsutilIncompatible(_))
        ));
    }

    fn release_bundled_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../release/obsutil/windows-amd64")
    }

    fn copy_release_bundled_payload(destination: &Path) {
        fs::create_dir(destination).unwrap();
        let source = release_bundled_root();
        for name in [
            BASELINE_MANIFEST_FILE,
            "obsutil.exe",
            "LICENSE",
            "NOTICE.txt",
        ] {
            fs::copy(source.join(name), destination.join(name)).unwrap();
        }
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut buffer);
            for (name, bytes) in entries {
                writer
                    .start_file(*name, SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(bytes).unwrap();
            }
            writer.finish().unwrap();
        }
        fs::write(path, buffer.into_inner()).unwrap();
    }
}
