use crate::{CommandDiagnostic, CommandItem, CommandProgress, CommandStreamEvent};
use std::path::{Component, Path, PathBuf};

const MAX_AWS_STREAM_LINE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsStreamDecoder {
    action: &'static str,
    source_root: String,
    source_root_alias: Option<String>,
    destination_root: Option<String>,
    destination_root_alias: Option<String>,
    local_base: Option<PathBuf>,
}

impl AwsStreamDecoder {
    pub fn new(
        action: &'static str,
        source_root: impl Into<String>,
        destination_root: Option<String>,
    ) -> Self {
        Self::with_local_base(
            action,
            source_root,
            destination_root,
            std::env::current_dir().ok(),
        )
    }

    pub fn with_local_base(
        action: &'static str,
        source_root: impl Into<String>,
        destination_root: Option<String>,
        local_base: Option<PathBuf>,
    ) -> Self {
        Self::with_local_base_and_aliases(
            action,
            source_root,
            None,
            destination_root,
            None,
            local_base,
        )
    }

    pub fn with_local_base_and_aliases(
        action: &'static str,
        source_root: impl Into<String>,
        source_root_alias: Option<String>,
        destination_root: Option<String>,
        destination_root_alias: Option<String>,
        local_base: Option<PathBuf>,
    ) -> Self {
        Self {
            action,
            source_root: source_root.into(),
            source_root_alias,
            destination_root,
            destination_root_alias,
            local_base,
        }
    }

    pub fn decode_line(&self, line: &str) -> Option<CommandStreamEvent> {
        let line = line.trim();
        if line.is_empty() || line.len() > MAX_AWS_STREAM_LINE_BYTES {
            return None;
        }
        if let Some(mut diagnostic) = parse_aws_diagnostic(line) {
            if let Some(source) = parse_aws_upload_failure_source(line) {
                let normalized =
                    match_root_identity(source, &self.source_root, self.local_base.as_deref())
                        .or_else(|| {
                            self.source_root_alias.as_deref().and_then(|root| {
                                match_root_identity(source, root, self.local_base.as_deref())
                            })
                        });
                if let Some(path) = normalized {
                    diagnostic.message = format!(
                        "upload failed: {path}{}",
                        &line["upload failed: ".len() + source.len()..]
                    );
                } else if !Path::new(source).is_absolute() {
                    // An unbound relative path must never be interpreted against the selected root.
                    diagnostic.file_failure = false;
                }
            }
            return Some(CommandStreamEvent::Diagnostic(diagnostic));
        }
        if let Some(item) = self.parse_item(line) {
            return Some(CommandStreamEvent::Item(item));
        }
        parse_aws_progress(line).map(CommandStreamEvent::Progress)
    }

    fn parse_item(&self, line: &str) -> Option<CommandItem> {
        let body = line.strip_prefix(self.action)?.strip_prefix(':')?.trim();
        if self.action == "delete" {
            return match_root_identity(body, &self.source_root, self.local_base.as_deref()).map(
                |source| CommandItem {
                    action: self.action.into(),
                    source,
                    destination: None,
                },
            );
        }
        let destination_root = self.destination_root.as_deref()?;
        let mut matched = None;
        for (index, _) in body.match_indices(" to ") {
            let source = &body[..index];
            let destination = &body[index + 4..];
            if let (Some(source), Some(destination)) = (
                match_root_identity(source, &self.source_root, self.local_base.as_deref()).or_else(
                    || {
                        self.source_root_alias.as_deref().and_then(|root| {
                            match_root_identity(source, root, self.local_base.as_deref())
                        })
                    },
                ),
                match_root_identity(destination, destination_root, self.local_base.as_deref())
                    .or_else(|| {
                        self.destination_root_alias.as_deref().and_then(|root| {
                            match_root_identity(destination, root, self.local_base.as_deref())
                        })
                    }),
            ) {
                if matched.is_some() {
                    return None;
                }
                matched = Some(CommandItem {
                    action: self.action.into(),
                    source,
                    destination: Some(destination),
                });
            }
        }
        matched
    }
}

/// Match a stream item against a planned root without accepting a sibling
/// whose name merely shares the root's textual prefix (for example `foo-bar`
/// must not match the root `foo`).  AWS S3 keys use `/`, while local Windows
/// paths can contain either separator at this boundary.
fn matches_root(value: &str, root: &str) -> bool {
    // Treat a planned root's trailing separator as syntax, not as part of
    // the boundary.  AWS S3 roots are commonly written with a trailing `/`,
    // while the CLI emits child keys without duplicating that separator.
    let normalized_root = root.trim_end_matches(['/', '\\']);
    if normalized_root.is_empty() {
        return value == root;
    }
    if value == normalized_root {
        return true;
    }
    value
        .strip_prefix(normalized_root)
        .is_some_and(|suffix| suffix.starts_with('/') || suffix.starts_with('\\'))
}

fn match_root_identity(value: &str, root: &str, local_base: Option<&Path>) -> Option<String> {
    if root.starts_with("s3://") {
        return (value.starts_with("s3://") && matches_root(value, root))
            .then(|| value.to_string());
    }
    if value.starts_with("s3://") {
        return None;
    }

    let root = normalize_absolute_local_path(Path::new(root))?;
    let value = Path::new(value);
    let candidate = if value.is_absolute() {
        normalize_absolute_local_path(value)?
    } else {
        // Reject drive-relative (`C:foo`) and root-relative (`\foo`) forms.
        // Their resolution depends on hidden process state rather than the
        // working directory inherited by the AWS CLI process.
        if value
            .components()
            .any(|component| matches!(component, Component::Prefix(_) | Component::RootDir))
        {
            return None;
        }
        normalize_absolute_local_path(&local_base?.join(value))?
    };
    local_path_is_within(&candidate, &root).then(|| candidate.to_string_lossy().into_owned())
}

fn normalize_absolute_local_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
        }
    }
    normalized.is_absolute().then_some(normalized)
}

fn local_path_is_within(candidate: &Path, root: &Path) -> bool {
    let candidate = candidate.components().collect::<Vec<_>>();
    let root = root.components().collect::<Vec<_>>();
    candidate.len() >= root.len()
        && candidate.iter().zip(root.iter()).all(|(candidate, root)| {
            candidate
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&root.as_os_str().to_string_lossy())
        })
}

const AWS_FILE_FAILURE_PREFIXES: [&str; 5] = [
    "upload failed: ",
    "download failed: ",
    "copy failed: ",
    "move failed: ",
    "delete failed: ",
];

pub fn parse_aws_diagnostic(line: &str) -> Option<CommandDiagnostic> {
    let file_failure = AWS_FILE_FAILURE_PREFIXES
        .iter()
        .any(|prefix| line.starts_with(prefix));
    let code = line
        .split_once("An error occurred (")
        .and_then(|(_, suffix)| suffix.split_once(')'))
        .map(|(code, _)| code.to_string());
    let lowercase = line.to_ascii_lowercase();
    if !file_failure
        && code.is_none()
        && !lowercase.contains("ssl validation failed")
        && !lowercase.contains("unable to locate credentials")
        && !lowercase.contains("could not connect to the endpoint")
    {
        return None;
    }
    let retryable = code.as_deref().is_some_and(|value| {
        matches!(
            value,
            "RequestTimeout" | "SlowDown" | "InternalError" | "ServiceUnavailable"
        )
    }) || lowercase.contains("could not connect to the endpoint");
    Some(CommandDiagnostic {
        code,
        message: line.to_string(),
        retryable,
        file_failure,
    })
}

/// Extract the rendered local source path from an `upload failed: <local> to
/// s3://…` line. Windows local paths cannot contain `:`, so the first
/// `" to s3://"` marker cannot occur inside the source path itself.
pub fn parse_aws_upload_failure_source(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("upload failed: ")?;
    let index = rest.find(" to s3://")?;
    Some(&rest[..index])
}

pub fn parse_aws_progress(line: &str) -> Option<CommandProgress> {
    let body = line.trim().strip_prefix("Completed ")?;
    let tokens = body.split_whitespace().collect::<Vec<_>>();
    let (completed_value, completed_unit, total_value, total_unit) =
        if let Some((completed_unit, total_value)) = tokens.get(1)?.split_once('/') {
            (
                *tokens.first()?,
                completed_unit,
                total_value,
                *tokens.get(2)?,
            )
        } else {
            let (completed_value, total_value) = tokens.first()?.split_once('/')?;
            (
                completed_value,
                *tokens.get(1)?,
                total_value,
                *tokens.get(1)?,
            )
        };
    let completed = parse_binary_bytes(completed_value, completed_unit)?;
    let total = parse_binary_bytes(total_value, total_unit)?;
    let percent_basis_points = Some(
        completed
            .saturating_mul(10_000)
            .checked_div(total)
            .unwrap_or(10_000)
            .min(10_000) as u32,
    );
    Some(CommandProgress {
        completed_items: None,
        total_items: None,
        transferred_bytes: Some(completed),
        total_bytes: Some(total),
        percent_basis_points,
    })
}

fn parse_binary_bytes(value: &str, unit: &str) -> Option<u64> {
    // AWS prefixes totals with `~` when progress is an estimate. The value is
    // still useful as provisional progress, but terminal item evidence remains
    // authoritative for persisted transferred bytes.
    let number = value
        .strip_prefix('~')
        .unwrap_or(value)
        .parse::<f64>()
        .ok()?;
    if !number.is_finite() || number.is_sign_negative() {
        return None;
    }
    let multiplier = match unit {
        "Bytes" | "B" => 1_f64,
        "KiB" => 1024_f64,
        "MiB" => 1024_f64.powi(2),
        "GiB" => 1024_f64.powi(3),
        "TiB" => 1024_f64.powi(4),
        _ => return None,
    };
    let bytes = number * multiplier;
    (bytes <= u64::MAX as f64).then_some(bytes.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_spaced_and_delimiter_like_item_paths_from_bound_roots() {
        let decoder = AwsStreamDecoder::new(
            "copy",
            "s3://sample-bucket/来源/",
            Some("s3://sample-bucket/目标/".into()),
        );
        let event = decoder
            .decode_line("copy: s3://sample-bucket/来源/a to b 文件.txt to s3://sample-bucket/目标/a to b 文件.txt")
            .unwrap();
        assert_eq!(
            event,
            CommandStreamEvent::Item(CommandItem {
                action: "copy".into(),
                source: "s3://sample-bucket/来源/a to b 文件.txt".into(),
                destination: Some("s3://sample-bucket/目标/a to b 文件.txt".into()),
            })
        );
    }

    #[test]
    fn decodes_native_move_items_with_spaces_and_cjk() {
        let decoder = AwsStreamDecoder::new(
            "move",
            "s3://sample-bucket/来源/",
            Some("s3://sample-bucket/目标/".into()),
        );
        let event = decoder
            .decode_line(
                "move: s3://sample-bucket/来源/a 文件.txt to s3://sample-bucket/目标/a 文件.txt",
            )
            .unwrap();

        assert_eq!(
            event,
            CommandStreamEvent::Item(CommandItem {
                action: "move".into(),
                source: "s3://sample-bucket/来源/a 文件.txt".into(),
                destination: Some("s3://sample-bucket/目标/a 文件.txt".into()),
            })
        );
    }

    #[test]
    fn decodes_progress_and_typed_errors() {
        let progress = parse_aws_progress("Completed 1.5 MiB/3.0 MiB (2.0 MiB/s)").unwrap();
        assert_eq!(progress.transferred_bytes, Some(1_572_864));
        assert_eq!(progress.percent_basis_points, Some(5_000));

        let approximate = parse_aws_progress("Completed 7.0 MiB/~13.0 MiB (2.0 MiB/s)").unwrap();
        assert_eq!(approximate.transferred_bytes, Some(7 * 1024 * 1024));
        assert_eq!(approximate.total_bytes, Some(13 * 1024 * 1024));
        assert_eq!(approximate.percent_basis_points, Some(5_384));

        let diagnostic = parse_aws_diagnostic(
            "An error occurred (AccessDenied) when calling the HeadObject operation: denied",
        )
        .unwrap();
        assert_eq!(diagnostic.code.as_deref(), Some("AccessDenied"));
        assert!(!diagnostic.retryable);
        assert!(!diagnostic.file_failure);
    }

    #[test]
    fn parses_per_file_failure_lines_with_embedded_error_codes() {
        for prefix in [
            "upload failed: ",
            "download failed: ",
            "copy failed: ",
            "move failed: ",
            "delete failed: ",
        ] {
            let line = format!(
                "{prefix}E:\\dir\\a册?件.psd to s3://b/k An error occurred (SlowDown) when calling the PutObject operation: Please reduce your request rate"
            );
            let diagnostic = parse_aws_diagnostic(&line).unwrap();
            assert_eq!(diagnostic.code.as_deref(), Some("SlowDown"));
            assert!(diagnostic.retryable);
            assert!(diagnostic.file_failure);
            assert_eq!(diagnostic.message, line);
        }
    }

    #[test]
    fn parses_per_file_failure_lines_without_a_provider_error_code() {
        let line =
            "upload failed: E:\\dir\\a.bin to s3://b/k [Errno 13] Permission denied: 'E:\\dir\\a.bin'";
        let diagnostic = parse_aws_diagnostic(line).unwrap();
        assert_eq!(diagnostic.code, None);
        assert!(!diagnostic.retryable);
        assert!(diagnostic.file_failure);
        assert_eq!(diagnostic.message, line);
    }

    #[test]
    fn rejects_sibling_paths_that_only_share_a_root_prefix() {
        let root = std::env::temp_dir().join("foo");
        let decoder = AwsStreamDecoder::new(
            "upload",
            root.display().to_string(),
            Some("s3://sample-bucket/target/".into()),
        );
        assert!(decoder
            .decode_line(&format!(
                "upload: {}-bar.txt to s3://sample-bucket/target/foo-bar.txt",
                root.display()
            ))
            .is_none());
        assert!(decoder
            .decode_line(&format!(
                "upload: {} to s3://sample-bucket/target/bar.txt",
                root.join("bar.txt").display()
            ))
            .is_some());
    }

    #[cfg(windows)]
    #[test]
    fn decodes_real_aws_relative_upload_paths_inside_the_bound_root() {
        let decoder = AwsStreamDecoder::with_local_base(
            "upload",
            r"D:\test\FileTools",
            Some("s3://sample-bucket/test/".into()),
            Some(PathBuf::from(r"D:\fixtures\build\app\target\release")),
        );

        let items = [
            r"upload: ..\..\..\..\..\test\FileTools\uninstall.exe to s3://sample-bucket/test/uninstall.exe",
            r"upload: ..\..\..\..\..\test\FileTools\FileTools.exe to s3://sample-bucket/test/FileTools.exe",
        ]
        .into_iter()
        .map(|line| decoder.decode_line(line).unwrap())
        .collect::<Vec<_>>();

        assert_eq!(
            items,
            vec![
                CommandStreamEvent::Item(CommandItem {
                    action: "upload".into(),
                    source: r"D:\test\FileTools\uninstall.exe".into(),
                    destination: Some("s3://sample-bucket/test/uninstall.exe".into()),
                }),
                CommandStreamEvent::Item(CommandItem {
                    action: "upload".into(),
                    source: r"D:\test\FileTools\FileTools.exe".into(),
                    destination: Some("s3://sample-bucket/test/FileTools.exe".into()),
                }),
            ]
        );
        assert!(decoder
            .decode_line(
                r"upload: ..\..\..\..\..\Windows\system32\outside.dll to s3://sample-bucket/test/outside.dll"
            )
            .is_none());
        assert!(decoder
            .decode_line(
                r"upload: D:\test\FileTools\..\outside.dll to s3://sample-bucket/test/outside.dll"
            )
            .is_none());
        assert!(decoder
            .decode_line(r"upload: D:relative.dll to s3://sample-bucket/test/relative.dll")
            .is_none());
        assert!(decoder
            .decode_line(r"upload: \relative.dll to s3://sample-bucket/test/relative.dll")
            .is_none());

        let case_variant = decoder
            .decode_line(r"upload: d:\TEST\filetools\Case.dll to s3://sample-bucket/test/Case.dll")
            .unwrap();
        assert_eq!(
            case_variant,
            CommandStreamEvent::Item(CommandItem {
                action: "upload".into(),
                source: r"d:\TEST\filetools\Case.dll".into(),
                destination: Some("s3://sample-bucket/test/Case.dll".into()),
            })
        );

        let lossy_root_decoder = AwsStreamDecoder::with_local_base_and_aliases(
            "upload",
            r"D:\test\source®",
            Some(r"D:\test\source?".into()),
            Some("s3://sample-bucket/target/".into()),
            None,
            Some(PathBuf::from(r"D:\fixtures\build\app")),
        );
        assert_eq!(
            lossy_root_decoder
                .decode_line(
                    r"upload: ..\..\..\test\source?\file.txt to s3://sample-bucket/target/file.txt"
                )
                .unwrap(),
            CommandStreamEvent::Item(CommandItem {
                action: "upload".into(),
                source: r"D:\test\source?\file.txt".into(),
                destination: Some("s3://sample-bucket/target/file.txt".into()),
            })
        );
    }
}
