use crate::{
    execution::{
        bind_aws_cli_output_encoding, AwsS3StreamContext, CommandDiagnostic, CommandOutputProtocol,
        CommandPlan,
    },
    paths::{normalize_obs_endpoint, ObsLocation},
    FileToolsError, Result,
};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

const AWS_SYNC_COMMAND_LINE_UTF16_BUDGET: usize = 30_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwsS3AddressingStyle {
    #[default]
    Path,
    Virtual,
    Auto,
}

impl AwsS3AddressingStyle {
    pub const fn as_config_value(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Virtual => "virtual",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsTlsConfig {
    pub verify: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_bundle: Option<PathBuf>,
}

impl Default for AwsTlsConfig {
    fn default() -> Self {
        Self {
            verify: true,
            ca_bundle: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwsTransportSecurity {
    VerifiedTls,
    InsecureTls,
    PlaintextHttp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsS3Context {
    pub endpoint: String,
    pub region: String,
    #[serde(default)]
    pub addressing_style: AwsS3AddressingStyle,
    #[serde(default)]
    pub tls: AwsTlsConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

impl AwsS3Context {
    pub fn validate(&self) -> Result<AwsTransportSecurity> {
        let endpoint = normalize_obs_endpoint(&self.endpoint)?;
        if self.region.trim().is_empty()
            || self.region.len() > 128
            || self.region.chars().any(char::is_control)
        {
            return Err(FileToolsError::BadRequest(
                "AWS signing region must be non-empty and bounded".into(),
            ));
        }
        if self.profile.as_ref().is_some_and(|profile| {
            profile.trim().is_empty()
                || profile.len() > 128
                || profile.chars().any(char::is_control)
                || profile.contains(['[', ']'])
        }) {
            return Err(FileToolsError::BadRequest(
                "AWS shared profile name is invalid".into(),
            ));
        }
        let scheme = url::Url::parse(&endpoint)
            .map_err(|error| FileToolsError::BadRequest(error.to_string()))?
            .scheme()
            .to_string();
        if scheme == "http" {
            if self.tls.ca_bundle.is_some() || !self.tls.verify {
                return Err(FileToolsError::BadRequest(
                    "HTTP endpoints cannot use TLS verification options or a CA bundle".into(),
                ));
            }
            return Ok(AwsTransportSecurity::PlaintextHttp);
        }
        if let Some(path) = &self.tls.ca_bundle {
            if !path.is_absolute() || !self.tls.verify {
                return Err(FileToolsError::BadRequest(
                    "AWS CA bundle must be absolute and requires TLS verification".into(),
                ));
            }
        }
        Ok(if self.tls.verify {
            AwsTransportSecurity::VerifiedTls
        } else {
            AwsTransportSecurity::InsecureTls
        })
    }
}

#[derive(Debug, Clone)]
pub struct AwsS3CommandPlanner {
    executable: PathBuf,
    timeout: Duration,
    context: AwsS3Context,
    max_concurrent_requests: usize,
}

impl AwsS3CommandPlanner {
    pub fn new(
        executable: impl Into<PathBuf>,
        timeout: Duration,
        context: AwsS3Context,
    ) -> Result<Self> {
        if timeout.is_zero() {
            return Err(FileToolsError::BadRequest(
                "AWS CLI timeout must be positive".into(),
            ));
        }
        context.validate()?;
        Ok(Self {
            executable: executable.into(),
            timeout,
            context,
            max_concurrent_requests: 10,
        })
    }

    pub fn with_max_concurrent_requests(mut self, value: usize) -> Result<Self> {
        if !(1..=32).contains(&value) {
            return Err(FileToolsError::BadRequest(
                "AWS S3 max_concurrent_requests must be between 1 and 32".into(),
            ));
        }
        self.max_concurrent_requests = value;
        Ok(self)
    }

    pub fn context(&self) -> &AwsS3Context {
        &self.context
    }

    pub fn version(&self) -> CommandPlan {
        let mut plan = CommandPlan::new(&self.executable, self.timeout);
        bind_aws_cli_output_encoding(&mut plan);
        plan.args.push("--version".into());
        plan
    }

    pub fn head_bucket(&self, bucket: &str) -> Result<CommandPlan> {
        let bucket = bucket_location(bucket)?;
        Ok(self.s3api(["head-bucket", "--bucket", bucket.bucket()]))
    }

    pub fn list_objects_v2(
        &self,
        location: &ObsLocation,
        delimiter: Option<&str>,
        continuation_token: Option<&str>,
        max_keys: usize,
    ) -> Result<CommandPlan> {
        if max_keys == 0 || max_keys > 1_000 {
            return Err(FileToolsError::BadRequest(
                "AWS list max_keys must be between 1 and 1000".into(),
            ));
        }
        let mut args = vec![
            "list-objects-v2".into(),
            "--bucket".into(),
            location.bucket().into(),
            "--max-keys".into(),
            max_keys.to_string(),
            "--encoding-type".into(),
            "url".into(),
        ];
        if let Some(prefix) = list_prefix(location) {
            args.extend(["--prefix".into(), prefix]);
        }
        if let Some(delimiter) = delimiter {
            if delimiter.is_empty() || delimiter.chars().any(char::is_control) {
                return Err(FileToolsError::BadRequest(
                    "AWS list delimiter is invalid".into(),
                ));
            }
            args.extend(["--delimiter".into(), delimiter.into()]);
        }
        if let Some(token) = continuation_token {
            validate_bounded_value(token, "continuation token")?;
            args.extend(["--continuation-token".into(), token.into()]);
        }
        let mut plan = self.s3api(args);
        // A page may contain up to 1,000 object records. Keep JSON decoding
        // lossless at the process boundary while retaining a bounded capture
        // ceiling for oversized/untrusted keys.
        plan.output_capture_bytes = Some(16 * 1024 * 1024);
        Ok(plan)
    }

    pub fn stream_list_objects_v2(
        &self,
        location: &ObsLocation,
        matching_key_prefix: Option<&str>,
    ) -> Result<CommandPlan> {
        self.stream_listing(
            location,
            matching_key_prefix,
            "Key:Key,Size:Size,LastModified:LastModified",
        )
    }

    /// Counts and reviewed operations only need names and sizes. Avoid
    /// serializing timestamps for every object in these large scans.
    pub fn stream_scan_objects_v2(&self, location: &ObsLocation) -> Result<CommandPlan> {
        self.stream_listing(location, None, "Key:Key,Size:Size")
    }

    pub fn stream_integrity_objects_v2(&self, location: &ObsLocation) -> Result<CommandPlan> {
        self.stream_listing(location, None, "Key:Key,Size:Size,ETag:ETag")
    }

    fn stream_listing(
        &self,
        location: &ObsLocation,
        matching_key_prefix: Option<&str>,
        fields: &'static str,
    ) -> Result<CommandPlan> {
        let location_prefix = list_prefix(location);
        if let (Some(scope), Some(prefix)) = (location_prefix.as_deref(), matching_key_prefix) {
            if !prefix.starts_with(scope) {
                return Err(FileToolsError::ObsBoundaryConflict(
                    "AWS listing prefix escapes the selected directory".into(),
                ));
            }
        }
        // yaml-stream preserves page boundaries; encode the contents as a JSON scalar.
        let mut args = vec![
            "list-objects-v2".into(),
            "--bucket".into(),
            location.bucket().into(),
            "--encoding-type".into(),
            "url".into(),
            "--page-size".into(),
            "1000".into(),
            "--output".into(),
            "yaml-stream".into(),
            "--query".into(),
            format!("{{Page:to_string({{Contents:Contents[].{{{fields}}},CommonPrefixes:CommonPrefixes,IsTruncated:IsTruncated,NextContinuationToken:NextContinuationToken}}),ZPageEnd:`true`}}"),
        ];
        if let Some(prefix) = matching_key_prefix.filter(|prefix| !prefix.is_empty()) {
            // A root-level object key can start with a dash.
            args.push(format!("--prefix={prefix}"));
        } else if let Some(prefix) = location_prefix {
            args.extend(["--prefix".into(), prefix]);
        }
        let mut plan = self.s3api(args);
        plan.output_protocol = CommandOutputProtocol::AwsS3ApiListPages;
        Ok(plan)
    }

    pub fn head_object(&self, location: &ObsLocation) -> Result<CommandPlan> {
        require_object(location)?;
        Ok(self.s3api([
            "head-object",
            "--bucket",
            location.bucket(),
            "--key",
            location.key(),
        ]))
    }

    /// Fetches one inclusive byte range of an object to a local file. The
    /// object body lands in `target`; stdout only carries the small
    /// GetObject metadata JSON, so binary payload bytes never cross the
    /// UTF-8 command output channel.
    pub fn get_object_range(
        &self,
        location: &ObsLocation,
        start: u64,
        end_inclusive: u64,
        target: impl Into<PathBuf>,
    ) -> Result<CommandPlan> {
        require_object(location)?;
        if end_inclusive < start {
            return Err(FileToolsError::BadRequest(
                "AWS get-object range end must not precede its start".into(),
            ));
        }
        let target = external_windows_path(target.into());
        Ok(self.s3api([
            "get-object".into(),
            "--bucket".into(),
            location.bucket().into(),
            "--key".into(),
            location.key().into(),
            "--range".into(),
            format!("bytes={start}-{end_inclusive}"),
            target,
        ]))
    }

    pub fn upload_file(
        &self,
        source: impl Into<PathBuf>,
        target: &ObsLocation,
    ) -> Result<CommandPlan> {
        let source_path = source.into();
        let target = object_target_for_source(target, &source_path)?;
        let source = external_windows_path(source_path);
        let target = s3_uri(&target);
        Ok(self.s3(
            ["cp".into(), source.clone(), target.clone()],
            AwsS3StreamContext {
                action: "upload".into(),
                source_root: source,
                destination_root: Some(target),
            },
        ))
    }

    pub fn download_file(
        &self,
        source: &ObsLocation,
        target: impl Into<PathBuf>,
    ) -> Result<CommandPlan> {
        require_object(source)?;
        let target = target.into();
        // Transfer Center and Browser pass a validated destination directory
        // for OBS downloads. Preserve direct-file planner callers by only
        // appending the source basename when the target currently exists as a
        // directory.
        let target = if std::fs::metadata(&target).is_ok_and(|metadata| metadata.is_dir()) {
            let name = source
                .key()
                .rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .ok_or_else(|| {
                    FileToolsError::BadRequest("AWS source object has no file name".into())
                })?;
            target.join(name)
        } else {
            target
        };
        let target = external_windows_path(target);
        let source = s3_uri(source);
        Ok(self.s3(
            ["cp".into(), source.clone(), target.clone()],
            AwsS3StreamContext {
                action: "download".into(),
                source_root: source,
                destination_root: Some(target),
            },
        ))
    }

    pub fn copy_object(&self, source: &ObsLocation, target: &ObsLocation) -> Result<CommandPlan> {
        require_object(source)?;
        require_object(target)?;
        let source = s3_uri(source);
        let target = s3_uri(target);
        Ok(self.s3(
            [
                "cp".into(),
                source.clone(),
                target.clone(),
                "--copy-props".into(),
                "none".into(),
            ],
            AwsS3StreamContext {
                action: "copy".into(),
                source_root: source,
                destination_root: Some(target),
            },
        ))
    }

    pub fn delete_object(&self, target: &ObsLocation) -> Result<CommandPlan> {
        require_object(target)?;
        self.delete_listed_object(target)
    }

    pub fn delete_listed_object(&self, target: &ObsLocation) -> Result<CommandPlan> {
        let target_key = listed_object_key(target)?;
        let target = format!("s3://{}/{target_key}", target.bucket());
        Ok(self.s3(
            ["rm".into(), target.clone()],
            AwsS3StreamContext {
                action: "delete".into(),
                source_root: target,
                destination_root: None,
            },
        ))
    }

    pub fn recursive_delete(&self, target: &ObsLocation) -> Result<CommandPlan> {
        require_prefix(target)?;
        let target = format!("s3://{}/{}/", target.bucket(), target.key());
        Ok(self.s3(
            ["rm".into(), target.clone(), "--recursive".into()],
            AwsS3StreamContext {
                action: "delete".into(),
                source_root: target,
                destination_root: None,
            },
        ))
    }

    pub fn recursive_copy_local_to_obs(
        &self,
        source: impl Into<PathBuf>,
        target: &ObsLocation,
    ) -> Result<CommandPlan> {
        // A local upload may target the configured bucket root; AWS CLI's
        // recursive `cp` accepts a bucket/prefix destination and preserves
        // each source-relative key. OBS sources remain restricted to
        // non-root prefixes by the task operation contract.
        require_destination_prefix(target)?;
        let source = external_windows_path(source.into());
        let target = s3_uri(target);
        Ok(self.s3(
            [
                "cp".into(),
                source.clone(),
                target.clone(),
                "--recursive".into(),
                "--no-follow-symlinks".into(),
            ],
            AwsS3StreamContext {
                action: "upload".into(),
                source_root: source,
                destination_root: Some(target),
            },
        ))
    }

    pub fn recursive_copy_obs_to_local(
        &self,
        source: &ObsLocation,
        target: impl Into<PathBuf>,
    ) -> Result<CommandPlan> {
        require_prefix(source)?;
        let source = s3_uri(source);
        let target = external_windows_path(target.into());
        Ok(self.s3(
            [
                "cp".into(),
                source.clone(),
                target.clone(),
                "--recursive".into(),
            ],
            AwsS3StreamContext {
                action: "download".into(),
                source_root: source,
                destination_root: Some(target),
            },
        ))
    }

    pub fn sync_local_to_obs(
        &self,
        source: impl Into<PathBuf>,
        target: &ObsLocation,
    ) -> Result<CommandPlan> {
        self.sync_local_to_obs_excluding(source, target, &[])
    }

    pub fn sync_local_to_obs_excluding(
        &self,
        source: impl Into<PathBuf>,
        target: &ObsLocation,
        excluded_relative_paths: &[String],
    ) -> Result<CommandPlan> {
        require_destination_prefix(target)?;
        let source = external_windows_path(source.into());
        let target = s3_uri(target);
        let mut args = vec![
            "sync".into(),
            source.clone(),
            target.clone(),
            "--no-follow-symlinks".into(),
        ];
        for relative_path in excluded_relative_paths {
            args.extend([
                "--exclude".into(),
                aws_sync_literal_filter_pattern(relative_path)?,
            ]);
        }
        let plan = self.s3(
            args,
            AwsS3StreamContext {
                action: "upload".into(),
                source_root: source,
                destination_root: Some(target),
            },
        );
        if !excluded_relative_paths.is_empty()
            && aws_command_line_utf16_upper_bound(&plan) > AWS_SYNC_COMMAND_LINE_UTF16_BUDGET
        {
            return Err(FileToolsError::ObsServiceError(
                "AWS Sync ordering repair exceeds the safe Windows command-line budget".into(),
            ));
        }
        Ok(plan)
    }

    /// Scoped retry form of `sync_local_to_obs`: sync only the listed relative
    /// paths under the same source root and destination prefix. Used to retry
    /// individual files whose transfer failed inside a tolerated Sync run.
    pub fn sync_local_to_obs_including(
        &self,
        source: impl Into<PathBuf>,
        target: &ObsLocation,
        included_relative_paths: &[String],
    ) -> Result<CommandPlan> {
        require_destination_prefix(target)?;
        if included_relative_paths.is_empty() {
            return Err(FileToolsError::BadRequest(
                "AWS Sync scoped retry requires at least one included path".into(),
            ));
        }
        let source = external_windows_path(source.into());
        let target = s3_uri(target);
        let mut args = vec![
            "sync".into(),
            source.clone(),
            target.clone(),
            "--no-follow-symlinks".into(),
            "--exclude".into(),
            "*".into(),
        ];
        for relative_path in included_relative_paths {
            args.extend([
                "--include".into(),
                aws_sync_literal_filter_pattern(relative_path)?,
            ]);
        }
        let plan = self.s3(
            args,
            AwsS3StreamContext {
                action: "upload".into(),
                source_root: source,
                destination_root: Some(target),
            },
        );
        if aws_command_line_utf16_upper_bound(&plan) > AWS_SYNC_COMMAND_LINE_UTF16_BUDGET {
            return Err(FileToolsError::ObsServiceError(
                "AWS Sync scoped retry exceeds the safe Windows command-line budget".into(),
            ));
        }
        Ok(plan)
    }

    pub fn sync_local_to_obs_with_ordering_repair(
        &self,
        source: impl Into<PathBuf>,
        target: &ObsLocation,
        excluded_relative_paths: &[String],
        native_comparison_relative_paths: &[String],
    ) -> Result<CommandPlan> {
        require_destination_prefix(target)?;
        let source = external_windows_path(source.into());
        let target = s3_uri(target);
        let excluded_patterns = excluded_relative_paths
            .iter()
            .map(|path| aws_sync_literal_filter_pattern(path))
            .collect::<Result<Vec<_>>>()?;
        let native_comparison_patterns = native_comparison_relative_paths
            .iter()
            .map(|path| aws_sync_literal_filter_pattern(path))
            .collect::<Result<Vec<_>>>()?;

        let build_plan = |filter_args: Vec<String>| {
            let mut args = vec![
                "sync".into(),
                source.clone(),
                target.clone(),
                "--no-follow-symlinks".into(),
            ];
            args.extend(filter_args);
            self.s3(
                args,
                AwsS3StreamContext {
                    action: "upload".into(),
                    source_root: source.clone(),
                    destination_root: Some(target.clone()),
                },
            )
        };

        let excluded_filter_args = excluded_patterns
            .into_iter()
            .flat_map(|pattern| ["--exclude".into(), pattern])
            .collect();
        let excluded_plan = build_plan(excluded_filter_args);
        if aws_command_line_utf16_upper_bound(&excluded_plan) <= AWS_SYNC_COMMAND_LINE_UTF16_BUDGET
        {
            return Ok(excluded_plan);
        }

        // Exact s3api evidence can make an include-only form much smaller
        // while native Sync still owns every object that may need transfer.
        let mut included_filter_args = vec!["--exclude".into(), "*".into()];
        included_filter_args.extend(
            native_comparison_patterns
                .into_iter()
                .flat_map(|pattern| ["--include".into(), pattern]),
        );
        let included_plan = build_plan(included_filter_args);
        if aws_command_line_utf16_upper_bound(&included_plan) <= AWS_SYNC_COMMAND_LINE_UTF16_BUDGET
        {
            return Ok(included_plan);
        }

        Err(FileToolsError::ObsServiceError(
            "AWS Sync ordering repair exceeds the safe Windows command-line budget".into(),
        ))
    }

    pub fn sync_obs_to_local(
        &self,
        source: &ObsLocation,
        target: impl Into<PathBuf>,
    ) -> Result<CommandPlan> {
        require_prefix(source)?;
        let source = s3_uri(source);
        let target = external_windows_path(target.into());
        Ok(self.s3(
            ["sync".into(), source.clone(), target.clone()],
            AwsS3StreamContext {
                action: "download".into(),
                source_root: source,
                destination_root: Some(target),
            },
        ))
    }

    pub fn recursive_copy_obs_to_obs(
        &self,
        source: &ObsLocation,
        target: &ObsLocation,
    ) -> Result<CommandPlan> {
        require_prefix(source)?;
        require_destination_prefix(target)?;
        let source = s3_uri(source);
        let target = s3_uri(target);
        Ok(self.s3(
            [
                "cp".into(),
                source.clone(),
                target.clone(),
                "--recursive".into(),
                "--copy-props".into(),
                "none".into(),
            ],
            AwsS3StreamContext {
                action: "copy".into(),
                source_root: source,
                destination_root: Some(target),
            },
        ))
    }

    pub fn sync_obs_to_obs(
        &self,
        source: &ObsLocation,
        target: &ObsLocation,
    ) -> Result<CommandPlan> {
        require_prefix(source)?;
        require_destination_prefix(target)?;
        let source = s3_uri(source);
        let target = s3_uri(target);
        Ok(self.s3(
            [
                "sync".into(),
                source.clone(),
                target.clone(),
                "--copy-props".into(),
                "none".into(),
            ],
            AwsS3StreamContext {
                action: "copy".into(),
                source_root: source,
                destination_root: Some(target),
            },
        ))
    }

    pub fn recursive_move_obs_to_obs(
        &self,
        source: &ObsLocation,
        target: &ObsLocation,
    ) -> Result<CommandPlan> {
        require_prefix(source)?;
        require_destination_prefix(target)?;
        let source = s3_uri(source);
        let target = s3_uri(target);
        Ok(self.s3(
            [
                "mv".into(),
                source.clone(),
                target.clone(),
                "--recursive".into(),
                "--validate-same-s3-paths".into(),
                "--copy-props".into(),
                "none".into(),
            ],
            AwsS3StreamContext {
                action: "move".into(),
                source_root: source,
                destination_root: Some(target),
            },
        ))
    }

    fn s3api<I, S>(&self, operation_args: I) -> CommandPlan
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut plan = CommandPlan::new(&self.executable, self.timeout);
        bind_aws_cli_output_encoding(&mut plan);
        plan.args = self.global_args();
        plan.args.push("s3api".into());
        plan.args.extend(operation_args.into_iter().map(Into::into));
        plan.output_protocol = CommandOutputProtocol::AwsS3ApiJson;
        plan.aws_s3_max_concurrent_requests = Some(self.max_concurrent_requests);
        plan
    }

    fn s3<I, S>(&self, operation_args: I, stream_context: AwsS3StreamContext) -> CommandPlan
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut plan = CommandPlan::new(&self.executable, self.timeout);
        bind_aws_cli_output_encoding(&mut plan);
        if stream_context.action == "upload" {
            // OBS rejects AWS checksum trailers; the adapter enables SigV4 payload hashing.
            plan.environment.insert(
                "AWS_REQUEST_CHECKSUM_CALCULATION".into(),
                "when_required".into(),
            );
        }
        plan.args = self.global_args();
        plan.args.push("s3".into());
        plan.args.extend(operation_args.into_iter().map(Into::into));
        plan.output_protocol = CommandOutputProtocol::AwsS3(stream_context);
        plan.aws_s3_max_concurrent_requests = Some(self.max_concurrent_requests);
        plan
    }

    fn global_args(&self) -> Vec<String> {
        let mut args = vec![
            "--endpoint-url".into(),
            self.context.endpoint.clone(),
            "--region".into(),
            self.context.region.clone(),
            "--no-cli-pager".into(),
            "--color".into(),
            "off".into(),
        ];
        if let Some(profile) = self.context.profile.as_deref() {
            args.extend(["--profile".into(), profile.into()]);
        }
        match self.context.validate().expect("validated planner context") {
            AwsTransportSecurity::VerifiedTls => {
                if let Some(path) = &self.context.tls.ca_bundle {
                    args.extend(["--ca-bundle".into(), external_windows_path(path.clone())]);
                }
            }
            AwsTransportSecurity::InsecureTls => args.push("--no-verify-ssl".into()),
            AwsTransportSecurity::PlaintextHttp => {}
        }
        args
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AwsListObjectsV2Output {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub contents: Vec<AwsObject>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub common_prefixes: Vec<AwsCommonPrefix>,
    #[serde(default)]
    pub is_truncated: bool,
    pub next_continuation_token: Option<String>,
    #[serde(default)]
    pub key_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AwsObject {
    pub key: String,
    pub size: u64,
    pub e_tag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AwsCommonPrefix {
    pub prefix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AwsHeadObjectOutput {
    pub content_length: u64,
    pub e_tag: Option<String>,
    pub last_modified: Option<String>,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

pub fn decode_list_objects_v2(output: &str) -> Result<AwsListObjectsV2Output> {
    let decoded = serde_json::from_str(output).map_err(|error| {
        FileToolsError::ObsServiceError(format!("AWS ListObjectsV2 returned invalid JSON: {error}"))
    })?;
    decode_aws_list_keys(decoded)
}

pub fn decode_aws_list_page(frame: &[u8]) -> Result<AwsListObjectsV2Output> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Frame {
        page: String,
        z_page_end: bool,
    }
    let [frame]: [Frame; 1] = serde_saphyr::from_slice(frame).map_err(|_| {
        FileToolsError::ObsServiceError("AWS ListObjectsV2 returned an invalid page".into())
    })?;
    if !frame.z_page_end {
        return Err(FileToolsError::ObsServiceError(
            "AWS ListObjectsV2 returned an incomplete page".into(),
        ));
    }
    decode_list_objects_v2(&frame.page)
}

fn decode_aws_list_keys(mut decoded: AwsListObjectsV2Output) -> Result<AwsListObjectsV2Output> {
    for key in decoded
        .contents
        .iter_mut()
        .map(|object| &mut object.key)
        .chain(
            decoded
                .common_prefixes
                .iter_mut()
                .map(|prefix| &mut prefix.prefix),
        )
    {
        if key.contains('%') {
            *key = decode_aws_key(key)?;
        }
    }
    Ok(decoded)
}

pub fn decode_head_object(output: &str) -> Result<AwsHeadObjectOutput> {
    serde_json::from_str(output).map_err(|error| {
        FileToolsError::ObsServiceError(format!("AWS HeadObject returned invalid JSON: {error}"))
    })
}

pub fn ensure_aws_success(output: &crate::execution::CommandOutput) -> Result<()> {
    if output.cancelled {
        return Err(FileToolsError::Cancelled);
    }
    if output.timed_out {
        return Err(FileToolsError::Timeout("AWS CLI command".into()));
    }
    if output.exit_code == Some(0) {
        return Ok(());
    }
    let combined = format!("{}\n{}", output.stderr_tail, output.stdout_tail);
    let normalized = combined.to_ascii_lowercase();
    if normalized.contains("nosuchkey")
        || normalized.contains("nosuchbucket")
        || normalized.contains("not found")
        || normalized.contains("(404)")
    {
        return Err(FileToolsError::NotFound(
            "AWS CLI reported that the OBS resource does not exist".into(),
        ));
    }
    if normalized.contains("accessdenied")
        || normalized.contains("invalidaccesskeyid")
        || normalized.contains("signaturedoesnotmatch")
        || normalized.contains("expiredtoken")
        || normalized.contains("(401)")
        || normalized.contains("(403)")
    {
        return Err(FileToolsError::ObsAccessDenied(bounded_aws_diagnostic(
            &combined,
        )));
    }
    if normalized.contains("ssl")
        || normalized.contains("certificate verify failed")
        || normalized.contains("could not connect")
        || normalized.contains("endpointconnectionerror")
        || normalized.contains("requesttimetooskewed")
        || normalized.contains("requestexpired")
        || normalized.contains("throttl")
        || normalized.contains("(429)")
        || (500..=599).any(|status| normalized.contains(&format!("({status})")))
    {
        return Err(FileToolsError::ObsServiceError(bounded_aws_diagnostic(
            &combined,
        )));
    }
    Err(FileToolsError::ObsServiceError(format!(
        "AWS CLI exited with {:?}: {}",
        output.exit_code,
        bounded_aws_diagnostic(&combined)
    )))
}

pub fn aws_diagnostic_error(diagnostic: &CommandDiagnostic) -> FileToolsError {
    let message = bounded_aws_diagnostic(&diagnostic.message);
    match diagnostic.code.as_deref() {
        Some("AccessDenied" | "InvalidAccessKeyId" | "SignatureDoesNotMatch" | "ExpiredToken") => {
            FileToolsError::ObsAccessDenied(message)
        }
        Some("NoSuchKey" | "NoSuchBucket" | "NotFound") => FileToolsError::NotFound(message),
        _ => FileToolsError::ObsServiceError(message),
    }
}

pub fn aws_list_to_browse_result(
    profile_id: uuid::Uuid,
    requested: &ObsLocation,
    output: AwsListObjectsV2Output,
    current_level: bool,
) -> Result<crate::obs::ObsBrowseResult> {
    let mut entries = std::collections::BTreeMap::new();
    for prefix in output.common_prefixes {
        let location =
            ObsLocation::parse(&format!("s3://{}/{}", requested.bucket(), prefix.prefix))?;
        if is_requested_directory_marker(requested, &location) {
            continue;
        }
        insert_aws_browse_entry(
            &mut entries,
            requested,
            location,
            crate::obs::ObsEntryKind::Directory,
            None,
        )?;
    }
    for object in output.contents {
        let location = ObsLocation::parse(&format!("s3://{}/{}", requested.bucket(), object.key))?;
        if is_requested_directory_marker(requested, &location) {
            continue;
        }
        if current_level {
            if let Some(directory) = immediate_child_directory(requested, &location)? {
                insert_aws_browse_entry(
                    &mut entries,
                    requested,
                    directory,
                    crate::obs::ObsEntryKind::Directory,
                    None,
                )?;
                continue;
            }
        }
        let kind = if location.is_prefix() {
            crate::obs::ObsEntryKind::Directory
        } else {
            crate::obs::ObsEntryKind::Object
        };
        insert_aws_browse_entry(&mut entries, requested, location, kind, Some(object.size))?;
    }
    let mut entries = entries.into_values().collect::<Vec<_>>();
    entries.sort_by_cached_key(|entry| (aws_entry_rank(entry.kind), entry.name.to_lowercase()));
    Ok(crate::obs::ObsBrowseResult {
        profile_id,
        location: Some(requested.normalized()),
        entries,
        next_marker: output.next_continuation_token,
    })
}

fn is_requested_directory_marker(requested: &ObsLocation, location: &ObsLocation) -> bool {
    location.is_prefix()
        && requested.bucket() == location.bucket()
        && requested.key() == location.key()
}

fn immediate_child_directory(
    requested: &ObsLocation,
    location: &ObsLocation,
) -> Result<Option<ObsLocation>> {
    if !requested.contains(location) {
        return Err(FileToolsError::ObsBoundaryConflict(format!(
            "{} escapes {}",
            location, requested
        )));
    }
    let relative = if requested.key().is_empty() {
        location.key()
    } else {
        location
            .key()
            .strip_prefix(requested.key())
            .and_then(|suffix| suffix.strip_prefix('/'))
            .ok_or_else(|| {
                FileToolsError::ObsBoundaryConflict(format!(
                    "{} is not a descendant of list prefix {}",
                    location, requested
                ))
            })?
    };
    let Some((first_segment, _)) = relative.split_once('/') else {
        return Ok(None);
    };
    let key = if requested.key().is_empty() {
        first_segment.to_string()
    } else {
        format!("{}/{}", requested.key(), first_segment)
    };
    Ok(Some(ObsLocation::parse(&format!(
        "s3://{}/{key}/",
        requested.bucket()
    ))?))
}

fn insert_aws_browse_entry(
    entries: &mut std::collections::BTreeMap<String, crate::obs::ObsEntry>,
    requested: &ObsLocation,
    location: ObsLocation,
    kind: crate::obs::ObsEntryKind,
    bytes: Option<u64>,
) -> Result<()> {
    if !requested.contains(&location) {
        return Err(FileToolsError::ObsBoundaryConflict(format!(
            "{} escapes {}",
            location, requested
        )));
    }
    let rendered = location.normalized();
    if kind == crate::obs::ObsEntryKind::Object
        && entries
            .get(&rendered)
            .is_some_and(|previous| previous.bytes != bytes)
    {
        return Err(FileToolsError::ObsServiceError(
            "AWS returned inconsistent sizes for a duplicate object".into(),
        ));
    }
    let name = location
        .key()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(location.bucket())
        .to_string();
    entries.insert(
        rendered.clone(),
        crate::obs::ObsEntry {
            cleanup_candidate: crate::obs::is_obs_cleanup_candidate(kind, &name),
            name,
            location: rendered,
            kind,
            bytes: (kind == crate::obs::ObsEntryKind::Object)
                .then_some(bytes)
                .flatten(),
        },
    );
    Ok(())
}

fn decode_aws_key(value: &str) -> Result<String> {
    percent_decode_str(value)
        .decode_utf8()
        .map(|value| value.into_owned())
        .map_err(|_| {
            FileToolsError::ObsServiceError("AWS returned an invalid UTF-8 object key".into())
        })
}

fn strip_aws_progress_lines(value: &str) -> String {
    value
        .split(['\r', '\n'])
        .filter(|line| crate::aws_stream::parse_aws_progress(line).is_none())
        .collect::<Vec<_>>()
        .join("\n")
}

fn bounded_aws_diagnostic(value: &str) -> String {
    let compact = strip_aws_progress_lines(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut characters = compact.chars();
    let result = characters.by_ref().take(2_048).collect::<String>();
    if characters.next().is_some() {
        format!("{result}...")
    } else if result.is_empty() {
        "AWS CLI command failed without diagnostic output".into()
    } else {
        result
    }
}

const fn aws_entry_rank(kind: crate::obs::ObsEntryKind) -> u8 {
    match kind {
        crate::obs::ObsEntryKind::Bucket => 0,
        crate::obs::ObsEntryKind::Directory => 1,
        crate::obs::ObsEntryKind::Object => 2,
    }
}

fn bucket_location(bucket: &str) -> Result<ObsLocation> {
    ObsLocation::parse(&format!("s3://{bucket}/"))
}

fn list_prefix(location: &ObsLocation) -> Option<String> {
    if location.key().is_empty() {
        None
    } else if location.is_prefix() {
        Some(format!("{}/", location.key()))
    } else {
        Some(location.key().to_string())
    }
}

fn require_object(location: &ObsLocation) -> Result<()> {
    if location.is_prefix() {
        return Err(FileToolsError::ObsBoundaryConflict(format!(
            "{} must be an exact OBS object",
            location
        )));
    }
    Ok(())
}

fn listed_object_key(location: &ObsLocation) -> Result<String> {
    if location.key().is_empty() {
        return Err(FileToolsError::ObsBoundaryConflict(
            "AWS listed object cannot be a bucket root".into(),
        ));
    }
    let mut key = location.key().to_string();
    if location.is_prefix() {
        key.push('/');
    }
    Ok(key)
}

fn require_prefix(location: &ObsLocation) -> Result<()> {
    if !location.is_prefix() || location.key().is_empty() {
        return Err(FileToolsError::ObsBoundaryConflict(format!(
            "{} must be a non-root OBS prefix",
            location
        )));
    }
    Ok(())
}

fn require_destination_prefix(location: &ObsLocation) -> Result<()> {
    if !location.is_prefix() {
        return Err(FileToolsError::ObsBoundaryConflict(format!(
            "{} must be an OBS prefix",
            location
        )));
    }
    Ok(())
}

fn object_target_for_source(target: &ObsLocation, source: &std::path::Path) -> Result<ObsLocation> {
    if !target.is_prefix() {
        require_object(target)?;
        return Ok(target.clone());
    }
    let name = source
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            FileToolsError::BadRequest("AWS local source has no file name for object upload".into())
        })?;
    let key = if target.key().is_empty() {
        name.to_string()
    } else {
        format!("{}/{}", target.key(), name)
    };
    ObsLocation::parse(&format!("s3://{}/{}", target.bucket(), key))
}

fn validate_bounded_value(value: &str, name: &str) -> Result<()> {
    if value.is_empty() || value.len() > 16 * 1024 || value.chars().any(char::is_control) {
        return Err(FileToolsError::BadRequest(format!(
            "AWS {name} is empty, oversized, or contains control characters"
        )));
    }
    Ok(())
}

fn aws_sync_literal_filter_pattern(relative_path: &str) -> Result<String> {
    validate_bounded_value(relative_path, "Sync exclude path")?;
    if relative_path.starts_with('/')
        || relative_path.contains('\\')
        || relative_path
            .split('/')
            .any(|segment| segment.is_empty() || matches!(segment, "." | ".."))
    {
        return Err(FileToolsError::BadRequest(
            "AWS Sync exclude path must be a normalized relative path".into(),
        ));
    }
    let mut pattern = String::with_capacity(relative_path.len());
    for character in relative_path.chars() {
        match character {
            '*' => pattern.push_str("[*]"),
            '?' => pattern.push_str("[?]"),
            '[' => pattern.push_str("[[]"),
            _ => pattern.push(character),
        }
    }
    Ok(pattern)
}

fn aws_command_line_utf16_upper_bound(plan: &CommandPlan) -> usize {
    let program = plan.program.to_string_lossy();
    let initial = program
        .encode_utf16()
        .count()
        .saturating_mul(2)
        .saturating_add(3);
    plan.args
        .iter()
        .map(String::as_str)
        .map(|argument| {
            argument
                .encode_utf16()
                .count()
                .saturating_mul(2)
                .saturating_add(3)
        })
        .fold(initial, usize::saturating_add)
}

fn s3_uri(location: &ObsLocation) -> String {
    format!("s3://{}/{}", location.bucket(), location.key())
}

fn external_windows_path(path: PathBuf) -> String {
    let value = path.to_string_lossy();
    if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = value.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        value.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(endpoint: &str) -> AwsS3Context {
        AwsS3Context {
            endpoint: endpoint.into(),
            region: "us-east-1".into(),
            addressing_style: AwsS3AddressingStyle::Path,
            tls: AwsTlsConfig::default(),
            profile: Some("obs".into()),
        }
    }

    #[test]
    fn http_is_explicit_plaintext_and_emits_no_tls_arguments() {
        let planner = AwsS3CommandPlanner::new(
            "aws.exe",
            Duration::from_secs(30),
            context("http://obs.example.com"),
        )
        .unwrap();
        assert_eq!(
            planner.context().validate().unwrap(),
            AwsTransportSecurity::PlaintextHttp
        );
        let plan = planner.head_bucket("sample-bucket").unwrap();
        assert!(!plan.args.contains(&"--no-verify-ssl".into()));
        assert!(!plan.args.contains(&"--ca-bundle".into()));
    }

    #[test]
    fn https_supports_verified_ca_or_explicit_insecure_mode() {
        let mut verified = context("https://obs.example.com");
        verified.tls.ca_bundle = Some(std::env::temp_dir().join("obs-ca.pem"));
        let planner =
            AwsS3CommandPlanner::new("aws.exe", Duration::from_secs(30), verified).unwrap();
        assert!(planner
            .head_bucket("sample-bucket")
            .unwrap()
            .args
            .contains(&"--ca-bundle".into()));

        let mut insecure = context("https://obs.example.com");
        insecure.tls.verify = false;
        let planner =
            AwsS3CommandPlanner::new("aws.exe", Duration::from_secs(30), insecure).unwrap();
        assert!(planner
            .head_bucket("sample-bucket")
            .unwrap()
            .args
            .contains(&"--no-verify-ssl".into()));
    }

    #[test]
    fn exact_copy_preserves_spaces_and_chinese_as_whole_arguments() {
        let planner = AwsS3CommandPlanner::new(
            r"D:\Program Files\Amazon\AWSCLIV2\aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let source = ObsLocation::parse("s3://sample-bucket/来源 目录/a to b.txt").unwrap();
        let target = ObsLocation::parse("s3://sample-bucket/目标 目录/a to b.txt").unwrap();
        let plan = planner.copy_object(&source, &target).unwrap();
        let cp = plan.args.iter().position(|value| value == "cp").unwrap();
        assert_eq!(
            &plan.args[cp..cp + 5],
            [
                "cp".to_string(),
                "s3://sample-bucket/来源 目录/a to b.txt".to_string(),
                "s3://sample-bucket/目标 目录/a to b.txt".to_string(),
                "--copy-props".to_string(),
                "none".to_string(),
            ]
        );
        assert!(matches!(
            plan.output_protocol,
            CommandOutputProtocol::AwsS3(_)
        ));
        assert!(plan.args.iter().all(|argument| !argument.contains('"')));
    }

    #[test]
    fn exact_copy_rejects_prefixes_and_high_level_delete_preserves_trailing_slash() {
        let planner = AwsS3CommandPlanner::new(
            "aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let source = ObsLocation::parse("s3://sample-bucket/source/空 目录/").unwrap();
        let target = ObsLocation::parse("s3://sample-bucket/archive/空 目录/").unwrap();

        let delete = planner.delete_listed_object(&source).unwrap();
        assert!(delete.args.ends_with(&[
            "s3".into(),
            "rm".into(),
            "s3://sample-bucket/source/空 目录/".into(),
        ]));
        assert!(matches!(
            delete.output_protocol,
            CommandOutputProtocol::AwsS3(AwsS3StreamContext { ref action, .. }) if action == "delete"
        ));
        let recursive_delete = planner.recursive_delete(&source).unwrap();
        assert!(recursive_delete.args.ends_with(&[
            "s3".into(),
            "rm".into(),
            "s3://sample-bucket/source/空 目录/".into(),
            "--recursive".into(),
        ]));
        assert!(planner.copy_object(&source, &target).is_err());
        assert!(planner.delete_object(&source).is_err());
    }

    #[test]
    fn recursive_local_upload_accepts_bucket_root_destination() {
        let planner = AwsS3CommandPlanner::new(
            "aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let target = ObsLocation::parse("s3://sample-bucket/").unwrap();
        let plan = planner
            .recursive_copy_local_to_obs(r"D:\Data Folder", &target)
            .unwrap();
        let cp = plan.args.iter().position(|value| value == "cp").unwrap();
        assert_eq!(
            &plan.args[cp..],
            [
                "cp".to_string(),
                r"D:\Data Folder".to_string(),
                "s3://sample-bucket/".to_string(),
                "--recursive".to_string(),
                "--no-follow-symlinks".to_string(),
            ]
        );
    }

    #[test]
    fn local_sync_excludes_preserve_literal_relative_paths_as_argv() {
        let planner = AwsS3CommandPlanner::new(
            r"D:\Program Files\Amazon\AWSCLIV2\aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let target = ObsLocation::parse("s3://sample-bucket/目标 目录/").unwrap();
        let plan = planner
            .sync_local_to_obs_excluding(
                r"D:\Data Folder",
                &target,
                &["规则 目录/a [draft]*?.txt".into()],
            )
            .unwrap();

        assert!(plan.args.windows(2).any(|arguments| {
            arguments
                == [
                    "--exclude".to_string(),
                    "规则 目录/a [[]draft][*][?].txt".to_string(),
                ]
        }));
        assert!(plan.args.iter().all(|argument| !argument.contains('"')));
    }

    #[test]
    fn local_sync_excludes_reject_unsafe_paths_and_command_line_overflow() {
        let planner = AwsS3CommandPlanner::new(
            "aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let target = ObsLocation::parse("s3://sample-bucket/target/").unwrap();

        assert!(planner
            .sync_local_to_obs_excluding(r"D:\Data", &target, &["../outside.txt".to_string()],)
            .is_err());

        let excludes = (0..200)
            .map(|index| format!("nested/{index:03}-{}.txt", "x".repeat(80)))
            .collect::<Vec<_>>();
        let error = planner
            .sync_local_to_obs_excluding(r"D:\Data", &target, &excludes)
            .unwrap_err();
        assert!(error.to_string().contains("command-line budget"));
    }

    #[test]
    fn local_sync_ordering_repair_inverts_oversized_excludes() {
        let planner = AwsS3CommandPlanner::new(
            "aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let target = ObsLocation::parse("s3://sample-bucket/target/").unwrap();
        let excludes = (0..200)
            .map(|index| format!("nested/{index:03}-{}.txt", "x".repeat(80)))
            .collect::<Vec<_>>();

        let plan = planner
            .sync_local_to_obs_with_ordering_repair(r"D:\Data", &target, &excludes, &[])
            .unwrap();
        let filters = plan
            .args
            .windows(2)
            .filter(|arguments| arguments[0] == "--exclude" || arguments[0] == "--include")
            .map(|arguments| arguments.to_vec())
            .collect::<Vec<_>>();

        assert_eq!(
            filters,
            vec![vec!["--exclude".to_string(), "*".to_string()]]
        );
    }

    #[test]
    fn local_sync_ordering_repair_rejects_two_oversized_filter_forms() {
        let planner = AwsS3CommandPlanner::new(
            "aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let target = ObsLocation::parse("s3://sample-bucket/target/").unwrap();
        let filters = (0..200)
            .map(|index| format!("nested/{index:03}-{}.txt", "x".repeat(80)))
            .collect::<Vec<_>>();

        let error = planner
            .sync_local_to_obs_with_ordering_repair(r"D:\Data", &target, &filters, &filters)
            .unwrap_err();

        assert!(error.to_string().contains("command-line budget"));
    }

    #[test]
    fn exact_high_level_upload_preserves_spaces_without_checksum_trailers() {
        let planner = AwsS3CommandPlanner::new(
            "aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let target = ObsLocation::parse("s3://sample-bucket/target folder/带 空格.txt").unwrap();
        let plan = planner
            .upload_file(r"D:\Data Folder\带 空格.txt", &target)
            .unwrap();
        let cp = plan.args.iter().position(|value| value == "cp").unwrap();
        assert_eq!(
            &plan.args[cp..],
            [
                "cp".to_string(),
                r"D:\Data Folder\带 空格.txt".to_string(),
                "s3://sample-bucket/target folder/带 空格.txt".to_string(),
            ]
        );
        assert!(matches!(
            plan.output_protocol,
            CommandOutputProtocol::AwsS3(_)
        ));
    }

    #[test]
    fn every_upload_plan_disables_optional_checksums_without_changing_other_operations() {
        let planner = AwsS3CommandPlanner::new(
            "aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let source = ObsLocation::parse("s3://sample-bucket/source/").unwrap();
        let target = ObsLocation::parse("s3://sample-bucket/target/").unwrap();
        let upload_cp = planner
            .recursive_copy_local_to_obs(r"D:\Data", &target)
            .unwrap();
        let download_cp = planner
            .recursive_copy_obs_to_local(&source, r"D:\Download")
            .unwrap();
        let exact_upload = planner
            .upload_file(std::env::temp_dir().join("file.bin"), &target)
            .unwrap();
        let exact_download = planner
            .download_file(
                &ObsLocation::parse("s3://sample-bucket/source/file.bin").unwrap(),
                r"D:\Download\file.bin",
            )
            .unwrap();
        let upload_sync = planner.sync_local_to_obs(r"D:\Data", &target).unwrap();
        let excluded_sync = planner
            .sync_local_to_obs_excluding(r"D:\Data", &target, &["skip.txt".into()])
            .unwrap();
        let retry_sync = planner
            .sync_local_to_obs_including(r"D:\Data", &target, &["retry.txt".into()])
            .unwrap();
        let repaired_sync = planner
            .sync_local_to_obs_with_ordering_repair(
                r"D:\Data",
                &target,
                &["skip.txt".into()],
                &["retry.txt".into()],
            )
            .unwrap();
        let download_sync = planner.sync_obs_to_local(&source, r"D:\Download").unwrap();
        let server_copy = planner
            .copy_object(
                &ObsLocation::parse("s3://sample-bucket/source/file.bin").unwrap(),
                &ObsLocation::parse("s3://sample-bucket/target/file.bin").unwrap(),
            )
            .unwrap();
        for plan in [
            &upload_cp,
            &upload_sync,
            &excluded_sync,
            &retry_sync,
            &repaired_sync,
        ] {
            assert!(plan.args.iter().any(|arg| arg == "--no-follow-symlinks"));
        }
        for plan in [
            &upload_cp,
            &exact_upload,
            &upload_sync,
            &excluded_sync,
            &retry_sync,
            &repaired_sync,
        ] {
            assert!(!plan.args.contains(&"--checksum-algorithm".into()));
            assert_eq!(
                plan.environment
                    .get("AWS_REQUEST_CHECKSUM_CALCULATION")
                    .map(String::as_str),
                Some("when_required")
            );
        }
        let head = planner.head_bucket("sample-bucket").unwrap();
        for plan in [
            &download_cp,
            &exact_download,
            &download_sync,
            &server_copy,
            &head,
        ] {
            assert!(!plan.args.contains(&"--checksum-algorithm".into()));
            assert!(!plan
                .environment
                .contains_key("AWS_REQUEST_CHECKSUM_CALCULATION"));
        }
        assert!(server_copy
            .args
            .windows(2)
            .any(|window| { window == ["--copy-props".to_string(), "none".to_string()] }));
        for plan in [
            &upload_cp,
            &download_cp,
            &exact_upload,
            &exact_download,
            &upload_sync,
            &download_sync,
        ] {
            assert!(!plan.args.contains(&"--copy-props".into()));
        }
    }

    #[test]
    fn exact_local_upload_to_prefix_uses_source_file_name() {
        let planner = AwsS3CommandPlanner::new(
            "aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let target = ObsLocation::parse("s3://sample-bucket/归档/").unwrap();
        let plan = planner
            .upload_file(
                std::env::temp_dir().join("Data Folder").join("带 空格.txt"),
                &target,
            )
            .unwrap();
        assert!(plan
            .args
            .contains(&"s3://sample-bucket/归档/带 空格.txt".to_string()));
    }

    #[test]
    fn object_download_to_existing_directory_uses_source_file_name() {
        let planner = AwsS3CommandPlanner::new(
            "aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let source = ObsLocation::parse("s3://sample-bucket/归档/带 空格.txt").unwrap();
        let plan = planner.download_file(&source, temporary.path()).unwrap();
        let cp = plan.args.iter().position(|value| value == "cp").unwrap();
        assert_eq!(plan.args[cp + 1], "s3://sample-bucket/归档/带 空格.txt");
        assert_eq!(
            plan.args[cp + 2],
            temporary
                .path()
                .join("带 空格.txt")
                .to_string_lossy()
                .into_owned()
        );
    }

    #[test]
    fn list_json_decodes_objects_prefixes_and_pagination() {
        let value = decode_list_objects_v2(
            r#"{"Contents":[{"Key":"目录/a.txt","Size":12,"ETag":"etag"}],"CommonPrefixes":[{"Prefix":"目录/sub/"}],"IsTruncated":true,"NextContinuationToken":"next","KeyCount":1}"#,
        )
        .unwrap();
        assert_eq!(value.contents[0].size, 12);
        assert_eq!(value.common_prefixes[0].prefix, "目录/sub/");
        assert_eq!(value.next_continuation_token.as_deref(), Some("next"));
    }

    #[test]
    fn reviewed_scan_does_not_collapse_conflicting_sizes_in_one_page() {
        let page = decode_list_objects_v2(
            r#"{"Contents":[{"Key":"dir/file.txt","Size":1},{"Key":"dir/%66ile.txt","Size":2}]}"#,
        )
        .unwrap();
        let prefix = ObsLocation::parse("s3://bucket/dir/").unwrap();
        assert!(matches!(
            aws_list_to_browse_result(uuid::Uuid::nil(), &prefix, page, false),
            Err(FileToolsError::ObsServiceError(_))
        ));
    }

    #[test]
    fn list_prefix_preserves_directory_boundary_and_aws_processes_force_utf8() {
        let planner = AwsS3CommandPlanner::new(
            "aws.exe",
            Duration::from_secs(30),
            context("https://obs.example.com"),
        )
        .unwrap();
        let requested = ObsLocation::parse("s3://sample-bucket/test/").unwrap();
        let plan = planner
            .list_objects_v2(&requested, Some("/"), None, 1_000)
            .unwrap();
        assert!(plan
            .args
            .windows(2)
            .any(|window| window == ["--prefix".to_string(), "test/".to_string()]));
        for plan in [
            planner.version(),
            planner.head_bucket("sample-bucket").unwrap(),
            plan,
        ] {
            assert_eq!(
                plan.environment
                    .get("AWS_CLI_OUTPUT_ENCODING")
                    .map(String::as_str),
                Some("UTF-8")
            );
        }
    }

    #[test]
    fn access_denied_preserves_the_provider_operation_and_detail() {
        let output = crate::execution::CommandOutput {
            exit_code: Some(1),
            stdout_tail: String::new(),
            stderr_tail: "An error occurred (AccessDenied) when calling the GetObjectTagging operation: Access Denied".into(),
            timed_out: false,
            cancelled: false,
        };

        let error = ensure_aws_success(&output).unwrap_err();
        assert_eq!(error.code(), crate::ErrorCode::FtObsAccessDenied);
        assert!(error.to_string().contains("GetObjectTagging operation"));
        assert!(error.to_string().contains("Access Denied"));
    }

    #[test]
    fn exit_one_surfaces_the_per_file_failure_without_progress_noise() {
        let stdout_tail =
            vec!["Completed 15.9 GiB/16.1 GiB (9.6 MiB/s) with 84 file(s) remaining"; 400]
                .join("\r");
        let stderr_tail = "upload failed: E:\\dir\\a册?件.psd to s3://b/k An error occurred (SlowDown) when calling the PutObject operation: Please reduce your request rate";
        let output = crate::execution::CommandOutput {
            exit_code: Some(1),
            stdout_tail,
            stderr_tail: stderr_tail.into(),
            timed_out: false,
            cancelled: false,
        };

        let error = ensure_aws_success(&output).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("upload failed: E:\\dir\\a册?件.psd"));
        assert!(message.contains("An error occurred (SlowDown)"));
        assert!(!message.contains("Completed"));
        assert!(!message.contains("file(s) remaining"));
        let bound = "OBS service error: AWS CLI exited with Some(1): ".len() + 2_048 + 3;
        assert!(message.chars().count() <= bound);
    }

    #[test]
    fn exit_one_without_diagnostics_keeps_the_generic_exit_code_error() {
        let output = crate::execution::CommandOutput {
            exit_code: Some(1),
            stdout_tail: String::new(),
            stderr_tail: String::new(),
            timed_out: false,
            cancelled: false,
        };

        let error = ensure_aws_success(&output).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("AWS CLI exited with Some(1)"));
        assert!(message.contains("AWS CLI command failed without diagnostic output"));
    }

    #[test]
    fn current_level_projects_ignored_delimiter_and_filters_requested_marker() {
        let requested = ObsLocation::parse("s3://sample-bucket/test/").unwrap();
        let output = decode_list_objects_v2(
            r#"{"Contents":[{"Key":"test/","Size":0},{"Key":"test/direct.txt","Size":1},{"Key":"test/folder/a.txt","Size":2},{"Key":"test/folder/deep/b.txt","Size":3},{"Key":"test/empty/","Size":0}],"CommonPrefixes":null,"IsTruncated":true,"NextContinuationToken":"next-page","KeyCount":5}"#,
        )
        .unwrap();
        let result =
            aws_list_to_browse_result(uuid::Uuid::nil(), &requested, output, true).unwrap();
        assert_eq!(result.next_marker.as_deref(), Some("next-page"));
        assert_eq!(
            result
                .entries
                .iter()
                .map(|entry| (entry.location.as_str(), entry.kind, entry.bytes))
                .collect::<Vec<_>>(),
            vec![
                (
                    "s3://sample-bucket/test/empty/",
                    crate::obs::ObsEntryKind::Directory,
                    None
                ),
                (
                    "s3://sample-bucket/test/folder/",
                    crate::obs::ObsEntryKind::Directory,
                    None
                ),
                (
                    "s3://sample-bucket/test/direct.txt",
                    crate::obs::ObsEntryKind::Object,
                    Some(1)
                ),
            ]
        );
        assert!(result
            .entries
            .iter()
            .all(|entry| entry.location != requested.normalized()));
    }

    #[test]
    fn recursive_projection_keeps_descendants_when_current_level_is_disabled() {
        let requested = ObsLocation::parse("s3://sample-bucket/test/").unwrap();
        let output = decode_list_objects_v2(
            r#"{"Contents":[{"Key":"test/","Size":0},{"Key":"test/folder/a.txt","Size":2}],"CommonPrefixes":null,"IsTruncated":false,"KeyCount":2}"#,
        )
        .unwrap();
        let result =
            aws_list_to_browse_result(uuid::Uuid::nil(), &requested, output, false).unwrap();
        assert_eq!(result.entries.len(), 1);
        assert_eq!(
            result.entries[0].location,
            "s3://sample-bucket/test/folder/a.txt"
        );
        assert_eq!(result.entries[0].kind, crate::obs::ObsEntryKind::Object);
    }

    #[test]
    fn current_level_deduplicates_partial_common_prefixes_and_nested_contents() {
        let requested = ObsLocation::parse("s3://sample-bucket/test/").unwrap();
        let output = decode_list_objects_v2(
            r#"{"Contents":[{"Key":"test/folder/deep.txt","Size":2},{"Key":"test/direct.txt","Size":1}],"CommonPrefixes":[{"Prefix":"test/folder/"},{"Prefix":"test/server/"}],"IsTruncated":false,"KeyCount":4}"#,
        )
        .unwrap();
        let result =
            aws_list_to_browse_result(uuid::Uuid::nil(), &requested, output, true).unwrap();
        assert_eq!(
            result
                .entries
                .iter()
                .map(|entry| entry.location.as_str())
                .collect::<Vec<_>>(),
            vec![
                "s3://sample-bucket/test/folder/",
                "s3://sample-bucket/test/server/",
                "s3://sample-bucket/test/direct.txt",
            ]
        );
    }
}
