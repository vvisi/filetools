use filetools_core::{
    validate_operation, CancellationFlag, ErrorCode, LocalCopyPipelineSink, LocalCopyRecord,
    LocalCopyStatus, LocalCopyWorkItem, LocalFileService, LocalRoot, NeverCancelled, OperationKind,
    OperationPolicy, Statistics, StorageLocation,
};
use parking_lot::Mutex;
use std::fs;
use tempfile::tempdir;

#[derive(Default)]
struct RecordingPipelineSink {
    calls: Mutex<Vec<(String, u64, usize)>>,
    committed: Mutex<Vec<(Vec<LocalCopyRecord>, Statistics)>>,
}

impl LocalCopyPipelineSink for RecordingPipelineSink {
    fn seal_work_segment(
        &self,
        segment_sequence: u64,
        entries: &[LocalCopyWorkItem],
    ) -> filetools_core::Result<()> {
        self.calls
            .lock()
            .push(("work".into(), segment_sequence, entries.len()));
        Ok(())
    }

    fn commit_result_segment(
        &self,
        segment_sequence: u64,
        records: &[LocalCopyRecord],
        aggregate_delta: &Statistics,
    ) -> filetools_core::Result<()> {
        self.calls
            .lock()
            .push(("result".into(), segment_sequence, records.len()));
        self.committed
            .lock()
            .push((records.to_vec(), aggregate_delta.clone()));
        Ok(())
    }
}

#[test]
fn local_copy_stat_list_read_mkdir_move_rename_and_delete_work() {
    let temporary = tempdir().unwrap();
    let root = temporary.path();
    fs::create_dir(root.join("source")).unwrap();
    fs::write(root.join("source/a.txt"), b"alpha").unwrap();
    let service = LocalFileService::new(LocalRoot::new(root).unwrap());

    service.mkdir(root.join("work")).unwrap();
    assert!(root.join("work").is_dir());

    let first = service
        .copy(
            root.join("source/a.txt"),
            root.join("work"),
            &NeverCancelled,
        )
        .unwrap();
    assert_eq!(first.statistics.copied, 1);
    assert_eq!(first.statistics.discovered, 1);
    assert_eq!(first.statistics.bytes, 5);
    assert_eq!(first.statistics.total_bytes, 5);
    assert_eq!(
        service.read(root.join("work/a.txt"), None).unwrap(),
        b"alpha"
    );

    let second = service
        .copy(
            root.join("source/a.txt"),
            root.join("work"),
            &NeverCancelled,
        )
        .unwrap();
    assert_eq!(second.statistics.skipped, 1);
    assert_eq!(second.statistics.discovered, 1);
    assert_eq!(second.statistics.bytes, 0);
    assert_eq!(second.statistics.total_bytes, 5);

    fs::write(root.join("source/a.txt"), b"beta").unwrap();
    let overwrite = service
        .copy(
            root.join("source/a.txt"),
            root.join("work"),
            &NeverCancelled,
        )
        .unwrap();
    assert_eq!(overwrite.statistics.copied, 1);
    assert_eq!(overwrite.statistics.discovered, 1);
    assert_eq!(overwrite.statistics.bytes, 4);
    assert_eq!(overwrite.statistics.total_bytes, 4);
    assert_eq!(
        service.read(root.join("work/a.txt"), None).unwrap(),
        b"beta"
    );

    let stat = service.stat(root.join("work/a.txt")).unwrap();
    assert_eq!(stat.bytes, 4);
    assert!(!stat.is_directory);
    let listing = service.list(root.join("work"), false, 10).unwrap();
    assert_eq!(listing.entries.len(), 1);

    service
        .move_path(root.join("work/a.txt"), root.join("work/moved.txt"))
        .unwrap();
    let renamed = service
        .rename(root.join("work/moved.txt"), "renamed.txt")
        .unwrap();
    assert_eq!(
        renamed,
        fs::canonicalize(root.join("work"))
            .unwrap()
            .join("renamed.txt")
    );
    service
        .delete(root.join("work/renamed.txt"), false)
        .unwrap();
    service.delete(root.join("work"), false).unwrap();
    assert!(!root.join("work").exists());
}

#[test]
fn dual_root_copy_supports_sibling_and_ancestor_destinations() {
    let temporary = tempdir().unwrap();
    let workspace = temporary.path();
    let source_boundary = workspace.join("source-boundary");
    let source = source_boundary.join("source");
    let sibling_boundary = workspace.join("sibling-boundary");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&sibling_boundary).unwrap();
    fs::write(source.join("a.txt"), b"alpha").unwrap();

    let source_root = LocalRoot::new(&source_boundary).unwrap();
    let sibling_root = LocalRoot::new(&sibling_boundary).unwrap();
    let sibling_destination = sibling_boundary.join("copied");
    let sibling_outcome = LocalFileService::copy_between(
        &source_root,
        &source,
        &sibling_root,
        &sibling_destination,
        &NeverCancelled,
    )
    .unwrap();
    assert_eq!(sibling_outcome.statistics.copied, 1);
    assert_eq!(sibling_outcome.statistics.discovered, 1);
    assert_eq!(
        fs::read(sibling_destination.join("a.txt")).unwrap(),
        b"alpha"
    );

    let ancestor_root = LocalRoot::new(workspace).unwrap();
    let ancestor_outcome = LocalFileService::copy_between(
        &source_root,
        &source,
        &ancestor_root,
        &source_boundary,
        &NeverCancelled,
    )
    .unwrap();
    assert_eq!(ancestor_outcome.statistics.copied, 1);
    assert_eq!(ancestor_outcome.statistics.discovered, 1);
    assert_eq!(fs::read(source_boundary.join("a.txt")).unwrap(), b"alpha");
}

#[test]
fn dual_root_copy_excludes_cross_root_descendant_destination() {
    let temporary = tempdir().unwrap();
    let workspace = temporary.path();
    let source_boundary = workspace.join("source-boundary");
    let source = source_boundary.join("source");
    let descendant_boundary = source.join("destination-boundary");
    fs::create_dir_all(&descendant_boundary).unwrap();
    fs::write(source.join("a.txt"), b"alpha").unwrap();

    let source_root = LocalRoot::new(&source_boundary).unwrap();
    let descendant_root = LocalRoot::new(&descendant_boundary).unwrap();
    fs::write(descendant_boundary.join("old.txt"), b"old").unwrap();
    let destination = descendant_boundary.join("copied");
    let outcome = LocalFileService::copy_between(
        &source_root,
        &source,
        &descendant_root,
        &destination,
        &NeverCancelled,
    )
    .unwrap();

    assert_eq!(outcome.statistics.discovered, 2);
    assert_eq!(outcome.statistics.copied, 2);
    assert_eq!(fs::read(destination.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(
        fs::read(destination.join("destination-boundary/old.txt")).unwrap(),
        b"old"
    );
    assert!(!destination.join("destination-boundary/copied").exists());
    assert!(!destination.join("copied").exists());
}

#[test]
fn descendant_directory_copy_excludes_existing_destination_tree() {
    let temporary = tempdir().unwrap();
    let source = temporary.path().join("source");
    let destination = source.join("2");
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::create_dir_all(&destination).unwrap();
    fs::write(source.join("root.txt"), b"root").unwrap();
    fs::write(source.join("nested/child.txt"), b"child").unwrap();
    fs::write(destination.join("old.txt"), b"old").unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();

    let outcome =
        LocalFileService::copy_between(&root, &source, &root, &destination, &NeverCancelled)
            .unwrap();

    assert_eq!(outcome.statistics.discovered, 2);
    assert_eq!(outcome.statistics.copied, 2);
    assert_eq!(outcome.statistics.total_bytes, 9);
    assert_eq!(fs::read(destination.join("root.txt")).unwrap(), b"root");
    assert_eq!(
        fs::read(destination.join("nested/child.txt")).unwrap(),
        b"child"
    );
    assert_eq!(fs::read(destination.join("old.txt")).unwrap(), b"old");
    assert!(!destination.join("2").exists());
}

#[test]
fn descendant_directory_copy_excludes_a_new_destination_tree() {
    let temporary = tempdir().unwrap();
    let source = temporary.path().join("source");
    let destination = source.join("2");
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::write(source.join("root.txt"), b"root").unwrap();
    fs::write(source.join("nested/child.txt"), b"child").unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();

    let outcome =
        LocalFileService::copy_between(&root, &source, &root, &destination, &NeverCancelled)
            .unwrap();

    assert_eq!(outcome.statistics.discovered, 2);
    assert_eq!(outcome.statistics.copied, 2);
    assert_eq!(fs::read(destination.join("root.txt")).unwrap(), b"root");
    assert_eq!(
        fs::read(destination.join("nested/child.txt")).unwrap(),
        b"child"
    );
    assert!(!destination.join("2").exists());
}

#[test]
fn exact_file_copy_uses_the_source_name_inside_the_destination_directory() {
    let temporary = tempdir().unwrap();
    let source_directory = temporary.path().join("source");
    let destination_directory = source_directory.join("2");
    fs::create_dir_all(&destination_directory).unwrap();
    let source = source_directory.join("a.txt");
    fs::write(&source, b"single file").unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();

    let outcome = LocalFileService::copy_between(
        &root,
        &source,
        &root,
        &destination_directory,
        &NeverCancelled,
    )
    .unwrap();

    assert_eq!(outcome.statistics.discovered, 1);
    assert_eq!(outcome.statistics.copied, 1);
    assert_eq!(
        fs::read(destination_directory.join("a.txt")).unwrap(),
        b"single file"
    );
}

#[test]
fn exact_file_copy_creates_the_destination_directory_and_rejects_its_source_parent() {
    let temporary = tempdir().unwrap();
    let source_directory = temporary.path().join("source");
    let source = source_directory.join("a.txt");
    let destination_directory = source_directory.join("new-directory");
    fs::create_dir_all(&source_directory).unwrap();
    fs::write(&source, b"single file").unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();

    let outcome = LocalFileService::copy_between(
        &root,
        &source,
        &root,
        &destination_directory,
        &NeverCancelled,
    )
    .unwrap();
    assert_eq!(outcome.statistics.copied, 1);
    assert_eq!(
        fs::read(destination_directory.join("a.txt")).unwrap(),
        b"single file"
    );

    assert_eq!(
        LocalFileService::copy_between(&root, &source, &root, &source_directory, &NeverCancelled,)
            .unwrap_err()
            .code(),
        ErrorCode::FtTargetConflict
    );
}

#[test]
fn local_copy_policy_allows_descendants_but_rejects_the_same_path() {
    let temporary = tempdir().unwrap();
    let source = temporary.path().join("source");
    fs::create_dir(&source).unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source_location = root.resolve_existing(&source).unwrap();
    let destination_location = root.resolve_target(source.join("child")).unwrap();

    validate_operation(&OperationPolicy {
        operation: OperationKind::Copy,
        source: Some(StorageLocation::local(source_location.clone())),
        destination: Some(StorageLocation::local(destination_location.clone())),
        dry_run: false,
    })
    .unwrap();

    assert_eq!(
        validate_operation(&OperationPolicy {
            operation: OperationKind::Copy,
            source: Some(StorageLocation::local(source_location.clone())),
            destination: Some(StorageLocation::local(source_location.clone())),
            dry_run: false,
        })
        .unwrap_err()
        .code(),
        ErrorCode::FtTargetConflict
    );
    assert_eq!(
        validate_operation(&OperationPolicy {
            operation: OperationKind::Move,
            source: Some(StorageLocation::local(source_location)),
            destination: Some(StorageLocation::local(destination_location)),
            dry_run: false,
        })
        .unwrap_err()
        .code(),
        ErrorCode::FtTargetConflict
    );
}

#[test]
fn bounded_parallel_copy_preserves_atomic_results_and_statistics() {
    let temporary = tempdir().unwrap();
    let workspace = temporary.path();
    let source = workspace.join("source");
    let destination = workspace.join("destination");
    fs::create_dir_all(source.join("nested")).unwrap();
    for index in 0..12 {
        fs::write(
            source.join("nested").join(format!("file-{index}.txt")),
            format!("content-{index}"),
        )
        .unwrap();
    }
    let root = LocalRoot::new(workspace).unwrap();

    let outcome = LocalFileService::copy_between_with_workers(
        &root,
        &source,
        &root,
        &destination,
        4,
        2,
        &NeverCancelled,
    )
    .unwrap();

    assert_eq!(outcome.statistics.copied, 12);
    assert_eq!(outcome.statistics.processed, 12);
    assert_eq!(outcome.statistics.discovered, 12);
    assert_eq!(outcome.statistics.directories, 1);
    assert!(workspace.read_dir().unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains(".tmp")));
    for index in 0..12 {
        assert_eq!(
            fs::read_to_string(destination.join("nested").join(format!("file-{index}.txt")))
                .unwrap(),
            format!("content-{index}")
        );
    }
}

#[test]
fn empty_directory_copy_reports_no_discovered_files() {
    let temporary = tempdir().unwrap();
    let source = temporary.path().join("source");
    let destination = temporary.path().join("destination");
    fs::create_dir(&source).unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();

    let outcome =
        LocalFileService::copy_between(&root, &source, &root, &destination, &NeverCancelled)
            .unwrap();

    assert_eq!(outcome.statistics.discovered, 0);
    assert_eq!(outcome.statistics.processed, 0);
    assert_eq!(outcome.statistics.total_bytes, 0);
    assert_eq!(outcome.statistics.directories, 0);
    assert!(destination.is_dir());
}

#[test]
fn local_copy_reporter_emits_per_file_success_and_skip_records() {
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = temporary.path().join("source.txt");
    let destination = temporary.path().join("destination");
    fs::write(&source, b"source").unwrap();
    let records = Mutex::new(Vec::new());

    LocalFileService::copy_between_with_workers_and_reporter(filetools_core::LocalCopyOptions {
        source_root: &root,
        source: &source,
        destination_root: &root,
        destination: &destination,
        copy_workers: 1,
        hash_workers: 1,
        cancellation: &NeverCancelled,
        pipeline_limits: filetools_core::LocalCopyPipelineLimits::default(),
        pipeline_sink: None,
        on_progress: None,
        initial_statistics: Statistics::default(),
        skip_completed: None,
        reporter: &|record| {
            records.lock().push(record);
            Ok(())
        },
    })
    .unwrap();
    LocalFileService::copy_between_with_workers_and_reporter(filetools_core::LocalCopyOptions {
        source_root: &root,
        source: &source,
        destination_root: &root,
        destination: &destination,
        copy_workers: 1,
        hash_workers: 1,
        cancellation: &NeverCancelled,
        pipeline_limits: filetools_core::LocalCopyPipelineLimits::default(),
        pipeline_sink: None,
        on_progress: None,
        initial_statistics: Statistics::default(),
        skip_completed: None,
        reporter: &|record| {
            records.lock().push(record);
            Ok(())
        },
    })
    .unwrap();

    let records = records.into_inner();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].status, LocalCopyStatus::Succeeded);
    assert_eq!(records[1].status, LocalCopyStatus::Skipped);
    assert_eq!(records[0].bytes, 6);
    assert_eq!(records[0].source, fs::canonicalize(&source).unwrap());
    assert_eq!(
        records[0].destination,
        fs::canonicalize(&destination).unwrap().join("source.txt")
    );
}

#[test]
fn local_copy_pipeline_seals_and_commits_only_bounded_segments() {
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = temporary.path().join("source");
    let destination = temporary.path().join("destination");
    fs::create_dir_all(&source).unwrap();
    for index in 0..8 {
        fs::write(source.join(format!("{index}.txt")), b"x").unwrap();
    }
    let sink = RecordingPipelineSink::default();
    let records = Mutex::new(Vec::new());
    let outcome = LocalFileService::copy_between_with_workers_and_reporter(
        filetools_core::LocalCopyOptions {
            source_root: &root,
            source: &source,
            destination_root: &root,
            destination: &destination,
            copy_workers: 3,
            hash_workers: 2,
            cancellation: &NeverCancelled,
            pipeline_limits: filetools_core::LocalCopyPipelineLimits { segment_entries: 3 },
            pipeline_sink: Some(&sink),
            on_progress: None,
            initial_statistics: Statistics::default(),
            skip_completed: None,
            reporter: &|record| {
                records.lock().push(record);
                Ok(())
            },
        },
    )
    .unwrap();

    assert_eq!(outcome.statistics.discovered, 8);
    assert_eq!(outcome.statistics.processed, 8);
    assert_eq!(outcome.statistics.copied, 8);
    assert_eq!(outcome.pipeline.sealed_work_segments, 3);
    assert_eq!(outcome.pipeline.committed_result_segments, 3);
    assert_eq!(outcome.pipeline.work_segment_high_water, 3);
    assert!((1..=3).contains(&outcome.pipeline.job_queue_high_water));
    assert_eq!(outcome.pipeline.result_buffer_high_water, 3);
    assert_eq!(records.into_inner().len(), 8);
    assert_eq!(
        *sink.calls.lock(),
        vec![
            ("work".into(), 0, 3),
            ("result".into(), 0, 3),
            ("work".into(), 1, 3),
            ("result".into(), 1, 3),
            ("work".into(), 2, 2),
            ("result".into(), 2, 2),
        ]
    );
}

#[test]
fn local_copy_starts_while_discovery_is_blocked_on_the_second_file() {
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = temporary.path().join("source");
    let destination = temporary.path().join("destination");
    fs::create_dir(&source).unwrap();
    for index in 0..24 {
        fs::write(source.join(format!("{index}.txt")), b"streamed").unwrap();
    }
    let first_path = std::cell::RefCell::new(None::<std::path::PathBuf>);
    let scanned = std::cell::Cell::new(0);
    let filter = |path: &std::path::Path, _: &fs::Metadata| {
        scanned.set(scanned.get() + 1);
        if scanned.get() == 1 {
            first_path.replace(Some(destination.join(path)));
        } else if scanned.get() == 2 {
            let first_path = first_path.borrow();
            let first_path = first_path.as_ref().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !first_path.is_file() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(
                fs::read(first_path).unwrap(),
                b"streamed",
                "the first file must copy without asking discovery for the rest of the batch"
            );
        }
        Ok(false)
    };
    let mut progress = Vec::new();
    let outcome = LocalFileService::copy_between_with_workers_and_reporter(
        filetools_core::LocalCopyOptions {
            source_root: &root,
            source: &source,
            destination_root: &root,
            destination: &destination,
            copy_workers: 2,
            hash_workers: 1,
            cancellation: &NeverCancelled,
            reporter: &|_| Ok(()),
            on_progress: Some(&mut |statistics| {
                progress.push(statistics.clone());
                Ok(())
            }),
            pipeline_limits: filetools_core::LocalCopyPipelineLimits::default(),
            pipeline_sink: None,
            initial_statistics: Statistics::default(),
            skip_completed: Some(&filter),
        },
    )
    .unwrap();
    assert_eq!(outcome.statistics.copied, 24);
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 24);
    assert!((1..=4).contains(&outcome.pipeline.job_queue_high_water));
    assert!(progress
        .iter()
        .any(|value| value.processed > 0 && value.discovered < 24));
    assert!(progress.first().unwrap().discovered < 24);
    assert_eq!(progress.last().unwrap().processed, 24);
    assert!(progress
        .windows(2)
        .all(|pair| pair[0].processed <= pair[1].processed));
}

#[test]
fn metadata_sample_is_bounded_and_rejects_files_and_zero_limits() {
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = temporary.path().join("source");
    fs::create_dir(&source).unwrap();
    for index in 0..20 {
        fs::write(source.join(format!("{index}.txt")), b"test").unwrap();
    }
    let service = LocalFileService::new(root);
    let sample = service.list_sample(&source, 10).unwrap();
    assert_eq!(sample.entries.len(), 10);
    assert_eq!(sample.statistics.bytes, 40);
    assert_eq!(service.list(&source, true, 100).unwrap().entries.len(), 20);
    assert_eq!(
        service.list_sample(&source, 0).unwrap_err().code(),
        ErrorCode::FtBadRequest
    );
    assert_eq!(
        service
            .list_sample(source.join("0.txt"), 10)
            .unwrap_err()
            .code(),
        ErrorCode::FtBadRequest
    );
}

#[test]
fn local_copy_reports_inflight_bytes_without_checkpointing_unfinished_files() {
    struct PacedCopy;
    impl filetools_core::Cancellation for PacedCopy {
        fn is_cancelled(&self) -> bool {
            std::thread::sleep(std::time::Duration::from_millis(25));
            false
        }
    }
    for directory in [false, true] {
        let temporary = tempdir().unwrap();
        let root = LocalRoot::new(temporary.path()).unwrap();
        let source_dir = temporary.path().join("source");
        let destination = temporary.path().join("destination");
        fs::create_dir(&source_dir).unwrap();
        let file = source_dir.join("large.bin");
        let content = vec![17_u8; 8 * 1024 * 1024];
        fs::write(&file, &content).unwrap();
        let sink = RecordingPipelineSink::default();
        let mut progress = Vec::new();
        let outcome = LocalFileService::copy_between_with_workers_and_reporter(
            filetools_core::LocalCopyOptions {
                source_root: &root,
                source: if directory { &source_dir } else { &file },
                destination_root: &root,
                destination: &destination,
                copy_workers: 1,
                hash_workers: 1,
                cancellation: &PacedCopy,
                reporter: &|_| Ok(()),
                on_progress: Some(&mut |statistics| {
                    if statistics.processed == 0 && statistics.bytes > 0 {
                        assert!(sink.committed.lock().is_empty());
                    }
                    progress.push(statistics.clone());
                    Ok(())
                }),
                pipeline_limits: filetools_core::LocalCopyPipelineLimits::default(),
                pipeline_sink: Some(&sink),
                initial_statistics: Statistics::default(),
                skip_completed: None,
            },
        )
        .unwrap();
        assert!(progress.iter().any(|value| value.processed == 0
            && value.bytes > 0
            && value.bytes < content.len() as u64
            && value.duration_ms > 0
            && value.speed_bytes_per_second > 0));
        assert_eq!(outcome.statistics.copied, 1);
        assert_eq!(outcome.statistics.bytes, content.len() as u64);
        assert_eq!(sink.committed.lock()[0].1.bytes, content.len() as u64);
        assert_eq!(fs::read(destination.join("large.bin")).unwrap(), content);
    }
}

#[test]
fn changing_source_preserves_the_old_target_and_cleans_up_the_temporary_file() {
    use std::io::Write;
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = root.path().join("growing.bin");
    let destination = root.path().join("destination");
    fs::create_dir(&destination).unwrap();
    fs::write(&source, vec![0_u8; 4 * 1024 * 1024]).unwrap();
    let target = destination.join("growing.bin");
    fs::write(&target, b"original").unwrap();
    let mut changed = false;
    let error = LocalFileService::copy_between_with_workers_and_reporter(
        filetools_core::LocalCopyOptions {
            source_root: &root,
            source: &source,
            destination_root: &root,
            destination: &destination,
            copy_workers: 1,
            hash_workers: 1,
            cancellation: &NeverCancelled,
            reporter: &|_| Ok(()),
            on_progress: Some(&mut |stats| {
                if stats.bytes > 0 && !changed {
                    fs::OpenOptions::new()
                        .append(true)
                        .open(&source)?
                        .write_all(b"more")?;
                    changed = true;
                }
                Ok(())
            }),
            pipeline_limits: Default::default(),
            pipeline_sink: None,
            initial_statistics: Default::default(),
            skip_completed: None,
        },
    )
    .unwrap_err();
    assert!(changed);
    assert_eq!(error.code(), ErrorCode::FtTargetConflict);
    assert_eq!(fs::read(target).unwrap(), b"original");
    assert_eq!(fs::read_dir(destination).unwrap().count(), 1);
}

#[test]
fn long_basename_copies_and_shallow_statistics_exclude_nested_files() {
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = root.path().join("source");
    fs::create_dir_all(source.join("nested")).unwrap();
    let name = "x".repeat(230);
    fs::write(source.join(&name), b"long").unwrap();
    fs::write(source.join("nested/other"), b"inside").unwrap();
    let service = LocalFileService::new(root.clone());
    let shallow = service
        .statistics_scoped(&source, false, &NeverCancelled)
        .unwrap();
    let recursive = service.statistics(&source, &NeverCancelled).unwrap();
    assert_eq!((shallow.files, shallow.bytes), (1, 4));
    assert_eq!((recursive.files, recursive.bytes), (2, 10));
    let destination = root.path().join("out");
    service
        .copy(source.join(&name), &destination, &NeverCancelled)
        .unwrap();
    assert_eq!(fs::read(destination.join(name)).unwrap(), b"long");
}

#[test]
fn cancelling_from_inflight_progress_preserves_the_existing_destination() {
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = temporary.path().join("large.bin");
    let destination = temporary.path().join("destination");
    fs::create_dir(&destination).unwrap();
    fs::write(&source, vec![17_u8; 4 * 1024 * 1024]).unwrap();
    fs::write(destination.join("large.bin"), b"original").unwrap();
    let cancellation = CancellationFlag::default();
    let sink = RecordingPipelineSink::default();
    let error = LocalFileService::copy_between_with_workers_and_reporter(
        filetools_core::LocalCopyOptions {
            source_root: &root,
            source: &source,
            destination_root: &root,
            destination: &destination,
            copy_workers: 1,
            hash_workers: 1,
            cancellation: &cancellation,
            reporter: &|_| Ok(()),
            on_progress: Some(&mut |statistics| {
                if statistics.bytes > 0 {
                    cancellation.cancel();
                }
                Ok(())
            }),
            pipeline_limits: filetools_core::LocalCopyPipelineLimits::default(),
            pipeline_sink: Some(&sink),
            initial_statistics: Statistics::default(),
            skip_completed: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), ErrorCode::FtCancelled);
    assert!(sink.committed.lock().is_empty());
    assert_eq!(
        fs::read(destination.join("large.bin")).unwrap(),
        b"original"
    );
    assert_eq!(fs::read_dir(destination).unwrap().count(), 1);
}

#[test]
fn cancelled_streaming_copy_checkpoints_successes_from_the_partial_segment() {
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = temporary.path().join("source");
    let destination = temporary.path().join("destination");
    fs::create_dir(&source).unwrap();
    for index in 0..50 {
        fs::write(source.join(format!("{index}.txt")), b"data").unwrap();
    }
    let cancellation = CancellationFlag::default();
    let records = Mutex::new(Vec::new());
    let sink = RecordingPipelineSink::default();
    let error = LocalFileService::copy_between_with_workers_and_reporter(
        filetools_core::LocalCopyOptions {
            source_root: &root,
            source: &source,
            destination_root: &root,
            destination: &destination,
            copy_workers: 2,
            hash_workers: 1,
            cancellation: &cancellation,
            reporter: &|record| {
                let mut records = records.lock();
                records.push(record);
                if records.len() == 2 {
                    cancellation.cancel();
                }
                Ok(())
            },
            on_progress: None,
            pipeline_limits: filetools_core::LocalCopyPipelineLimits::default(),
            pipeline_sink: Some(&sink),
            initial_statistics: Statistics::default(),
            skip_completed: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), ErrorCode::FtCancelled);
    let successes = records
        .lock()
        .iter()
        .filter(|record| record.status == LocalCopyStatus::Succeeded)
        .count();
    assert!((2..50).contains(&successes));
    assert!(
        records
            .lock()
            .iter()
            .all(|record| record.status == LocalCopyStatus::Succeeded),
        "cancellation must not turn queued files into failed transfer records"
    );
    assert_eq!(fs::read_dir(&destination).unwrap().count(), successes);
    let committed = sink.committed.lock();
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].0.len(), successes);
    assert!(committed[0]
        .0
        .iter()
        .all(|record| record.status == LocalCopyStatus::Succeeded));
    assert_eq!(committed[0].1.discovered, successes as u64);
    assert_eq!(committed[0].1.processed, successes as u64);
    assert_eq!(committed[0].1.total_bytes, successes as u64 * 4);
    assert_eq!(committed[0].1.bytes, successes as u64 * 4);
    assert_eq!(committed[0].1.failed, 0);
}

#[test]
fn streaming_scan_failure_preserves_the_already_copied_file() {
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = temporary.path().join("source");
    let destination = temporary.path().join("destination");
    fs::create_dir(&source).unwrap();
    for name in ["first.txt", "second.txt"] {
        fs::write(source.join(name), b"data").unwrap();
    }
    let first_path = std::cell::RefCell::new(None::<std::path::PathBuf>);
    let filter = |path: &std::path::Path, _: &fs::Metadata| {
        if let Some(first_path) = first_path.borrow().as_ref() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !first_path.is_file() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(first_path.is_file());
            return Err(filetools_core::FileToolsError::BadRequest(
                "injected scan failure".into(),
            ));
        }
        first_path.replace(Some(destination.join(path)));
        Ok(false)
    };
    let sink = RecordingPipelineSink::default();
    let error = LocalFileService::copy_between_with_workers_and_reporter(
        filetools_core::LocalCopyOptions {
            source_root: &root,
            source: &source,
            destination_root: &root,
            destination: &destination,
            copy_workers: 1,
            hash_workers: 1,
            cancellation: &NeverCancelled,
            reporter: &|_| Ok(()),
            on_progress: None,
            pipeline_limits: filetools_core::LocalCopyPipelineLimits::default(),
            pipeline_sink: Some(&sink),
            initial_statistics: Statistics::default(),
            skip_completed: Some(&filter),
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), ErrorCode::FtBadRequest);
    assert!(error.to_string().contains("injected scan failure"));
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
    let committed = sink.committed.lock();
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].0.len(), 1);
    assert_eq!(committed[0].1.processed, 1);
}

#[test]
fn streaming_checkpoint_failure_does_not_retry_with_consumed_statistics() {
    struct FailFirstCommit(RecordingPipelineSink);
    impl LocalCopyPipelineSink for FailFirstCommit {
        fn seal_work_segment(
            &self,
            sequence: u64,
            entries: &[LocalCopyWorkItem],
        ) -> filetools_core::Result<()> {
            self.0.seal_work_segment(sequence, entries)
        }
        fn commit_result_segment(
            &self,
            sequence: u64,
            records: &[LocalCopyRecord],
            statistics: &Statistics,
        ) -> filetools_core::Result<()> {
            self.0
                .commit_result_segment(sequence, records, statistics)?;
            if self.0.committed.lock().len() == 1 {
                Err(filetools_core::FileToolsError::Internal(
                    "injected checkpoint failure".into(),
                ))
            } else {
                Ok(())
            }
        }
    }
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = temporary.path().join("source");
    let destination = temporary.path().join("destination");
    fs::create_dir(&source).unwrap();
    for index in 0..3 {
        fs::write(source.join(format!("{index}.txt")), b"data").unwrap();
    }
    let sink = FailFirstCommit(RecordingPipelineSink::default());
    let error = LocalFileService::copy_between_with_workers_and_reporter(
        filetools_core::LocalCopyOptions {
            source_root: &root,
            source: &source,
            destination_root: &root,
            destination: &destination,
            copy_workers: 2,
            hash_workers: 1,
            cancellation: &NeverCancelled,
            reporter: &|_| Ok(()),
            on_progress: None,
            pipeline_limits: filetools_core::LocalCopyPipelineLimits { segment_entries: 2 },
            pipeline_sink: Some(&sink),
            initial_statistics: Statistics::default(),
            skip_completed: None,
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("injected checkpoint failure"));
    assert_eq!(
        *sink.0.calls.lock(),
        vec![("work".into(), 0, 2), ("result".into(), 0, 2)]
    );
    let committed = sink.0.committed.lock();
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].1.processed, 2);
    assert_eq!(committed[0].1.bytes, 8);
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 2);
}

#[test]
fn segmented_file_scan_bounds_memory_and_preserves_relative_metadata() {
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = temporary.path().join("source");
    fs::create_dir_all(source.join("nested")).unwrap();
    for index in 0..7 {
        let parent = if index % 2 == 0 {
            source.join("nested")
        } else {
            source.clone()
        };
        fs::write(parent.join(format!("{index}.txt")), b"x").unwrap();
    }
    let service = LocalFileService::new(root);
    let mut segments = Vec::new();

    let statistics = service
        .scan_files_in_segments(
            &source,
            &NeverCancelled,
            filetools_core::LocalCopyPipelineLimits { segment_entries: 3 },
            &mut |sequence, items| {
                segments.push((sequence, items.to_vec()));
                Ok(())
            },
        )
        .unwrap();

    assert_eq!(statistics.discovered, 7);
    assert_eq!(statistics.total_bytes, 7);
    assert_eq!(statistics.directories, 1);
    assert_eq!(segments.iter().map(|(_, items)| items.len()).max(), Some(3));
    assert_eq!(segments.iter().flat_map(|(_, items)| items).count(), 7);
    assert_eq!(
        segments
            .iter()
            .map(|(sequence, _)| *sequence)
            .collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert!(segments.iter().flat_map(|(_, items)| items).all(|item| item
        .relative_path
        .is_relative()
        && item.modified_unix_millis.is_some()
        && item.bytes == 1));
}

#[test]
fn local_pipeline_capacity_projection_is_constant_across_logical_scale_tiers() {
    let tiers = [100_000_u64, 1_000_000, 10_000_000, 100_000_000];
    let plans = tiers.map(|entries| {
        filetools_core::LocalCopyCapacityPlan::project(
            entries,
            260,
            filetools_core::LocalCopyPipelineLimits::default(),
            32,
        )
        .unwrap()
    });
    assert_eq!(
        plans.map(|plan| plan.segment_count),
        [10, 100, 1_000, 10_000]
    );
    assert!(plans
        .windows(2)
        .all(|pair| pair[0].estimated_peak_bytes == pair[1].estimated_peak_bytes));
    assert!(plans[3].estimated_peak_bytes <= 512 * 1024 * 1024);
}

#[test]
fn local_statistics_matches_filestats_totals_and_extension_bytes() {
    let temporary = tempdir().unwrap();
    let root = temporary.path();
    fs::create_dir_all(root.join("nested")).unwrap();
    fs::write(root.join("alpha.txt"), b"alpha").unwrap();
    fs::write(root.join("nested/beta.TXT"), b"beta").unwrap();
    fs::write(root.join("nested/README"), b"readme").unwrap();
    let service = LocalFileService::new(LocalRoot::new(root).unwrap());

    let outcome = service.statistics(root, &NeverCancelled).unwrap();

    assert_eq!(outcome.scanned_roots, 1);
    assert_eq!(outcome.files, 3);
    assert_eq!(outcome.directories, 1);
    assert_eq!(outcome.bytes, 15);
    assert_eq!(outcome.access_errors, 0);
    assert_eq!(outcome.extensions[".txt"].count, 2);
    assert_eq!(outcome.extensions[".txt"].bytes, 9);
    assert_eq!(outcome.extensions["（无扩展名）"].count, 1);
    assert_eq!(outcome.extensions["（无扩展名）"].bytes, 6);
    let task_statistics = outcome.task_statistics();
    assert_eq!(task_statistics.discovered, 3);
    assert_eq!(task_statistics.processed, 3);
    assert_eq!(task_statistics.directories, 1);
    assert_eq!(task_statistics.extensions[".txt"], 2);
}

#[test]
fn parallel_statistics_preserve_nested_totals_limits_and_cancellation() {
    let temporary = tempdir().unwrap();
    let path = temporary.path();
    let service = LocalFileService::new(LocalRoot::new(path).unwrap());
    fs::write(path.join("top.txt"), b"abc").unwrap();
    for index in 0..36 {
        let directory = path.join(format!("{index}/nested"));
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("file.TXT"), b"bytes").unwrap();
        fs::write(directory.join("empty"), b"").unwrap();
    }
    let mut expected = service.statistics(path, &NeverCancelled).unwrap();
    expected.duration_ms = 0;
    assert_eq!(
        (expected.files, expected.directories, expected.bytes),
        (73, 72, 183)
    );
    for width in [2, 7, 32] {
        let mut total = service
            .statistics_with_workers(path, true, width, &NeverCancelled)
            .unwrap();
        total.duration_ms = 0;
        assert_eq!(total, expected);
    }
    let shallow = service
        .statistics_with_workers(path, false, 8, &NeverCancelled)
        .unwrap();
    assert_eq!(
        (shallow.files, shallow.directories, shallow.bytes),
        (1, 36, 3)
    );
    let outside = tempdir().unwrap();
    assert_eq!(
        service
            .statistics_with_workers(outside.path(), true, 8, &NeverCancelled)
            .unwrap_err()
            .code(),
        ErrorCode::FtLocalBoundaryConflict
    );
    for width in [0, 65] {
        assert_eq!(
            service
                .statistics_with_workers(path, true, width, &NeverCancelled)
                .unwrap_err()
                .code(),
            ErrorCode::FtBadRequest
        );
    }
    struct StopAfter(std::sync::atomic::AtomicUsize);
    impl filetools_core::Cancellation for StopAfter {
        fn is_cancelled(&self) -> bool {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 15
        }
    }
    let stop = StopAfter(std::sync::atomic::AtomicUsize::new(0));
    assert_eq!(
        service
            .statistics_with_workers(path, true, 4, &stop)
            .unwrap_err()
            .code(),
        ErrorCode::FtCancelled
    );
}

#[test]
fn bounded_parallel_copy_rejects_zero_workers() {
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    fs::write(temporary.path().join("source.txt"), b"source").unwrap();

    assert_eq!(
        LocalFileService::copy_between_with_workers(
            &root,
            temporary.path().join("source.txt"),
            &root,
            temporary.path().join("target.txt"),
            0,
            1,
            &NeverCancelled,
        )
        .unwrap_err()
        .code(),
        ErrorCode::FtBadRequest
    );
}

#[test]
fn local_boundaries_root_mutation_same_path_and_cancellation_are_rejected() {
    let temporary = tempdir().unwrap();
    let root = temporary.path();
    fs::create_dir(root.join("source")).unwrap();
    fs::write(root.join("source/a.txt"), b"alpha").unwrap();
    let service = LocalFileService::new(LocalRoot::new(root).unwrap());

    assert_eq!(
        service.delete(root, true).unwrap_err().code(),
        ErrorCode::FtLocalBoundaryConflict
    );
    assert_eq!(
        service
            .copy(root.join("source"), root.join("source"), &NeverCancelled)
            .unwrap_err()
            .code(),
        ErrorCode::FtTargetConflict
    );

    let outside = tempdir().unwrap();
    assert_eq!(
        service.stat(outside.path()).unwrap_err().code(),
        ErrorCode::FtLocalBoundaryConflict
    );

    let cancellation = CancellationFlag::default();
    cancellation.cancel();
    assert_eq!(
        service
            .copy(
                root.join("source/a.txt"),
                root.join("cancelled.txt"),
                &cancellation,
            )
            .unwrap_err()
            .code(),
        ErrorCode::FtCancelled
    );
    assert!(!root.join("cancelled.txt").exists());
}

#[test]
fn local_copy_preflight_budget_includes_reparse_entries_when_available() {
    let temporary = tempdir().unwrap();
    let root = LocalRoot::new(temporary.path()).unwrap();
    let source = temporary.path().join("source");
    let target = temporary.path().join("link-target");
    let destination = temporary.path().join("destination");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(target.join("outside.txt"), b"outside").unwrap();
    for index in 0..5 {
        let link = source.join(format!("link-{index}"));
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_dir(&target, &link);
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&target, &link);
        if let Err(error) = created {
            eprintln!("symlink creation unavailable; copy budget assertion skipped: {error}");
            return;
        }
    }
    let outcome =
        LocalFileService::list_copy_source(&root, &source, &root, &destination, 2).unwrap();
    assert!(outcome.entries.is_empty());
    assert_eq!(outcome.statistics.reparse_skips, 2);
    assert_eq!(outcome.reparse_skips.len(), 2);
    assert_eq!(outcome.statistics.bytes, 0);
    let listing = LocalFileService::new(root).list(&source, true, 2).unwrap();
    assert_eq!(
        listing.statistics.reparse_skips, 5,
        "browser listing semantics remain independent of the copy preflight budget"
    );
}

#[test]
fn recursive_traversal_skips_symlinks_or_reparse_points_when_available() {
    let temporary = tempdir().unwrap();
    let root = temporary.path();
    let outside = tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), b"secret").unwrap();
    let link = root.join("outside-link");

    #[cfg(windows)]
    let created = std::os::windows::fs::symlink_dir(outside.path(), &link);
    #[cfg(unix)]
    let created = std::os::unix::fs::symlink(outside.path(), &link);
    if created.is_err() {
        eprintln!("symlink creation unavailable; reparse traversal assertion skipped");
        return;
    }

    let service = LocalFileService::new(LocalRoot::new(root).unwrap());
    let listing = service.list(root, true, 10).unwrap();
    assert_eq!(listing.reparse_skips.len(), 1);
    assert!(listing.entries.is_empty());
    assert_eq!(
        service.stat(link.join("secret.txt")).unwrap_err().code(),
        ErrorCode::FtSymlinkEscape
    );

    fs::write(root.join("visible.txt"), b"visible").unwrap();
    let mut files = Vec::new();
    let scan = service
        .scan_files_in_segments(
            root,
            &NeverCancelled,
            filetools_core::LocalCopyPipelineLimits { segment_entries: 2 },
            &mut |_, items| {
                files.extend(items.iter().map(|item| item.relative_path.clone()));
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(files, vec![std::path::PathBuf::from("visible.txt")]);
    assert_eq!(scan.reparse_skips, 1);
}
