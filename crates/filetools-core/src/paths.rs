use crate::error::{FileToolsError, Result};
use serde::{de::Error as _, Deserialize, Deserializer, Serialize, Serializer};
use std::{
    fmt, fs, io,
    net::Ipv4Addr,
    path::{Component, Path, PathBuf},
};
use url::Url;
use uuid::Uuid;

const MAX_OBS_URL_BYTES: usize = 8192;
#[cfg(windows)]
const ERROR_UNRECOGNIZED_VOLUME: i32 = 1005;

#[derive(Debug, Clone, PartialEq, Eq)]
enum LocalPathResolution {
    Canonical,
    #[cfg(windows)]
    ValidatedWindowsDrive {
        root: PathBuf,
        volume_serial_number: u64,
        file_index: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedLocalPath {
    path: PathBuf,
    identity: PathBuf,
    resolution: LocalPathResolution,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalRoot {
    canonical: PathBuf,
    #[serde(skip_serializing)]
    identity: PathBuf,
    #[serde(skip_serializing)]
    resolution: LocalPathResolution,
}

impl<'de> Deserialize<'de> for LocalRoot {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RootDto {
            canonical: PathBuf,
        }

        let value = RootDto::deserialize(deserializer)?;
        // Persisted roots were canonicalized when they were created, so the
        // stored value doubles as the identity. Deserialization must not touch
        // the filesystem: a detached drive would otherwise fail every task
        // decode at startup and abort the app. Consumers re-derive a live root
        // through `LocalRoot::new` before resolving paths, which re-runs every
        // existence, reparse, boundary, and volume-identity check and reports
        // problems as task-level errors.
        Ok(Self {
            identity: value.canonical.clone(),
            canonical: value.canonical,
            resolution: LocalPathResolution::Canonical,
        })
    }
}

impl LocalRoot {
    pub fn new(path: impl AsRef<Path>) -> Result<Self> {
        let input = path.as_ref();
        if !input.is_absolute() {
            return Err(FileToolsError::BadRequest(
                "local root must be absolute".into(),
            ));
        }
        reject_reparse_on_input(input)?;
        let metadata = fs::symlink_metadata(input)
            .map_err(|error| local_path_error(input, "inspect", error))?;
        if !metadata.is_dir() {
            return Err(FileToolsError::BadRequest(format!(
                "local root is not a directory: {}",
                input.display()
            )));
        }
        if is_reparse_or_symlink(&metadata) {
            return Err(FileToolsError::SymlinkEscape(input.display().to_string()));
        }
        let resolved = canonicalize_root(input)?;
        Ok(Self {
            canonical: resolved.path,
            identity: resolved.identity,
            resolution: resolved.resolution,
        })
    }

    pub fn path(&self) -> &Path {
        &self.canonical
    }

    pub fn resolve_existing(&self, path: impl AsRef<Path>) -> Result<LocalLocation> {
        self.resolve(path.as_ref(), true)
    }

    pub fn resolve_target(&self, path: impl AsRef<Path>) -> Result<LocalLocation> {
        self.resolve(path.as_ref(), false)
    }

    /// Resolve a file yielded by the inventory walker after its directory was validated.
    pub(crate) fn inspect_walked_file(&self, input: &Path) -> Result<(PathBuf, fs::Metadata)> {
        let resolved = match self.resolution {
            LocalPathResolution::Canonical => {
                let canonical = fs::canonicalize(input)
                    .map_err(|error| local_path_error(input, "canonicalize", error))?;
                if canonical == input && canonical.starts_with(&self.canonical) {
                    canonical
                } else {
                    self.resolve_existing(input)?.path
                }
            }
            #[cfg(windows)]
            LocalPathResolution::ValidatedWindowsDrive { .. } => self.resolve_existing(input)?.path,
        };
        let metadata = fs::symlink_metadata(&resolved)
            .map_err(|error| local_path_error(&resolved, "inspect", error))?;
        if is_reparse_or_symlink(&metadata) {
            return Err(FileToolsError::SymlinkEscape(
                resolved.display().to_string(),
            ));
        }
        if !metadata.is_file() {
            return Err(FileToolsError::Io(io::Error::other(format!(
                "inventory entry changed from a file while scanning: {}",
                resolved.display()
            ))));
        }
        Ok((resolved, metadata))
    }

    /// Discovery has already created and validated the parent directory.
    /// Resolve just this leaf (or its parent if absent) on canonical volumes.
    /// Workers always repeat full target resolution immediately before I/O.
    pub(crate) fn inspect_walked_target(&self, target: PathBuf) -> Result<PathBuf> {
        if matches!(self.resolution, LocalPathResolution::Canonical) {
            let existing = match fs::symlink_metadata(&target) {
                Ok(metadata) if is_reparse_or_symlink(&metadata) => {
                    return Err(FileToolsError::SymlinkEscape(target.display().to_string()));
                }
                Ok(_) => Some(target.as_path()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => target.parent(),
                Err(error) => return Err(local_path_error(&target, "inspect", error)),
            };
            if let Some(path) = existing {
                let canonical = fs::canonicalize(path)
                    .map_err(|error| local_path_error(path, "canonicalize", error))?;
                if canonical == path && canonical.starts_with(&self.canonical) {
                    return Ok(target);
                }
            }
        }
        Ok(self.resolve_target(target)?.path)
    }

    fn resolve(&self, path: &Path, require_exists: bool) -> Result<LocalLocation> {
        if !path.is_absolute() {
            return Err(FileToolsError::BadRequest(
                "local paths must be absolute".into(),
            ));
        }
        reject_reparse_on_input(path)?;
        let resolved = canonicalize_allow_missing(path, require_exists, &self.resolution)?;
        if !resolved.identity.starts_with(&self.identity) {
            return Err(FileToolsError::LocalBoundaryConflict(format!(
                "{} escapes {}",
                resolved.path.display(),
                self.canonical.display()
            )));
        }
        ensure_no_reparse_components(
            &self.canonical,
            &self.identity,
            &resolved.path,
            &resolved.identity,
            require_exists,
        )?;
        Ok(LocalLocation {
            root: self.canonical.clone(),
            path: resolved.path,
            root_identity: self.identity.clone(),
            path_identity: resolved.identity,
        })
    }
}

fn reject_reparse_on_input(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    let mut reached_root = false;
    for component in path.components() {
        current.push(component.as_os_str());
        if matches!(component, Component::RootDir) {
            reached_root = true;
        }
        if !reached_root {
            continue;
        }
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(local_path_error(&current, "inspect", error)),
        };
        if is_reparse_or_symlink(&metadata) {
            return Err(FileToolsError::SymlinkEscape(current.display().to_string()));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalLocation {
    root: PathBuf,
    path: PathBuf,
    #[serde(skip_serializing)]
    root_identity: PathBuf,
    #[serde(skip_serializing)]
    path_identity: PathBuf,
}

impl<'de> Deserialize<'de> for LocalLocation {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct LocationDto {
            root: PathBuf,
            path: PathBuf,
        }

        let value = LocationDto::deserialize(deserializer)?;
        // Same contract as LocalRoot::deserialize: the stored values are the
        // canonical forms captured at creation time, so decoding stays free of
        // filesystem access and a detached drive cannot break startup recovery
        // or history listing. Reuse goes through `LocalRoot::new` +
        // `resolve_*`, which re-enforces every live-path invariant and turns a
        // missing drive into a task-level error.
        Ok(Self {
            root: value.root.clone(),
            root_identity: value.root,
            path: value.path.clone(),
            path_identity: value.path,
        })
    }
}

impl LocalLocation {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_root(&self) -> bool {
        self.path_identity == self.root_identity
    }

    pub fn relative_path(&self) -> &Path {
        self.path_identity
            .strip_prefix(&self.root_identity)
            .unwrap_or(Path::new(""))
    }

    pub fn contains(&self, other: &Self) -> bool {
        self.root_identity == other.root_identity
            && other.path_identity.starts_with(&self.path_identity)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObsLocation {
    bucket: String,
    key: String,
    prefix: bool,
}

impl Serialize for ObsLocation {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.normalized())
    }
}

impl<'de> Deserialize<'de> for ObsLocation {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).map_err(D::Error::custom)
    }
}

impl ObsLocation {
    pub fn parse(input: &str) -> Result<Self> {
        if input.len() > MAX_OBS_URL_BYTES || input.chars().any(char::is_control) {
            return Err(FileToolsError::BadRequest(
                "OBS URL must be bounded, contain no control characters, and start with s3://"
                    .into(),
            ));
        }
        // Persisted tasks created before the AWS CLI migration used obs://.
        // Accept that legacy spelling only as input; every serialization and
        // display path below emits the AWS-native s3:// form.
        let rest = input
            .strip_prefix("s3://")
            .or_else(|| input.strip_prefix("obs://"))
            .ok_or_else(|| {
                FileToolsError::BadRequest(
                    "OBS URL must be bounded, contain no control characters, and start with s3://"
                        .into(),
                )
            })?;
        let (bucket, raw_key) = rest.split_once('/').unwrap_or((rest, ""));
        validate_obs_bucket_name(bucket)?;
        // `?` and `#` are legal anywhere in an S3/OBS key (the OBS endpoint
        // emits them raw even with --encoding-type url), so they must survive
        // re-parsing of listed keys. Backslash stays rejected: local download
        // path construction and AWS CLI recursive transfers both treat it as a
        // Windows path separator, which would allow a `..\` key segment to
        // escape the destination directory.
        if raw_key.contains('\\') {
            return Err(FileToolsError::BadRequest(
                "OBS object path cannot contain a backslash: it is reserved as a local path separator and would break download path safety"
                    .into(),
            ));
        }
        let prefix = raw_key.is_empty() || raw_key.ends_with('/');
        let mut segments = Vec::new();
        for segment in raw_key.split('/') {
            if segment.is_empty() {
                continue;
            }
            if matches!(segment, "." | "..") {
                return Err(FileToolsError::ObsBoundaryConflict(
                    "OBS paths cannot contain dot segments".into(),
                ));
            }
            segments.push(segment);
        }
        Ok(Self {
            bucket: bucket.to_string(),
            key: segments.join("/"),
            prefix,
        })
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub const fn is_prefix(&self) -> bool {
        self.prefix
    }

    pub fn contains(&self, other: &Self) -> bool {
        if self.bucket != other.bucket {
            return false;
        }
        if self.key.is_empty() {
            return true;
        }
        other.key == self.key
            || self.prefix
                && other
                    .key
                    .strip_prefix(&self.key)
                    .is_some_and(|suffix| suffix.starts_with('/'))
    }

    pub fn normalized(&self) -> String {
        self.to_string()
    }
}

pub fn normalize_obs_bucket_name(input: &str) -> Result<Option<String>> {
    let bucket = input.trim();
    if bucket.is_empty() {
        return Ok(None);
    }
    validate_obs_bucket_name(bucket)?;
    Ok(Some(bucket.to_string()))
}

pub fn default_obs_location(bucket: &str) -> Result<ObsLocation> {
    let bucket = normalize_obs_bucket_name(bucket)?.ok_or_else(|| {
        FileToolsError::BadRequest("OBS default bucket must be configured".into())
    })?;
    ObsLocation::parse(&format!("s3://{bucket}/"))
}

impl fmt::Display for ObsLocation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.key.is_empty() {
            write!(formatter, "s3://{}/", self.bucket)
        } else if self.prefix {
            write!(formatter, "s3://{}/{}/", self.bucket, self.key)
        } else {
            write!(formatter, "s3://{}/{}", self.bucket, self.key)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObsScope {
    profile_id: Option<Uuid>,
    endpoint: Option<String>,
    boundary: ObsLocation,
}

impl ObsScope {
    pub fn new(
        profile_id: Option<Uuid>,
        endpoint: Option<String>,
        boundary: ObsLocation,
    ) -> Result<Self> {
        if !boundary.is_prefix() {
            return Err(FileToolsError::BadRequest(
                "OBS scope boundary must be a bucket or prefix URL ending with /".into(),
            ));
        }
        let endpoint = match endpoint {
            Some(endpoint) => Some(normalize_obs_endpoint(&endpoint)?),
            None => None,
        };
        Ok(Self {
            profile_id,
            endpoint,
            boundary,
        })
    }

    pub const fn profile_id(&self) -> Option<Uuid> {
        self.profile_id
    }

    pub fn endpoint(&self) -> Option<&str> {
        self.endpoint.as_deref()
    }

    pub const fn boundary(&self) -> &ObsLocation {
        &self.boundary
    }

    pub fn validate(&self, location: &ObsLocation) -> Result<()> {
        if self.boundary.contains(location) {
            Ok(())
        } else {
            Err(FileToolsError::ObsBoundaryConflict(format!(
                "{} escapes {}",
                location, self.boundary
            )))
        }
    }

    pub fn same_storage(&self, other: &Self) -> bool {
        self.profile_id == other.profile_id
            && self.endpoint == other.endpoint
            && self.boundary == other.boundary
    }
}

impl Serialize for ObsScope {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        #[derive(Serialize)]
        struct ScopeDto<'a> {
            profile_id: Option<Uuid>,
            endpoint: Option<&'a str>,
            boundary: &'a ObsLocation,
        }

        ScopeDto {
            profile_id: self.profile_id,
            endpoint: self.endpoint.as_deref(),
            boundary: &self.boundary,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ObsScope {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct ScopeDto {
            profile_id: Option<Uuid>,
            endpoint: Option<String>,
            boundary: ObsLocation,
        }

        let value = ScopeDto::deserialize(deserializer)?;
        Self::new(value.profile_id, value.endpoint, value.boundary).map_err(D::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "storage", rename_all = "snake_case")]
pub enum StorageLocation {
    #[non_exhaustive]
    Local { location: LocalLocation },
    #[non_exhaustive]
    Obs {
        location: ObsLocation,
        scope: ObsScope,
    },
}

impl<'de> Deserialize<'de> for StorageLocation {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(tag = "storage", rename_all = "snake_case")]
        enum LocationDto {
            Local {
                location: LocalLocation,
            },
            Obs {
                location: ObsLocation,
                scope: ObsScope,
            },
        }

        match LocationDto::deserialize(deserializer)? {
            LocationDto::Local { location } => Ok(Self::local(location)),
            LocationDto::Obs { location, scope } => {
                Self::obs(location, scope).map_err(D::Error::custom)
            }
        }
    }
}

impl StorageLocation {
    pub fn local(location: LocalLocation) -> Self {
        Self::Local { location }
    }

    pub fn obs(location: ObsLocation, scope: ObsScope) -> Result<Self> {
        scope.validate(&location)?;
        Ok(Self::Obs { location, scope })
    }

    pub const fn is_local(&self) -> bool {
        matches!(self, Self::Local { .. })
    }

    pub const fn is_obs(&self) -> bool {
        matches!(self, Self::Obs { .. })
    }
}

pub(crate) fn is_reparse_or_symlink(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

pub fn normalize_obs_endpoint(input: &str) -> Result<String> {
    let input = input.trim();
    if input.is_empty() || input.len() > 2048 || input.chars().any(char::is_control) {
        return Err(FileToolsError::BadRequest(
            "OBS endpoint must be a bounded HTTP(S) URL".into(),
        ));
    }
    let endpoint = Url::parse(input).map_err(|_| {
        FileToolsError::BadRequest("OBS endpoint must be a bounded HTTP(S) URL".into())
    })?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
        || endpoint.path() != "/"
    {
        return Err(FileToolsError::BadRequest(
            "OBS endpoint must be an HTTP(S) origin without credentials, query, or fragment".into(),
        ));
    }
    Ok(endpoint.to_string().trim_end_matches('/').to_string())
}

fn canonicalize_root(path: &Path) -> Result<ResolvedLocalPath> {
    canonicalize_root_result(path, fs::canonicalize(path))
}

fn canonicalize_root_result(
    path: &Path,
    canonicalized: io::Result<PathBuf>,
) -> Result<ResolvedLocalPath> {
    match canonicalized {
        Ok(canonical) => Ok(ResolvedLocalPath {
            path: canonical.clone(),
            identity: canonical,
            resolution: LocalPathResolution::Canonical,
        }),
        Err(error) => {
            #[cfg(windows)]
            if error.raw_os_error() == Some(ERROR_UNRECOGNIZED_VOLUME)
                && is_absolute_windows_drive_path(path)
            {
                let fallback = validated_windows_drive_path(path).map_err(|fallback_error| {
                    winfsp_identity_error(path, &error, fallback_error)
                })?;
                return Ok(ResolvedLocalPath {
                    identity: validated_windows_drive_identity(&fallback),
                    resolution: LocalPathResolution::ValidatedWindowsDrive {
                        root: fallback.path.clone(),
                        volume_serial_number: fallback.volume_serial_number,
                        file_index: fallback.file_index,
                    },
                    path: fallback.path,
                });
            }
            Err(local_path_error(path, "canonicalize", error))
        }
    }
}

fn canonicalize_existing(
    path: &Path,
    resolution: &LocalPathResolution,
) -> Result<ResolvedLocalPath> {
    match resolution {
        LocalPathResolution::Canonical => {
            let canonical = fs::canonicalize(path)
                .map_err(|error| local_path_error(path, "canonicalize", error))?;
            Ok(ResolvedLocalPath {
                path: canonical.clone(),
                identity: canonical,
                resolution: resolution.clone(),
            })
        }
        #[cfg(windows)]
        LocalPathResolution::ValidatedWindowsDrive {
            root,
            volume_serial_number,
            file_index,
        } => {
            let current_root = validated_windows_drive_path(root)?;
            if current_root.volume_serial_number != *volume_serial_number
                || current_root.file_index != *file_index
            {
                return Err(FileToolsError::LocalBoundaryConflict(format!(
                    "WinFsp drive identity changed while resolving {}",
                    path.display()
                )));
            }
            let fallback = validated_windows_drive_path(path)?;
            if fallback.volume_serial_number != *volume_serial_number {
                return Err(FileToolsError::LocalBoundaryConflict(format!(
                    "{} is on a different WinFsp volume than {}",
                    fallback.path.display(),
                    root.display()
                )));
            }
            let identity = validated_windows_drive_identity(&fallback);
            Ok(ResolvedLocalPath {
                path: fallback.path,
                identity,
                resolution: resolution.clone(),
            })
        }
    }
}

fn canonicalize_allow_missing(
    path: &Path,
    require_exists: bool,
    resolution: &LocalPathResolution,
) -> Result<ResolvedLocalPath> {
    let mut ancestor = path;
    let mut suffix = Vec::new();
    loop {
        match fs::symlink_metadata(ancestor) {
            Ok(_) if suffix.is_empty() => return canonicalize_existing(path, resolution),
            Ok(_) => break,
            Err(error) if !require_exists && error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(local_path_error(ancestor, "inspect", error)),
        }
        let name = ancestor.file_name().ok_or_else(|| {
            FileToolsError::LocalBoundaryConflict(format!(
                "path has no existing ancestor: {}",
                path.display()
            ))
        })?;
        suffix.push(name.to_os_string());
        ancestor = ancestor
            .parent()
            .ok_or_else(|| FileToolsError::LocalBoundaryConflict(path.display().to_string()))?;
    }
    let mut resolved = canonicalize_existing(ancestor, resolution)?;
    for component in suffix.iter().rev() {
        resolved.path.push(component);
        resolved.identity.push(component);
    }
    reject_parent_components(&resolved.path)?;
    Ok(resolved)
}

fn reject_parent_components(path: &Path) -> Result<()> {
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(FileToolsError::LocalBoundaryConflict(
            path.display().to_string(),
        ));
    }
    Ok(())
}

fn ensure_no_reparse_components(
    root: &Path,
    root_identity: &Path,
    path: &Path,
    path_identity: &Path,
    require_leaf: bool,
) -> Result<()> {
    let relative = path_identity
        .strip_prefix(root_identity)
        .map_err(|_| FileToolsError::LocalBoundaryConflict(path.display().to_string()))?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component.as_os_str());
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if !require_leaf && error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(local_path_error(&current, "inspect", error)),
        };
        if is_reparse_or_symlink(&metadata) {
            return Err(FileToolsError::SymlinkEscape(current.display().to_string()));
        }
    }
    // A non-root leaf was checked as the last path component above.
    if require_leaf && relative.as_os_str().is_empty() {
        fs::symlink_metadata(path).map_err(|error| local_path_error(path, "inspect", error))?;
    }
    Ok(())
}

fn local_path_error(path: &Path, action: &str, error: io::Error) -> FileToolsError {
    match error.kind() {
        io::ErrorKind::NotFound => FileToolsError::NotFound(format!(
            "local path is not visible to FileTools: {}. Ensure the drive or mount is available in the same user session",
            path.display()
        )),
        io::ErrorKind::PermissionDenied => FileToolsError::Io(io::Error::new(
            error.kind(),
            format!(
                "FileTools cannot {action} local path {} because access was denied. Check the path permissions and mount session",
                path.display()
            ),
        )),
        _ => FileToolsError::Io(io::Error::new(
            error.kind(),
            format!(
                "FileTools cannot {action} local path {}: {error}",
                path.display()
            ),
        )),
    }
}

#[cfg(windows)]
fn winfsp_identity_error(
    path: &Path,
    primary: &io::Error,
    fallback: FileToolsError,
) -> FileToolsError {
    FileToolsError::Io(io::Error::new(
        primary.kind(),
        format!(
            "FileTools can inspect local path {}, but Windows could not resolve its DOS canonical path ({primary}); the validated WinFsp drive fallback was unavailable ({fallback}). Ensure the WinFsp/rclone drive is mounted in the same Windows user session",
            path.display()
        ),
    ))
}

#[cfg(windows)]
struct ValidatedWindowsDrivePath {
    path: PathBuf,
    drive: u8,
    volume_serial_number: u64,
    file_index: u64,
}

#[cfg(windows)]
fn validated_windows_drive_path(path: &Path) -> Result<ValidatedWindowsDrivePath> {
    use std::path::Prefix;

    let mut components = path.components();
    let drive = match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive.to_ascii_uppercase(),
            _ => unreachable!("fallback caller validates the drive-letter prefix"),
        },
        _ => unreachable!("fallback caller validates the drive-letter prefix"),
    };
    debug_assert!(matches!(components.next(), Some(Component::RootDir)));
    reject_parent_components(path)?;

    let mut operational = PathBuf::from(format!(r"\\?\{}:", drive as char));
    operational.push(Path::new(r"\"));
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
            Component::ParentDir => unreachable!("parent components were rejected"),
            Component::Normal(name) => {
                let requested_name = name.to_os_string();
                let candidate = operational.join(name);
                let target_key = windows_file_key(&candidate).map_err(|error| {
                    local_path_error(&candidate, "resolve WinFsp path identity for", error)
                })?;
                let actual_name = windows_existing_name(&operational, &requested_name, target_key)
                    .unwrap_or(requested_name);
                operational.push(actual_name);
            }
        }
    }
    let key = windows_file_key(&operational).map_err(|error| {
        local_path_error(&operational, "resolve WinFsp path identity for", error)
    })?;
    Ok(ValidatedWindowsDrivePath {
        path: operational,
        drive,
        volume_serial_number: key.volume_serial_number,
        file_index: key.file_index,
    })
}

#[cfg(windows)]
fn validated_windows_drive_identity(path: &ValidatedWindowsDrivePath) -> PathBuf {
    let mut identity = PathBuf::from(format!(
        "filetools-winfsp-{:016X}-{}",
        path.volume_serial_number, path.drive as char
    ));
    for component in path.path.components() {
        if let Component::Normal(name) = component {
            identity.push(name);
        }
    }
    identity
}

#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowsFileKey {
    volume_serial_number: u64,
    file_index: u64,
}

#[cfg(windows)]
fn windows_file_key(path: &Path) -> io::Result<WindowsFileKey> {
    let handle = winapi_util::Handle::from_path_any(path)?;
    let information = winapi_util::file::information(&handle)?;
    Ok(WindowsFileKey {
        volume_serial_number: information.volume_serial_number(),
        file_index: information.file_index(),
    })
}

#[cfg(windows)]
fn windows_existing_name(
    parent: &Path,
    requested_name: &std::ffi::OsStr,
    target_key: WindowsFileKey,
) -> Option<std::ffi::OsString> {
    let entries = fs::read_dir(parent).ok()?;
    let mut identity_match = None;
    for entry in entries.flatten() {
        if entry.file_name() == requested_name {
            return Some(entry.file_name());
        }
        if target_key.file_index != 0
            && windows_file_key(&entry.path()).is_ok_and(|entry_key| entry_key == target_key)
        {
            identity_match = Some(entry.file_name());
        }
    }
    identity_match
}

#[cfg(windows)]
fn is_absolute_windows_drive_path(path: &Path) -> bool {
    use std::path::Prefix;

    let mut components = path.components();
    matches!(
        components.next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    ) && matches!(components.next(), Some(Component::RootDir))
}

pub fn validate_obs_bucket_name(bucket: &str) -> Result<()> {
    let bytes = bucket.as_bytes();
    if !(3..=63).contains(&bytes.len())
        || !bytes
            .first()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        || !bytes
            .last()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        || bytes.iter().any(|byte| {
            !byte.is_ascii_lowercase() && !byte.is_ascii_digit() && !matches!(*byte, b'-' | b'.')
        })
        || bucket.contains("..")
        || bucket.contains(".-")
        || bucket.contains("-.")
        || bucket.parse::<Ipv4Addr>().is_ok()
    {
        return Err(FileToolsError::BadRequest("invalid OBS bucket".into()));
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use tempfile::tempdir;

    fn forced_winfsp_root(path: &Path) -> LocalRoot {
        let resolved = canonicalize_root_result(
            path,
            Err(io::Error::from_raw_os_error(ERROR_UNRECOGNIZED_VOLUME)),
        )
        .unwrap();
        assert!(matches!(
            resolved.resolution,
            LocalPathResolution::ValidatedWindowsDrive { .. }
        ));
        LocalRoot {
            canonical: resolved.path,
            identity: resolved.identity,
            resolution: resolved.resolution,
        }
    }

    #[test]
    fn unrecognized_volume_fallback_resolves_existing_and_missing_descendants() {
        let temporary = tempdir().unwrap();
        let root_path = temporary.path().join("mounted");
        let existing = root_path.join("百年巨匠");
        fs::create_dir_all(&existing).unwrap();
        let root = forced_winfsp_root(&root_path);

        let existing_location = root.resolve_existing(&existing).unwrap();
        assert_eq!(
            existing_location.path(),
            fs::canonicalize(&existing).unwrap()
        );
        assert!(existing_location.path_identity.starts_with(&root.identity));

        let missing = existing.join("待生成").join("result.txt");
        let missing_location = root.resolve_target(&missing).unwrap();
        let mut expected_missing = fs::canonicalize(&existing).unwrap();
        expected_missing.push("待生成");
        expected_missing.push("result.txt");
        assert_eq!(missing_location.path(), expected_missing);
        assert!(missing_location.path_identity.starts_with(&root.identity));
    }

    #[test]
    fn unrecognized_volume_fallback_rejects_parent_component_escape() {
        let temporary = tempdir().unwrap();
        let root_path = temporary.path().join("mounted");
        let outside = temporary.path().join("outside");
        fs::create_dir_all(&root_path).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let root = forced_winfsp_root(&root_path);

        let error = root
            .resolve_existing(root_path.join("..").join("outside"))
            .unwrap_err();

        assert_eq!(error.code(), ErrorCode::FtLocalBoundaryConflict);
    }

    #[test]
    fn unrecognized_volume_fallback_rejects_sibling_escape() {
        let temporary = tempdir().unwrap();
        let root_path = temporary.path().join("mounted");
        let outside = temporary.path().join("outside");
        fs::create_dir_all(&root_path).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let root = forced_winfsp_root(&root_path);

        let error = root.resolve_existing(&outside).unwrap_err();

        assert_eq!(error.code(), ErrorCode::FtLocalBoundaryConflict);
    }

    #[test]
    fn unrecognized_volume_fallback_rejects_symlink_escape_when_available() {
        let temporary = tempdir().unwrap();
        let root_path = temporary.path().join("mounted");
        let outside = temporary.path().join("outside");
        let link = root_path.join("outside-link");
        fs::create_dir_all(&root_path).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();
        if std::os::windows::fs::symlink_dir(&outside, &link).is_err() {
            eprintln!("symlink creation unavailable; WinFsp escape assertion skipped");
            return;
        }
        let root = forced_winfsp_root(&root_path);

        let error = root.resolve_existing(link.join("secret.txt")).unwrap_err();

        assert_eq!(error.code(), ErrorCode::FtSymlinkEscape);
    }

    #[test]
    fn unrecognized_volume_fallback_keeps_identity_fields_out_of_serialization() {
        let temporary = tempdir().unwrap();
        let root_path = temporary.path().join("mounted");
        let target = root_path.join("百年巨匠");
        fs::create_dir_all(&target).unwrap();
        let root = forced_winfsp_root(&root_path);
        let location = root.resolve_existing(&target).unwrap();

        let root_json = serde_json::to_value(&root).unwrap();
        let location_json = serde_json::to_value(&location).unwrap();

        assert_eq!(root_json, serde_json::json!({ "canonical": root.path() }));
        assert_eq!(
            location_json,
            serde_json::json!({ "root": root.path(), "path": location.path() })
        );
    }

    #[test]
    fn unrecognized_volume_fallback_is_not_used_for_other_errors_or_unc_paths() {
        let temporary = tempdir().unwrap();
        let permission_error =
            canonicalize_root_result(temporary.path(), Err(io::Error::from_raw_os_error(5)))
                .unwrap_err();
        assert_eq!(permission_error.code(), ErrorCode::FtIoError);

        let unc_error = canonicalize_root_result(
            Path::new(r"\\server\share"),
            Err(io::Error::from_raw_os_error(ERROR_UNRECOGNIZED_VOLUME)),
        )
        .unwrap_err();
        assert_eq!(unc_error.code(), ErrorCode::FtIoError);
    }
}

// Parse-level OBS key tests are platform-independent: they exercise string
// validation and serialization only, so they run everywhere instead of inside
// the Windows-gated module above.
#[cfg(test)]
mod obs_location_parse_tests {
    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn parse_accepts_hash_in_object_key() {
        // A hash inside an object key is part of the filename.
        let location = ObsLocation::parse("s3://sample-bucket/dir/示例文档.一#(副本).pdf").unwrap();
        assert_eq!(location.bucket(), "sample-bucket");
        assert_eq!(location.key(), "dir/示例文档.一#(副本).pdf");
        assert!(!location.is_prefix());
    }

    #[test]
    fn parse_accepts_question_mark_in_object_key() {
        let location = ObsLocation::parse("s3://sample-bucket/a/b?c.txt").unwrap();
        assert_eq!(location.key(), "a/b?c.txt");
        assert!(!location.is_prefix());
    }

    #[test]
    fn parse_still_rejects_backslash_in_object_key() {
        let error = ObsLocation::parse(r"s3://sample-bucket/a/b\c.txt").unwrap_err();
        assert_eq!(error.code(), ErrorCode::FtBadRequest);
        let message = error.to_string();
        assert!(
            message.contains("backslash"),
            "error should explain the backslash rejection: {message}"
        );
    }

    #[test]
    fn display_round_trip_preserves_question_and_hash_keys() {
        for input in [
            "s3://sample-bucket/dir/示例文档.一#(副本).pdf",
            "s3://sample-bucket/a/b?c.txt",
            "s3://sample-bucket/mixed/a?b#c.txt",
            "s3://sample-bucket/d#1/",
            "s3://sample-bucket/q?1/",
        ] {
            let first = ObsLocation::parse(input).unwrap();
            let second = ObsLocation::parse(&first.normalized()).unwrap();
            assert_eq!(first, second, "round trip failed for {input}");
            let reparsed = ObsLocation::parse(&first.to_string()).unwrap();
            assert_eq!(first, reparsed, "Display round trip failed for {input}");
        }
        let prefix = ObsLocation::parse("s3://sample-bucket/d#1/").unwrap();
        assert!(prefix.is_prefix());
        assert_eq!(prefix.normalized(), "s3://sample-bucket/d#1/");
    }

    #[test]
    fn serde_round_trip_preserves_hash_object_key() {
        let location = ObsLocation::parse("s3://sample-bucket/dir/示例文档.一#(副本).pdf").unwrap();
        let json = serde_json::to_string(&location).unwrap();
        assert_eq!(json, "\"s3://sample-bucket/dir/示例文档.一#(副本).pdf\"");
        let decoded: ObsLocation = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, location);
    }
}
