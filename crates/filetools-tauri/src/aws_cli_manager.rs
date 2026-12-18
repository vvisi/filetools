use filetools_core::{
    bind_aws_cli_output_encoding, classify_aws_cli_version, compare_aws_cli_versions,
    AwsCliCompatibility, AwsCliInstallerManifest, AwsCliSourceMode, CommandExecutor, CommandOutput,
    CommandPlan, FileToolsError, NeverCancelled, ProviderRuntime, ProviderRuntimeKind, Result,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    env,
    ffi::OsStr,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const INSTALLER_MANIFEST_FILE: &str = "installer-manifest.json";
const INSTALL_LOG_FILE: &str = "FileTools-aws-cli-install.log";
pub(crate) const AWS_EXECUTABLE: &str = if cfg!(windows) { "aws.exe" } else { "aws" };
const EXTERNAL_AWS_CLI_BASELINE: &str = "2.36.34";
const VERSION_TIMEOUT: Duration = Duration::from_secs(15);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone)]
pub struct AwsCliManagerConfig {
    pub bundled_root: Option<PathBuf>,
}

impl AwsCliManagerConfig {
    pub fn bundled(bundled_root: impl Into<PathBuf>) -> Self {
        Self {
            bundled_root: Some(bundled_root.into()),
        }
    }

    pub fn external() -> Self {
        Self { bundled_root: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwsCliResolvedSource {
    ManagedInstaller,
    Custom,
    Environment,
    CurrentUser,
    AllUsers,
    Path,
}

impl AwsCliResolvedSource {
    fn as_runtime_source(self) -> &'static str {
        match self {
            Self::ManagedInstaller => "managed_installer",
            Self::Custom => "custom",
            Self::Environment => "environment",
            Self::CurrentUser => "current_user",
            Self::AllUsers => "all_users",
            Self::Path => "path",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AwsCliToolStatus {
    pub source_mode: AwsCliSourceMode,
    pub resolved_source: Option<AwsCliResolvedSource>,
    pub executable_path: Option<String>,
    pub version: Option<String>,
    pub compatibility: Option<AwsCliCompatibility>,
    pub signature_verified: bool,
    pub ready: bool,
    pub installer_version: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedAwsCli {
    pub source: AwsCliResolvedSource,
    pub executable: PathBuf,
    pub runtime: ProviderRuntime,
    /// Digest of the non-secret shared-profile files bound by the service.
    /// The manager itself never parses or persists credential values.
    pub profile_binding_digest: Option<String>,
}

pub(crate) trait SignatureVerifier: Send + Sync {
    fn verify_publisher(&self, path: &Path, publisher: &str) -> Result<()>;
    fn verify_identity(&self, path: &Path, publisher: &str, thumbprint: &str) -> Result<()>;
}

struct SystemSignatureVerifier;

impl SignatureVerifier for SystemSignatureVerifier {
    fn verify_publisher(&self, path: &Path, publisher: &str) -> Result<()> {
        verify_authenticode(path, Some((publisher, None)))
    }

    fn verify_identity(&self, path: &Path, publisher: &str, thumbprint: &str) -> Result<()> {
        verify_authenticode(path, Some((publisher, Some(thumbprint))))
    }
}

// Only cache a successful version probe. Every read still discovers the
// executable, verifies its publisher and compares the complete file hash.
#[derive(Clone)]
struct RuntimeProbe {
    settings: filetools_core::AppSettings,
    resolved: ResolvedAwsCli,
    modified: std::time::SystemTime,
    checked: std::time::Instant,
}

pub struct AwsCliManager {
    manifest: Option<AwsCliInstallerManifest>,
    installer: Option<PathBuf>,
    signature_verifier: Arc<dyn SignatureVerifier>,
    install_operation: Mutex<()>,
    runtime_probe: Mutex<Option<RuntimeProbe>>,
}

impl AwsCliManager {
    pub fn new(config: AwsCliManagerConfig) -> Result<Self> {
        Self::new_with_verifier(config, Arc::new(SystemSignatureVerifier))
    }

    pub(crate) fn new_with_verifier(
        config: AwsCliManagerConfig,
        signature_verifier: Arc<dyn SignatureVerifier>,
    ) -> Result<Self> {
        let (manifest, installer) = match config.bundled_root {
            Some(bundled_root) => {
                let manifest_path = bundled_root.join(INSTALLER_MANIFEST_FILE);
                let manifest: AwsCliInstallerManifest =
                    serde_json::from_reader(File::open(&manifest_path).map_err(|error| {
                        FileToolsError::AwsCliIncompatible(format!(
                            "AWS CLI installer manifest is unavailable: {error}"
                        ))
                    })?)?;
                let installer = manifest.verify_resources(&bundled_root)?;
                (Some(manifest), Some(installer))
            }
            None => (None, None),
        };
        Ok(Self {
            manifest,
            installer,
            signature_verifier,
            install_operation: Mutex::new(()),
            runtime_probe: Mutex::new(None),
        })
    }

    pub fn status(
        &self,
        source_mode: AwsCliSourceMode,
        custom_path: Option<&str>,
        executor: &dyn CommandExecutor,
    ) -> Result<AwsCliToolStatus> {
        match self.resolve(source_mode, custom_path, executor) {
            Ok(resolved) => Ok(AwsCliToolStatus {
                source_mode,
                resolved_source: Some(resolved.source),
                executable_path: Some(resolved.executable.display().to_string()),
                version: Some(resolved.runtime.version),
                compatibility: Some(AwsCliCompatibility::Compatible),
                signature_verified: self.manifest.is_some() && cfg!(windows),
                ready: true,
                installer_version: self.installer_version().to_string(),
                message: "AWS CLI v2 已就绪".into(),
            }),
            Err(error) => Ok(AwsCliToolStatus {
                source_mode,
                resolved_source: None,
                executable_path: None,
                version: None,
                compatibility: Some(AwsCliCompatibility::Incompatible),
                signature_verified: false,
                ready: false,
                installer_version: self.installer_version().to_string(),
                message: error.to_string(),
            }),
        }
    }

    pub fn resolve(
        &self,
        source_mode: AwsCliSourceMode,
        custom_path: Option<&str>,
        executor: &dyn CommandExecutor,
    ) -> Result<ResolvedAwsCli> {
        self.clear_runtime_probe();
        let candidates = discovery_candidates(source_mode, custom_path)?;
        let strict = source_mode == AwsCliSourceMode::Custom;
        self.resolve_candidates(candidates, strict, executor)
    }

    pub(crate) fn clear_runtime_probe(&self) {
        self.runtime_probe.lock().take();
    }

    pub(crate) fn resolve_for_operation(
        &self,
        settings: &filetools_core::AppSettings,
        executor: &dyn CommandExecutor,
    ) -> Result<ResolvedAwsCli> {
        let candidates =
            discovery_candidates(settings.aws_cli_source, settings.aws_cli_path.as_deref())?;
        let cached = self.runtime_probe.lock().clone();
        if let Some(cached) = cached.filter(|entry| {
            &entry.settings == settings && entry.checked.elapsed() < Duration::from_secs(60)
        }) {
            let mut previous = cached.resolved;
            let first = candidates
                .iter()
                .find(|(_, path)| path.is_absolute() && path.is_file());
            if let Some((source, path)) = first {
                if *source == previous.source
                    && canonical_executable(path).as_ref().ok() == Some(&previous.executable)
                {
                    let metadata = fs::metadata(&previous.executable)?;
                    if metadata.len() == previous.runtime.size
                        && metadata.modified().ok() == Some(cached.modified)
                        && sha256_file(&previous.executable)? == previous.runtime.sha256
                    {
                        self.verify_runtime(&previous.executable)?;
                        previous.runtime.bound_at = chrono::Utc::now();
                        return Ok(previous);
                    }
                }
            }
        }
        self.clear_runtime_probe();
        let resolved = self.resolve_candidates(
            candidates,
            settings.aws_cli_source == AwsCliSourceMode::Custom,
            executor,
        )?;
        if let Ok(modified) =
            fs::metadata(&resolved.executable).and_then(|metadata| metadata.modified())
        {
            *self.runtime_probe.lock() = Some(RuntimeProbe {
                settings: settings.clone(),
                resolved: resolved.clone(),
                modified,
                checked: std::time::Instant::now(),
            });
        }
        Ok(resolved)
    }

    fn resolve_candidates(
        &self,
        candidates: Vec<(AwsCliResolvedSource, PathBuf)>,
        strict: bool,
        executor: &dyn CommandExecutor,
    ) -> Result<ResolvedAwsCli> {
        let mut failure = None;
        for (source, candidate) in candidates {
            // Absent search locations must not mask a rejected runtime's diagnosis.
            if !strict && (!candidate.is_absolute() || matches!(candidate.try_exists(), Ok(false)))
            {
                continue;
            }
            match self.probe_candidate(source, &candidate, executor) {
                Ok(resolved) => return Ok(resolved),
                Err(error) => {
                    failure = Some(error);
                    if strict {
                        break;
                    }
                }
            }
        }
        Err(match failure {
            Some(error @ FileToolsError::AwsCliIncompatible(_)) => error,
            Some(error) => FileToolsError::AwsCliIncompatible(error.to_string()),
            None => FileToolsError::AwsCliIncompatible(
                "未在安装目录、FILETOOLS_AWS_CLI 或 PATH 中发现可用的 AWS CLI v2".into(),
            ),
        })
    }

    pub fn ensure_ready(
        &self,
        source_mode: AwsCliSourceMode,
        custom_path: Option<&str>,
        executor: &dyn CommandExecutor,
        installer_executor: &dyn CommandExecutor,
    ) -> Result<ResolvedAwsCli> {
        let _operation = self.install_operation.lock();
        if let Ok(resolved) = self.resolve(source_mode, custom_path, executor) {
            return Ok(resolved);
        }
        if source_mode == AwsCliSourceMode::Custom {
            return Err(FileToolsError::AwsCliIncompatible(
                "指定的 AWS CLI 不可用，自动安装不会替换自定义路径".into(),
            ));
        }

        let (manifest, installer) = match (&self.manifest, &self.installer) {
            (Some(manifest), Some(installer)) => (manifest, installer),
            _ => {
                return Err(FileToolsError::AwsCliInstall(
                    "请先安装兼容的 AWS CLI v2，并将其加入 PATH，或在设置中指定可执行文件".into(),
                ));
            }
        };

        self.signature_verifier.verify_identity(
            installer,
            &manifest.publisher,
            &manifest.certificate_thumbprint,
        )?;
        let install_log = installer_log_path()?;
        let mut plan = CommandPlan::new(canonical_msiexec_path()?, INSTALL_TIMEOUT);
        plan.args = installer_args(installer, &install_log);
        plan.forward_live_output = false;
        let output = installer_executor
            .execute(&plan, &NeverCancelled)
            .map_err(|error| {
                FileToolsError::AwsCliInstall(format!(
                    "Windows Installer could not be started: {error}. Diagnostic log: {}",
                    install_log.display()
                ))
            })?;
        let restart_requested = ensure_installer_success(&output, &install_log)?;

        self.resolve(source_mode, custom_path, executor)
            .map_err(|error| {
                let restart = if restart_requested {
                    "（安装器请求重启）"
                } else {
                    ""
                };
                FileToolsError::AwsCliInstall(format!(
                    "安装完成后 AWS CLI 复检失败{restart}: {error}"
                ))
            })
    }

    pub fn installer_version(&self) -> &str {
        self.manifest
            .as_ref()
            .map(|manifest| manifest.version.as_str())
            .unwrap_or("external")
    }

    /// Enumerate profile names through AWS CLI without ever asking the CLI for
    /// credential fields. The output is treated as untrusted, bounded text and
    /// only validated profile names are returned to the UI.
    pub fn list_shared_profiles(
        &self,
        source_mode: AwsCliSourceMode,
        custom_path: Option<&str>,
        config_path: Option<&str>,
        credentials_path: Option<&str>,
        executor: &dyn CommandExecutor,
    ) -> Result<Vec<String>> {
        let resolved = self.resolve(source_mode, custom_path, executor)?;
        let mut plan = CommandPlan::new(&resolved.executable, VERSION_TIMEOUT);
        bind_aws_cli_output_encoding(&mut plan);
        plan.args = ["configure", "list-profiles"]
            .into_iter()
            .map(str::to_string)
            .collect();
        plan.forward_live_output = false;
        plan.environment_remove.extend(
            filetools_core::INHERITED_AWS_ENVIRONMENT
                .iter()
                .map(|value| (*value).to_string()),
        );
        plan.environment.insert("AWS_PAGER".into(), String::new());
        plan.environment
            .insert("AWS_EC2_METADATA_DISABLED".into(), "true".into());
        if let Some(path) = config_path.map(str::trim).filter(|value| !value.is_empty()) {
            let path = absolute_shared_file(path, "AWS config")?;
            plan.environment
                .insert("AWS_CONFIG_FILE".into(), path.display().to_string());
        }
        if let Some(path) = credentials_path
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let path = absolute_shared_file(path, "AWS credentials")?;
            plan.environment.insert(
                "AWS_SHARED_CREDENTIALS_FILE".into(),
                path.display().to_string(),
            );
        }
        let output = executor.execute(&plan, &NeverCancelled)?;
        ensure_probe_success(&output)?;
        parse_shared_profile_names(&output.stdout_tail)
    }

    fn probe_candidate(
        &self,
        source: AwsCliResolvedSource,
        candidate: &Path,
        executor: &dyn CommandExecutor,
    ) -> Result<ResolvedAwsCli> {
        let executable = canonical_executable(candidate)?;
        self.verify_runtime(&executable)?;
        let mut plan = CommandPlan::new(&executable, VERSION_TIMEOUT);
        bind_aws_cli_output_encoding(&mut plan);
        plan.args.push("--version".into());
        plan.forward_live_output = false;
        let output = executor.execute(&plan, &NeverCancelled)?;
        ensure_probe_success(&output)?;
        let version_output = format!("{} {}", output.stdout_tail, output.stderr_tail);
        let status = classify_aws_cli_version(&version_output);
        if status.compatibility != AwsCliCompatibility::Compatible {
            return Err(FileToolsError::AwsCliIncompatible(status.message));
        }
        let version = status.version.ok_or_else(|| {
            FileToolsError::AwsCliIncompatible("AWS CLI version is unavailable".into())
        })?;
        let baseline = self
            .manifest
            .as_ref()
            .map(|manifest| manifest.version.as_str())
            .unwrap_or(EXTERNAL_AWS_CLI_BASELINE);
        if compare_aws_cli_versions(&version, baseline)? == std::cmp::Ordering::Less {
            return Err(FileToolsError::AwsCliIncompatible(format!(
                "AWS CLI {version} is older than the supported baseline {}",
                baseline
            )));
        }
        let metadata = fs::metadata(&executable)?;
        Ok(ResolvedAwsCli {
            source,
            executable: executable.clone(),
            runtime: ProviderRuntime {
                kind: ProviderRuntimeKind::AwsCli,
                source: source.as_runtime_source().into(),
                executable_path: executable.display().to_string(),
                version,
                size: metadata.len(),
                sha256: sha256_file(&executable)?,
                binding_digest: None,
                bound_at: chrono::Utc::now(),
            },
            profile_binding_digest: None,
        })
    }

    fn verify_runtime(&self, executable: &Path) -> Result<()> {
        if let Some(manifest) = &self.manifest {
            self.signature_verifier
                .verify_publisher(executable, &manifest.publisher)
        } else if cfg!(windows) {
            Err(FileToolsError::AwsCliIncompatible(
                "Windows AWS CLI verification requires the bundled installer manifest".into(),
            ))
        } else {
            Ok(())
        }
    }
}

fn absolute_shared_file(value: &str, label: &str) -> Result<PathBuf> {
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(FileToolsError::BadRequest(format!(
            "{label} path must be absolute"
        )));
    }
    if path.to_string_lossy().len() > 4096 {
        return Err(FileToolsError::BadRequest(format!(
            "{label} path is too long"
        )));
    }
    Ok(path)
}

fn parse_shared_profile_names(output: &str) -> Result<Vec<String>> {
    let mut names = BTreeSet::new();
    for line in output.lines() {
        let name = line.trim();
        if name.is_empty() {
            continue;
        }
        if name.len() > 128
            || name.chars().any(char::is_control)
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
        {
            return Err(FileToolsError::AwsCliIncompatible(
                "AWS configure list-profiles returned an invalid profile name".into(),
            ));
        }
        names.insert(name.to_string());
    }
    Ok(names.into_iter().collect())
}

fn discovery_candidates(
    source_mode: AwsCliSourceMode,
    custom_path: Option<&str>,
) -> Result<Vec<(AwsCliResolvedSource, PathBuf)>> {
    if source_mode == AwsCliSourceMode::Custom {
        let path = custom_path
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                FileToolsError::AwsCliIncompatible("用户指定来源必须配置 AWS CLI 可执行文件".into())
            })?;
        return Ok(vec![(AwsCliResolvedSource::Custom, PathBuf::from(path))]);
    }
    if custom_path.is_some_and(|value| !value.trim().is_empty()) {
        return Err(FileToolsError::BadRequest(
            "仅用户指定来源可以配置 AWS CLI 路径".into(),
        ));
    }

    let mut candidates = Vec::new();
    if let Some(path) = env::var_os("FILETOOLS_AWS_CLI") {
        candidates.push((AwsCliResolvedSource::Environment, PathBuf::from(path)));
    }
    #[cfg(windows)]
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        candidates.push((
            AwsCliResolvedSource::CurrentUser,
            PathBuf::from(local)
                .join("Programs")
                .join("Amazon")
                .join("AWSCLIV2")
                .join("aws.exe"),
        ));
    }
    #[cfg(windows)]
    if let Some(program_files) = env::var_os("ProgramFiles") {
        candidates.push((
            AwsCliResolvedSource::AllUsers,
            PathBuf::from(program_files)
                .join("Amazon")
                .join("AWSCLIV2")
                .join("aws.exe"),
        ));
    }
    candidates.extend(discover_on_path(env::var_os("PATH").as_deref()));
    #[cfg(unix)]
    for bin in [
        "/usr/local/bin/aws",
        "/opt/homebrew/bin/aws",
        "/usr/bin/aws",
    ] {
        candidates.push((AwsCliResolvedSource::Path, PathBuf::from(bin)));
    }
    #[cfg(windows)]
    for path in persisted_windows_paths() {
        candidates.extend(discover_on_path(Some(path.as_os_str())));
    }
    deduplicate_candidates(&mut candidates);
    if source_mode == AwsCliSourceMode::Managed {
        for (source, _) in &mut candidates {
            if matches!(
                source,
                AwsCliResolvedSource::CurrentUser | AwsCliResolvedSource::AllUsers
            ) {
                *source = AwsCliResolvedSource::ManagedInstaller;
            }
        }
    }
    Ok(candidates)
}

fn discover_on_path(path: Option<&OsStr>) -> Vec<(AwsCliResolvedSource, PathBuf)> {
    path.into_iter()
        .flat_map(env::split_paths)
        .filter_map(|directory| {
            // Registry PATH values can retain references such as %LOCALAPPDATA%.
            #[cfg(windows)]
            let directory =
                PathBuf::from(winsafe::ExpandEnvironmentStrings(directory.to_str()?).ok()?);
            directory
                .is_absolute()
                .then(|| (AwsCliResolvedSource::Path, directory.join(AWS_EXECUTABLE)))
        })
        .collect()
}

#[cfg(windows)]
fn persisted_windows_paths() -> Vec<std::ffi::OsString> {
    use winreg::{
        enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
        RegKey,
    };

    [
        (HKEY_CURRENT_USER, "Environment"),
        (
            HKEY_LOCAL_MACHINE,
            "SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment",
        ),
    ]
    .into_iter()
    .filter_map(|(root, subkey)| {
        RegKey::predef(root)
            .open_subkey(subkey)
            .ok()?
            .get_value::<std::ffi::OsString, _>("Path")
            .ok()
            .filter(|value| !value.is_empty())
    })
    .collect()
}

fn deduplicate_candidates(candidates: &mut Vec<(AwsCliResolvedSource, PathBuf)>) {
    let mut seen = BTreeSet::new();
    #[cfg(windows)]
    candidates.retain(|(_, path)| seen.insert(path.to_string_lossy().to_ascii_lowercase()));
    #[cfg(unix)]
    candidates.retain(|(_, path)| seen.insert(path.clone()));
}

fn canonical_executable(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(FileToolsError::AwsCliIncompatible(
            "AWS CLI path must be absolute".into(),
        ));
    }
    let canonical = fs::canonicalize(path)
        .map_err(|error| FileToolsError::AwsCliIncompatible(format!("AWS CLI 不可用: {error}")))?;
    let metadata = fs::symlink_metadata(&canonical)?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || !canonical
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.eq_ignore_ascii_case(AWS_EXECUTABLE))
    {
        return Err(FileToolsError::AwsCliIncompatible(
            "请选择系统的 AWS CLI 可执行文件".into(),
        ));
    }
    Ok(canonical)
}

fn ensure_probe_success(output: &CommandOutput) -> Result<()> {
    if output.cancelled {
        return Err(FileToolsError::Cancelled);
    }
    if output.timed_out {
        return Err(FileToolsError::Timeout("AWS CLI version probe".into()));
    }
    if output.exit_code == Some(0) {
        Ok(())
    } else {
        Err(FileToolsError::AwsCliIncompatible(format!(
            "aws --version exited with {:?}",
            output.exit_code
        )))
    }
}

fn installer_args(installer: &Path, install_log: &Path) -> Vec<String> {
    vec![
        "/i".into(),
        external_windows_path(installer),
        "/qn".into(),
        "/norestart".into(),
        "REBOOT=ReallySuppress".into(),
        "ALLUSERS=2".into(),
        "MSIINSTALLPERUSER=1".into(),
        "/L*v".into(),
        external_windows_path(install_log),
    ]
}

// MSI source-directory resolution can reject verbatim paths with error 1314.
// Keep the canonical identity internally and render only argv in Win32 form.
fn external_windows_path(path: &Path) -> String {
    let value = path.to_string_lossy();
    if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = value.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        value.into_owned()
    }
}

fn ensure_installer_success(output: &CommandOutput, install_log: &Path) -> Result<bool> {
    if output.cancelled {
        return Err(FileToolsError::AwsCliInstall(
            "AWS CLI installer was cancelled".into(),
        ));
    }
    if output.timed_out {
        return Err(FileToolsError::AwsCliInstall(
            "AWS CLI installer timed out".into(),
        ));
    }
    match output.exit_code {
        Some(0) => Ok(false),
        Some(1641 | 3010) => Ok(true),
        Some(code) => Err(FileToolsError::AwsCliInstall(format!(
            "Windows Installer returned code {code}. Diagnostic log: {}",
            install_log.display()
        ))),
        None => Err(FileToolsError::AwsCliInstall(format!(
            "Windows Installer exited without a status code. Diagnostic log: {}",
            install_log.display()
        ))),
    }
}

fn installer_log_path() -> Result<PathBuf> {
    let path = env::temp_dir().join(INSTALL_LOG_FILE);
    if !path.is_absolute() || path.to_string_lossy().len() > 4096 {
        return Err(FileToolsError::AwsCliInstall(
            "Windows temporary directory is unavailable for installer diagnostics".into(),
        ));
    }
    Ok(path)
}

fn canonical_msiexec_path() -> Result<PathBuf> {
    let system_root = env::var_os("SystemRoot")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| FileToolsError::AwsCliInstall("SystemRoot is unavailable".into()))?;
    let system32 =
        fs::canonicalize(PathBuf::from(system_root).join("System32")).map_err(|error| {
            FileToolsError::AwsCliInstall(format!("Windows System32 is unavailable: {error}"))
        })?;
    let executable = fs::canonicalize(system32.join("msiexec.exe")).map_err(|error| {
        FileToolsError::AwsCliInstall(format!("canonical msiexec.exe is unavailable: {error}"))
    })?;
    if executable.parent() != Some(system32.as_path())
        || !executable
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.eq_ignore_ascii_case("msiexec.exe"))
    {
        return Err(FileToolsError::AwsCliInstall(
            "canonical msiexec.exe escaped Windows System32".into(),
        ));
    }
    Ok(executable)
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    // aws.exe hashing also runs from the Windows GUI/bootstrap main thread.
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(windows)]
fn verify_authenticode(path: &Path, expected: Option<(&str, Option<&str>)>) -> Result<()> {
    use std::{mem::size_of, os::windows::ffi::OsStrExt, ptr};
    use windows_sys::{
        core::GUID,
        Win32::Security::WinTrust::{
            WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_FILE_INFO,
            WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY,
            WTD_UI_NONE,
        },
    };

    let wide = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: wide.as_ptr(),
        hFile: ptr::null_mut(),
        pgKnownSubject: ptr::null_mut(),
    };
    let mut data: WINTRUST_DATA = unsafe { std::mem::zeroed() };
    data.cbStruct = size_of::<WINTRUST_DATA>() as u32;
    data.dwUIChoice = WTD_UI_NONE;
    data.fdwRevocationChecks = WTD_REVOKE_NONE;
    data.dwUnionChoice = WTD_CHOICE_FILE;
    data.Anonymous.pFile = &mut file_info;
    data.dwStateAction = WTD_STATEACTION_VERIFY;
    let mut action: GUID = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let status = unsafe {
        WinVerifyTrust(
            ptr::null_mut(),
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        )
    };
    let identity: Result<Option<(String, String)>> = if status == 0 {
        expected
            .map(|_| authenticode_signer_identity(&data))
            .transpose()
    } else {
        Ok(None)
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        WinVerifyTrust(
            ptr::null_mut(),
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        );
    }
    let identity = identity?;
    if status != 0 {
        Err(FileToolsError::AwsCliIncompatible(format!(
            "Authenticode trust validation failed for {} (0x{:08X})",
            path.display(),
            status as u32
        )))
    } else if let (Some((expected_publisher, expected_thumbprint)), Some(identity)) =
        (expected, identity)
    {
        let (actual_publisher, actual_thumbprint) = identity;
        if actual_publisher != expected_publisher
            || expected_thumbprint
                .is_some_and(|value| !actual_thumbprint.eq_ignore_ascii_case(value))
        {
            return Err(FileToolsError::AwsCliIncompatible(format!(
                "Authenticode signer identity mismatch for {}",
                path.display()
            )));
        }
        Ok(())
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn authenticode_signer_identity(
    data: &windows_sys::Win32::Security::WinTrust::WINTRUST_DATA,
) -> Result<(String, String)> {
    use std::ptr;
    use windows_sys::Win32::Security::{
        Cryptography::{
            CertGetCertificateContextProperty, CertGetNameStringW, CERT_NAME_SIMPLE_DISPLAY_TYPE,
            CERT_SHA1_HASH_PROP_ID,
        },
        WinTrust::{WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData},
    };

    let provider = unsafe { WTHelperProvDataFromStateData(data.hWVTStateData) };
    if provider.is_null() {
        return Err(FileToolsError::AwsCliIncompatible(
            "Authenticode provider state is unavailable".into(),
        ));
    }
    let signer = unsafe { WTHelperGetProvSignerFromChain(provider, 0, 0, 0) };
    if signer.is_null()
        || unsafe { (*signer).csCertChain } == 0
        || unsafe { (*signer).pasCertChain }.is_null()
    {
        return Err(FileToolsError::AwsCliIncompatible(
            "Authenticode signer certificate is unavailable".into(),
        ));
    }
    let certificate = unsafe { (*(*signer).pasCertChain).pCert };
    if certificate.is_null() {
        return Err(FileToolsError::AwsCliIncompatible(
            "Authenticode signer certificate context is unavailable".into(),
        ));
    }

    let name_len = unsafe {
        CertGetNameStringW(
            certificate,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            ptr::null(),
            ptr::null_mut(),
            0,
        )
    };
    if name_len <= 1 {
        return Err(FileToolsError::AwsCliIncompatible(
            "Authenticode publisher is unavailable".into(),
        ));
    }
    let mut name = vec![0_u16; name_len as usize];
    let written = unsafe {
        CertGetNameStringW(
            certificate,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            ptr::null(),
            name.as_mut_ptr(),
            name_len,
        )
    };
    if written != name_len {
        return Err(FileToolsError::AwsCliIncompatible(
            "Authenticode publisher could not be read".into(),
        ));
    }
    let publisher = String::from_utf16(&name[..name.len() - 1]).map_err(|_| {
        FileToolsError::AwsCliIncompatible("Authenticode publisher is invalid UTF-16".into())
    })?;

    let mut thumbprint_len = 0_u32;
    let measured = unsafe {
        CertGetCertificateContextProperty(
            certificate,
            CERT_SHA1_HASH_PROP_ID,
            ptr::null_mut(),
            &mut thumbprint_len,
        )
    };
    if measured == 0 || thumbprint_len == 0 || thumbprint_len > 64 {
        return Err(FileToolsError::AwsCliIncompatible(
            "Authenticode certificate thumbprint is unavailable".into(),
        ));
    }
    let mut thumbprint = vec![0_u8; thumbprint_len as usize];
    let read = unsafe {
        CertGetCertificateContextProperty(
            certificate,
            CERT_SHA1_HASH_PROP_ID,
            thumbprint.as_mut_ptr().cast(),
            &mut thumbprint_len,
        )
    };
    if read == 0 {
        return Err(FileToolsError::AwsCliIncompatible(
            "Authenticode certificate thumbprint could not be read".into(),
        ));
    }
    let thumbprint = thumbprint[..thumbprint_len as usize]
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    Ok((publisher, thumbprint))
}

#[cfg(not(windows))]
fn verify_authenticode(_path: &Path, _expected: Option<(&str, Option<&str>)>) -> Result<()> {
    Err(FileToolsError::AwsCliIncompatible(
        "AWS CLI Authenticode validation requires Windows".into(),
    ))
}

#[cfg(test)]
macro_rules! test_version {
    ($version:literal) => {
        if cfg!(windows) {
            concat!("aws-cli/", $version, " Python/3 Windows/11 exe/AMD64")
        } else if cfg!(target_os = "macos") {
            concat!("aws-cli/", $version, " Python/3 Darwin/24 exe/arm64")
        } else {
            concat!("aws-cli/", $version, " Python/3 Linux/6 exe/x86_64")
        }
    };
}
#[cfg(test)]
pub(crate) use test_version;

#[cfg(test)]
mod tests {
    use super::*;
    use filetools_core::Cancellation;
    use std::{collections::VecDeque, sync::Mutex as StdMutex};
    use tempfile::TempDir;

    struct AcceptSignature;

    impl SignatureVerifier for AcceptSignature {
        fn verify_publisher(&self, _path: &Path, _publisher: &str) -> Result<()> {
            Ok(())
        }

        fn verify_identity(&self, _path: &Path, _publisher: &str, _thumbprint: &str) -> Result<()> {
            Ok(())
        }
    }

    struct RejectRuntimePublisher;

    impl SignatureVerifier for RejectRuntimePublisher {
        fn verify_publisher(&self, _path: &Path, _publisher: &str) -> Result<()> {
            Err(FileToolsError::AwsCliIncompatible(
                "runtime publisher mismatch".into(),
            ))
        }

        fn verify_identity(&self, _path: &Path, _publisher: &str, _thumbprint: &str) -> Result<()> {
            Ok(())
        }
    }

    struct QueueExecutor {
        outputs: StdMutex<VecDeque<CommandOutput>>,
        plans: StdMutex<Vec<CommandPlan>>,
    }

    impl QueueExecutor {
        fn new(outputs: Vec<CommandOutput>) -> Self {
            Self {
                outputs: StdMutex::new(outputs.into()),
                plans: StdMutex::new(Vec::new()),
            }
        }

        fn plans(&self) -> Vec<CommandPlan> {
            self.plans.lock().unwrap().clone()
        }
    }

    impl CommandExecutor for QueueExecutor {
        fn execute(
            &self,
            plan: &CommandPlan,
            _cancellation: &dyn Cancellation,
        ) -> Result<CommandOutput> {
            self.plans.lock().unwrap().push(plan.clone());
            self.outputs
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| FileToolsError::Internal("missing test output".into()))
        }
    }

    fn output(code: i32, stderr: &str) -> CommandOutput {
        CommandOutput {
            exit_code: Some(code),
            stdout_tail: String::new(),
            stderr_tail: stderr.into(),
            timed_out: false,
            cancelled: false,
        }
    }

    #[test]
    fn strict_custom_discovery_binds_version_and_fingerprint() {
        let temporary = TempDir::new().unwrap();
        let executable = temporary.path().join(AWS_EXECUTABLE);
        fs::write(&executable, b"aws-v2").unwrap();
        let manager = manager(&temporary);
        let executor = QueueExecutor::new(vec![output(0, test_version!("2.36.34"))]);
        let resolved = manager
            .resolve(AwsCliSourceMode::Custom, executable.to_str(), &executor)
            .unwrap();
        assert_eq!(resolved.runtime.kind, ProviderRuntimeKind::AwsCli);
        assert_eq!(resolved.runtime.version, "2.36.34");
        assert_eq!(resolved.runtime.size, 6);
        assert_eq!(resolved.source, AwsCliResolvedSource::Custom);
        assert_eq!(
            executor.plans()[0]
                .environment
                .get("AWS_CLI_OUTPUT_ENCODING")
                .map(String::as_str),
            Some("UTF-8")
        );
    }

    #[test]
    fn installer_restart_is_reprobed_without_reboot() {
        let log = Path::new(r"C:\Temp\FileTools-aws-cli-install.log");
        assert!(ensure_installer_success(&output(1641, ""), log).unwrap());
        assert!(ensure_installer_success(&output(3010, ""), log).unwrap());
        assert!(!ensure_installer_success(&output(0, ""), log).unwrap());
    }

    #[test]
    fn installer_plan_forces_per_user_context_and_writes_verbose_log() {
        let installer = Path::new(r"C:\Program Files\FileTools\aws-cli\AWSCLIV2-User.msi");
        let log = Path::new(r"C:\Temp\FileTools-aws-cli-install.log");
        assert_eq!(
            installer_args(installer, log),
            vec![
                "/i",
                r"C:\Program Files\FileTools\aws-cli\AWSCLIV2-User.msi",
                "/qn",
                "/norestart",
                "REBOOT=ReallySuppress",
                "ALLUSERS=2",
                "MSIINSTALLPERUSER=1",
                "/L*v",
                r"C:\Temp\FileTools-aws-cli-install.log",
            ]
        );
    }

    #[test]
    fn installer_failure_preserves_exit_code_and_log_location() {
        let log = Path::new(r"C:\Temp\FileTools-aws-cli-install.log");
        let error = ensure_installer_success(&output(1603, ""), log).unwrap_err();
        assert_eq!(
            error.code(),
            filetools_core::ErrorCode::FtAwsCliInstallFailed
        );
        assert_eq!(
            error.to_string(),
            "AWS CLI installation failed: Windows Installer returned code 1603. Diagnostic log: C:\\Temp\\FileTools-aws-cli-install.log"
        );
    }

    #[test]
    fn installer_arguments_accept_verbatim_drive_and_unc_paths() {
        for (installer, expected, log, expected_log) in [
            (
                r"\\?\D:\Program Files\安装 资源\aws-cli\AWSCLIV2-User.msi",
                r"D:\Program Files\安装 资源\aws-cli\AWSCLIV2-User.msi",
                r"\\?\C:\Temp\安装 日志\FileTools-aws-cli-install.log",
                r"C:\Temp\安装 日志\FileTools-aws-cli-install.log",
            ),
            (
                r"\\?\UNC\server\shared files\aws-cli\AWSCLIV2-User.msi",
                r"\\server\shared files\aws-cli\AWSCLIV2-User.msi",
                r"\\?\UNC\server\logs\FileTools-aws-cli-install.log",
                r"\\server\logs\FileTools-aws-cli-install.log",
            ),
        ] {
            let args = installer_args(Path::new(installer), Path::new(log));
            assert_eq!(args[1], expected);
            assert_eq!(args[8], expected_log);
            assert_eq!(args.len(), 9);
        }
    }

    #[cfg(windows)]
    #[test]
    fn canonical_installer_resources_keep_identity_in_msiexec_arguments() {
        let temporary = TempDir::new().unwrap();
        let manager = manager(&temporary);
        let installer = manager.installer.as_ref().unwrap();
        assert!(installer.to_string_lossy().starts_with(r"\\?\"));
        let log = fs::canonicalize(temporary.path())
            .unwrap()
            .join(INSTALL_LOG_FILE);
        let args = installer_args(installer, &log);
        assert!(!args[1].starts_with(r"\\?\"));
        assert!(!args[8].starts_with(r"\\?\"));
        assert_eq!(fs::canonicalize(&args[1]).unwrap(), *installer);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "Runs real msiexec /a and retains an administrative image/log under repo tmp"]
    fn real_msiexec_normal_source_path_smoke() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let manager = AwsCliManager::new(AwsCliManagerConfig::bundled(
            repo.join("release/aws-cli/windows-x86_64"),
        ))
        .unwrap();
        manager
            .signature_verifier
            .verify_identity(
                manager.installer.as_ref().unwrap(),
                &manager.manifest.as_ref().unwrap().publisher,
                &manager.manifest.as_ref().unwrap().certificate_thumbprint,
            )
            .unwrap();
        let root = repo
            .join("tmp")
            .join(format!("msi-source-path-{}", uuid::Uuid::new_v4()));
        let source = root.join("Program Files/FileTools/aws-cli/AWSCLIV2-User.msi");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::copy(manager.installer.as_ref().unwrap(), &source).unwrap();
        let source = fs::canonicalize(source).unwrap();
        assert_eq!(
            sha256_file(&source).unwrap(),
            manager.manifest.as_ref().unwrap().installer.sha256
        );
        let root = fs::canonicalize(root).unwrap();
        let executor = crate::process::SystemCommandExecutor::new();
        let log = root.join("win32.log");
        let image = root.join("win32-image");
        let mut plan = CommandPlan::new(canonical_msiexec_path().unwrap(), INSTALL_TIMEOUT);
        plan.args = installer_args(&source, &log);
        // Exercise source handling without registering a product or changing PATH.
        plan.args[0] = "/a".into();
        plan.args
            .push(format!("TARGETDIR={}", external_windows_path(&image)));
        plan.forward_live_output = false;
        let result = executor.execute(&plan, &NeverCancelled).unwrap();
        eprintln!(
            "MSI Win32 source-path smoke: exit={:?}; log={}",
            result.exit_code,
            log.display()
        );
        assert!(!result.timed_out && !result.cancelled);
        assert_eq!(result.exit_code, Some(0), "Inspect {}", log.display());
        assert!(image.join("AWSCLIV2-User.msi").is_file());
        let extracted = image.join("Programs/Amazon/AWSCLIV2/aws.exe");
        assert!(extracted.is_file());
        manager
            .signature_verifier
            .verify_publisher(&extracted, &manager.manifest.as_ref().unwrap().publisher)
            .unwrap();
    }

    #[test]
    fn runtime_probe_only_reuses_a_verified_unchanged_runtime() {
        let temporary = TempDir::new().unwrap();
        let executable = temporary.path().join(AWS_EXECUTABLE);
        fs::write(&executable, b"aws-v2").unwrap();
        let manager = manager(&temporary);
        let good = || output(0, test_version!("2.40.0"));
        let executor =
            QueueExecutor::new(vec![output(1, "failed"), good(), good(), good(), good()]);
        let mut settings = filetools_core::AppSettings {
            aws_cli_source: AwsCliSourceMode::Custom,
            aws_cli_path: Some(executable.display().to_string()),
            ..Default::default()
        };
        assert!(manager.resolve_for_operation(&settings, &executor).is_err());
        let expected = manager.resolve_for_operation(&settings, &executor).unwrap();
        assert_eq!(
            manager
                .resolve_for_operation(&settings, &executor)
                .unwrap()
                .executable,
            expected.executable
        );
        assert_eq!(executor.plans().len(), 2);
        // Even a replacement of identical length and mtime must be re-probed.
        let modified = fs::metadata(&executable).unwrap().modified().unwrap();
        fs::write(&executable, b"aws-V2").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&executable)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        manager.resolve_for_operation(&settings, &executor).unwrap();
        assert_eq!(executor.plans().len(), 3);
        settings.active_obs_profile_id = Some(uuid::Uuid::new_v4());
        manager.resolve_for_operation(&settings, &executor).unwrap();
        manager.clear_runtime_probe();
        manager.resolve_for_operation(&settings, &executor).unwrap();
        assert_eq!(executor.plans().len(), 5);
    }

    #[test]
    fn rejects_older_v2_and_accepts_newer_v2_without_downgrade() {
        let temporary = TempDir::new().unwrap();
        let executable = temporary.path().join(AWS_EXECUTABLE);
        fs::write(&executable, b"aws-v2").unwrap();
        let manager = manager(&temporary);
        let old = QueueExecutor::new(vec![output(0, test_version!("2.35.0"))]);
        assert!(matches!(
            manager.resolve(AwsCliSourceMode::Custom, executable.to_str(), &old),
            Err(FileToolsError::AwsCliIncompatible(_))
        ));

        let newer = QueueExecutor::new(vec![output(0, test_version!("2.40.0"))]);
        assert_eq!(
            manager
                .resolve(AwsCliSourceMode::Custom, executable.to_str(), &newer)
                .unwrap()
                .runtime
                .version,
            "2.40.0"
        );
    }

    #[test]
    fn rejects_runtime_with_wrong_authenticode_publisher() {
        let temporary = TempDir::new().unwrap();
        let executable = temporary.path().join(AWS_EXECUTABLE);
        fs::write(&executable, b"aws-v2").unwrap();
        let manager = manager_with_verifier(&temporary, Arc::new(RejectRuntimePublisher));
        let executor = QueueExecutor::new(vec![output(0, test_version!("2.36.34"))]);
        let error = match manager.resolve(AwsCliSourceMode::Custom, executable.to_str(), &executor)
        {
            Ok(_) => panic!("wrong runtime publisher must fail closed"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("publisher mismatch"));
    }

    #[test]
    fn profile_name_decoder_is_bounded_sorted_and_rejects_paths() {
        assert_eq!(
            parse_shared_profile_names("zeta\nobs\nobs\n\n").unwrap(),
            vec!["obs".to_string(), "zeta".to_string()]
        );
        assert!(parse_shared_profile_names("../credentials\n").is_err());
        assert!(parse_shared_profile_names(&"x".repeat(129)).is_err());
    }

    #[test]
    fn path_discovery_preserves_directories_with_spaces() {
        let temporary = TempDir::new().unwrap();
        let directory = temporary.path().join("Program Files").join("AWSCLIV2");
        let path = env::join_paths([directory.as_path(), Path::new(""), Path::new("bin")]).unwrap();
        assert_eq!(
            discover_on_path(Some(&path)),
            vec![(AwsCliResolvedSource::Path, directory.join(AWS_EXECUTABLE))]
        );
    }

    #[cfg(windows)]
    #[test]
    fn path_discovery_expands_windows_environment_references() {
        let directory = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
        assert_eq!(
            discover_on_path(Some(OsStr::new("%SystemRoot%\\System32;relative;"))),
            vec![(AwsCliResolvedSource::Path, directory.join(AWS_EXECUTABLE))]
        );
    }

    #[test]
    fn lists_profiles_without_requesting_or_returning_credentials() {
        let temporary = TempDir::new().unwrap();
        let manager = manager(&temporary);
        let config = temporary.path().join("config");
        let credentials = temporary.path().join("credentials");
        fs::write(&config, "[profile obs]\nregion = us-east-1\n").unwrap();
        fs::write(
            &credentials,
            "[obs]\naws_access_key_id = SHOULD_NOT_BE_RETURNED\naws_secret_access_key = SECRET\n",
        )
        .unwrap();
        let executable = temporary.path().join(AWS_EXECUTABLE);
        fs::write(&executable, b"aws-v2").unwrap();
        let executor = QueueExecutor::new(vec![
            output(0, test_version!("2.36.34")),
            CommandOutput {
                exit_code: Some(0),
                stdout_tail: "zeta\nobs\n".into(),
                stderr_tail: String::new(),
                timed_out: false,
                cancelled: false,
            },
        ]);
        let names = manager
            .list_shared_profiles(
                AwsCliSourceMode::Custom,
                executable.to_str(),
                Some(config.to_str().unwrap()),
                Some(credentials.to_str().unwrap()),
                &executor,
            )
            .unwrap();
        assert_eq!(names, vec!["obs", "zeta"]);
        assert!(executor.plans().iter().all(|plan| {
            plan.environment
                .get("AWS_CLI_OUTPUT_ENCODING")
                .is_some_and(|value| value == "UTF-8")
        }));
    }

    #[test]
    fn automatic_discovery_ignores_relative_path_entries() {
        let temporary = TempDir::new().unwrap();
        let manager = manager(&temporary);
        let candidates = vec![
            (AwsCliResolvedSource::Environment, PathBuf::from("aws.exe")),
            (
                AwsCliResolvedSource::Path,
                temporary.path().join("missing/aws.exe"),
            ),
            (AwsCliResolvedSource::Path, PathBuf::from("bin/aws.exe")),
        ];
        let executor = QueueExecutor::new(Vec::new());
        let error = manager
            .resolve_candidates(candidates, false, &executor)
            .unwrap_err();
        assert!(error.to_string().contains("FILETOOLS_AWS_CLI 或 PATH"));
        assert!(!error.to_string().contains("path must be absolute"));
        assert!(executor.plans().is_empty());
    }

    #[test]
    fn discovery_preserves_rejected_runtime_error_without_nesting() {
        let temporary = TempDir::new().unwrap();
        let manager = manager_with_verifier(&temporary, Arc::new(RejectRuntimePublisher));
        let executable = temporary.path().join(AWS_EXECUTABLE);
        fs::write(&executable, b"aws-v2").unwrap();
        let executor = QueueExecutor::new(Vec::new());
        let error = manager
            .resolve_candidates(
                vec![
                    (AwsCliResolvedSource::Path, executable),
                    (
                        AwsCliResolvedSource::Path,
                        temporary.path().join("missing/aws.exe"),
                    ),
                    (AwsCliResolvedSource::Path, PathBuf::from("aws.exe")),
                ],
                false,
                &executor,
            )
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "AWS CLI is not compatible: runtime publisher mismatch"
        );
        assert!(executor.plans().is_empty());
    }

    #[test]
    fn custom_relative_path_is_rejected_without_probe_or_install() {
        let temporary = TempDir::new().unwrap();
        let manager = manager(&temporary);
        let executor = QueueExecutor::new(Vec::new());
        let error = manager
            .resolve(AwsCliSourceMode::Custom, Some("aws.exe"), &executor)
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "AWS CLI is not compatible: AWS CLI path must be absolute"
        );
        assert!(manager
            .ensure_ready(
                AwsCliSourceMode::Custom,
                Some("aws.exe"),
                &executor,
                &executor
            )
            .is_err());
        assert!(executor.plans().is_empty());
    }

    fn manager(temporary: &TempDir) -> AwsCliManager {
        manager_with_verifier(temporary, Arc::new(AcceptSignature))
    }

    fn manager_with_verifier(
        temporary: &TempDir,
        verifier: Arc<dyn SignatureVerifier>,
    ) -> AwsCliManager {
        let bundled = temporary.path().join("bundle");
        fs::create_dir(&bundled).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("release/aws-cli/windows-x86_64");
        for name in [
            INSTALLER_MANIFEST_FILE,
            "AWSCLIV2-User.msi",
            "LICENSE.txt",
            "NOTICE.txt",
        ] {
            fs::copy(source.join(name), bundled.join(name)).unwrap();
        }
        AwsCliManager::new_with_verifier(AwsCliManagerConfig::bundled(bundled), verifier).unwrap()
    }
}
