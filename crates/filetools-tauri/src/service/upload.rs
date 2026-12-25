//! AWS CLI queues files during its own traversal. Run FileTools' independent
//! coverage check alongside it, without imposing either walk's order on the other.
use super::*;
use filetools_core::{CommandItem, CommandOutput, LocalCopyPipelineLimits, Statistics};
use std::sync::atomic::{AtomicBool, Ordering};

const SCAN_BATCH: usize = 128;
const EVENT_QUEUE: usize = 16;

pub(super) struct Scan<'a> {
    files: LocalFileService,
    path: &'a Path,
    destination: &'a ObsLocation,
    service: &'a AdapterService,
}

impl<'a> Scan<'a> {
    pub(super) fn prepare(service: &'a AdapterService, request: &'a TaskRequest) -> Result<Self> {
        let source = local_location(request.source.as_ref())?;
        let Some(StorageLocation::Obs {
            location: destination,
            ..
        }) = &request.destination
        else {
            return Err(FileToolsError::BadRequest("上传缺少目标目录".into()));
        };
        let root = LocalRoot::new(source.root()).map_err(aws_recursive_upload_root_error)?;
        let files = LocalFileService::new(root);
        if !files.stat(source.path())?.is_directory {
            return Err(FileToolsError::BadRequest("递归上传需要源目录".into()));
        }
        service.ensure_runtime_capacity()?;
        Ok(Self {
            files,
            path: source.path(),
            destination,
            service,
        })
    }

    // A chain of sole directory children proves containment without inspecting
    // the files below it. Stop at the first sibling, including an empty one.
    pub(super) fn sole_subtree_prefix(&self) -> Result<Option<String>> {
        let mut path = self.path.to_path_buf();
        for _ in 0..PREFLIGHT_SAMPLE_LIMIT {
            let mut children = fs::read_dir(&path)?;
            let Some(child) = children.next().transpose()? else {
                break;
            };
            if children.next().transpose()?.is_some() || !child.file_type()?.is_dir() {
                break;
            }
            match self.files.root().resolve_existing(child.path()) {
                Ok(location) => path = location.path().to_owned(),
                Err(FileToolsError::SymlinkEscape(_)) => break,
                Err(error) => return Err(error),
            }
        }
        if path == self.path {
            return Ok(None);
        }
        let relative = manifest_relative_path(
            path.strip_prefix(self.path)
                .map_err(|_| FileToolsError::LocalBoundaryConflict(path.display().to_string()))?,
        )?;
        let prefix = self.destination.key();
        Ok(Some(if prefix.is_empty() {
            format!("{relative}/")
        } else {
            format!("{prefix}/{relative}/")
        }))
    }

    fn run(&self, cancellation: &dyn Cancellation, tx: &SyncSender<Message>) -> Result<Statistics> {
        self.files.scan_files_in_segments(
            self.path,
            cancellation,
            LocalCopyPipelineLimits {
                segment_entries: SCAN_BATCH,
            },
            &mut |_, entries| {
                self.service.ensure_runtime_capacity()?;
                tx.send(Message::Files(entries.to_vec()))
                    .map_err(|_| FileToolsError::Cancelled)
            },
        )
    }
}

pub(super) struct ProjectedUpload {
    pub item: CommandItem,
    pub bytes: u64,
    pub modified_unix_millis: Option<i64>,
}

pub(super) fn is_file_failure(diagnostic: &filetools_core::CommandDiagnostic) -> bool {
    diagnostic.file_failure && diagnostic.message.starts_with("upload failed: ")
}

impl AwsSyncInventory {
    // Each key may be observed exactly once by each producer. An early CLI
    // result is already path-validated, but must match the independent scan
    // before we can finish the task or infer any silent Sync skips.
    pub(super) fn record_upload(&mut self, upload: &ProjectedUpload) -> Result<()> {
        let item = &upload.item;
        let destination = ObsLocation::parse(item.destination.as_deref().unwrap_or(""))?;
        let changed = self.begin_stream_change()?.prepare_cached(
            "INSERT INTO destination_object(object_key, bytes, modified_unix_millis, scanned, reported)
             VALUES (?1,?2,?3,0,1)
             ON CONFLICT(object_key) DO UPDATE SET reported=1
             WHERE reported=0 AND bytes=excluded.bytes
               AND modified_unix_millis=excluded.modified_unix_millis",
        )?.execute(params![
            destination.key(), u64_to_sqlite(upload.bytes, "source size")?,
            upload.modified_unix_millis.unwrap_or(0)
        ])?;
        if changed == 0 {
            return Err(FileToolsError::ObsServiceError(format!(
                "上传结果重复或源文件已变化：{}",
                item.source
            )));
        }
        if self.pending_changes >= TASK_RECORD_BATCH_LIMIT {
            self.finish_changes()?;
        }
        Ok(())
    }

    pub(super) fn verify_uploads(&mut self) -> Result<()> {
        self.finish_changes()?;
        let missing: Option<String> = self
            .connection
            .as_ref()
            .unwrap()
            .query_row(
                "SELECT object_key FROM destination_object WHERE scanned=0 LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(key) = missing {
            return Err(FileToolsError::ObsServiceError(format!(
                "上传结果未在源目录扫描中找到：{key}"
            )));
        }
        Ok(())
    }
}

pub(super) enum Event {
    Stream(CommandStreamEvent),
    Discovered { files: u64, bytes: u64 },
    Scanned(Statistics),
}

enum Message {
    Stream(CommandStreamEvent),
    Files(Vec<LocalCopyWorkItem>),
    Scanned(Result<Statistics>),
    Exited(Result<CommandOutput>),
}

struct Stop<'a> {
    task: &'a dyn Cancellation,
    stopped: AtomicBool,
}

impl Cancellation for Stop<'_> {
    fn is_cancelled(&self) -> bool {
        self.stopped.load(Ordering::Relaxed) || self.task.is_cancelled()
    }
}

struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Only the task worker writes SQLite or emits progress. Dropping the receiver
/// releases both bounded senders before the scope waits for the workers.
pub(super) fn execute(
    executor: &dyn CommandExecutor,
    plan: &CommandPlan,
    cancellation: &dyn Cancellation,
    scan: Option<Scan<'_>>,
    inventory: &mut Option<AwsSyncInventory>,
    mut observe: impl FnMut(Event, Option<&mut AwsSyncInventory>) -> Result<()>,
) -> Result<CommandOutput> {
    let Some(scan) = scan else {
        return executor.execute_with_stream_observer(
            plan,
            cancellation,
            &mut |event| observe(Event::Stream(event), None),
            &mut |_| Ok(()),
        );
    };
    let inventory = inventory.as_mut().expect("recursive upload inventory");
    cancellation.check()?;
    let stop = Stop {
        task: cancellation,
        stopped: AtomicBool::new(false),
    };
    std::thread::scope(|scope| {
        let _stop = StopOnDrop(&stop.stopped);
        let (tx, rx) = std::sync::mpsc::sync_channel(EVENT_QUEUE);
        let command_tx = tx.clone();
        let stop = &stop;
        let destination = scan.destination;
        std::thread::Builder::new().spawn_scoped(scope, move || {
            let result = executor.execute_with_stream_observer(
                plan,
                stop,
                &mut |event| {
                    command_tx
                        .send(Message::Stream(event))
                        .map_err(|_| FileToolsError::Cancelled)
                },
                &mut |_| Ok(()),
            );
            let _ = command_tx.send(Message::Exited(result));
        })?;
        std::thread::Builder::new().spawn_scoped(scope, move || {
            let _ = tx.send(Message::Scanned(scan.run(stop, &tx)));
        })?;

        let mut output = None;
        let mut file_failure = false;
        let mut systemic_failure = false;
        let mut scanned = false;
        let (mut files, mut bytes) = (0_u64, 0_u64);
        for message in rx {
            let event = match message {
                Message::Files(entries) => {
                    cancellation.check()?;
                    inventory.insert_local(destination, &entries)?;
                    files += entries.len() as u64;
                    for entry in entries {
                        bytes = bytes.saturating_add(entry.bytes);
                    }
                    Event::Discovered { files, bytes }
                }
                Message::Stream(event) => {
                    if let CommandStreamEvent::Diagnostic(diagnostic) = &event {
                        if is_file_failure(diagnostic) {
                            file_failure = true;
                        } else {
                            systemic_failure = true;
                        }
                    }
                    Event::Stream(event)
                }
                Message::Scanned(result) => {
                    scanned = true;
                    Event::Scanned(result?)
                }
                Message::Exited(result) => {
                    let result = result?;
                    // Keep scanning only when the caller can still reconcile
                    // the results, including exit 1 with per-file failures.
                    if result.cancelled
                        || result.timed_out
                        || systemic_failure
                        || !(result.exit_code == Some(0)
                            || result.exit_code == Some(1) && file_failure)
                    {
                        return Ok(result);
                    }
                    output = Some(result);
                    continue;
                }
            };
            observe(event, Some(inventory))?;
        }
        cancellation.check()?;
        if !scanned {
            return Err(FileToolsError::Internal("上传扫描线程意外退出".into()));
        }
        inventory.verify_uploads()?;
        output.ok_or_else(|| FileToolsError::Internal("上传线程意外退出".into()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_and_late_results_match_once_and_only_unreported_keys_can_be_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = TransferDataRoot::for_task(tmp.path(), Uuid::new_v4()).unwrap();
        let prefix = ObsLocation::parse("s3://bucket/archive/").unwrap();
        let file = |name: &str| LocalCopyWorkItem {
            relative_path: name.into(),
            bytes: 3,
            modified_unix_millis: Some(10),
        };
        let result = |name: &str| ProjectedUpload {
            item: CommandItem {
                action: "upload".into(),
                source: name.into(),
                destination: Some(format!("s3://bucket/archive/{name}")),
            },
            bytes: 3,
            modified_unix_millis: Some(10),
        };
        let mut inventory = AwsSyncInventory::create(&root).unwrap();
        inventory.record_upload(&result("first")).unwrap();
        assert!(inventory.record_upload(&result("first")).is_err());
        assert!(inventory.verify_uploads().is_err());
        inventory
            .insert_local(&prefix, &[file("last"), file("silent"), file("first")])
            .unwrap();
        inventory.record_upload(&result("last")).unwrap();
        assert!(inventory.record_upload(&result("last")).is_err());
        inventory.verify_uploads().unwrap();
        assert_eq!(
            inventory.pending_upload_prefix().unwrap().as_deref(),
            Some("archive/silent")
        );
        assert_eq!(
            inventory.checked_uploads_page("").unwrap(),
            vec![("archive/silent".into(), false)]
        );
        let mut changed = result("silent");
        changed.modified_unix_millis = Some(11);
        assert!(inventory.record_upload(&changed).is_err());
        let mut changed = file("early");
        changed.bytes += 1;
        inventory.record_upload(&result("early")).unwrap();
        assert!(inventory.insert_local(&prefix, &[changed]).is_err());
    }
}
