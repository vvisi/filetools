use chrono::Utc;
use filetools_core::{
    AppSettings, AwsCliSourceMode, Cancellation, CommandExecutor, CommandOutput, CommandPlan,
    InMemoryCommandExecutor, InMemorySecretProtector, ObsCleanupScanSnapshot, ObsCleanupScanStatus,
    ObsProfile, ProfileKind,
};
use filetools_tauri::service::{
    AdapterConfig, AdapterService, ObsCleanupScanServiceRequest, ObsCleanupScanSink,
    SessionEnvelope,
};
use std::{
    fs,
    sync::{Arc, Condvar, Mutex},
};
use tempfile::tempdir;
use uuid::Uuid;

#[derive(Default)]
struct RecordingSink {
    snapshots: Mutex<Vec<ObsCleanupScanSnapshot>>,
}

impl ObsCleanupScanSink for RecordingSink {
    fn send(&self, snapshot: ObsCleanupScanSnapshot) -> filetools_core::Result<()> {
        self.snapshots.lock().unwrap().push(snapshot);
        Ok(())
    }
}

#[derive(Default)]
struct BlockingProbeState {
    started: bool,
    released: bool,
    observed_cancelled: bool,
}

#[derive(Default)]
struct BlockingProbeExecutor {
    state: Mutex<BlockingProbeState>,
    changed: Condvar,
}

impl BlockingProbeExecutor {
    fn wait_until_started(&self) {
        let mut state = self.state.lock().unwrap();
        while !state.started {
            state = self.changed.wait(state).unwrap();
        }
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap();
        state.released = true;
        self.changed.notify_all();
    }

    fn observed_cancelled(&self) -> bool {
        self.state.lock().unwrap().observed_cancelled
    }
}

impl CommandExecutor for BlockingProbeExecutor {
    fn execute(
        &self,
        plan: &CommandPlan,
        cancellation: &dyn Cancellation,
    ) -> filetools_core::Result<CommandOutput> {
        assert_eq!(plan.args.first().map(String::as_str), Some("version"));
        let mut state = self.state.lock().unwrap();
        state.started = true;
        self.changed.notify_all();
        while !state.released {
            state = self.changed.wait(state).unwrap();
        }
        state.observed_cancelled = cancellation.is_cancelled();
        drop(state);
        cancellation.check()?;
        Ok(CommandOutput {
            exit_code: Some(0),
            stdout_tail: "obsutil version 5.5.12".into(),
            stderr_tail: String::new(),
            timed_out: false,
            cancelled: false,
        })
    }
}

fn service() -> (tempfile::TempDir, AdapterService, SessionEnvelope, Uuid) {
    let temporary = tempdir().unwrap();
    let service = AdapterService::open(AdapterConfig::new(
        temporary.path().join("filetools-tauri.db"),
    ))
    .unwrap();
    let executable = temporary.path().join("obsutil.exe");
    let config = temporary.path().join("obsutilconfig");
    fs::write(&executable, b"obsutil").unwrap();
    fs::write(&config, b"endpoint=https://obs.example.test").unwrap();
    let session = service.bootstrap("main").unwrap();
    let envelope = SessionEnvelope {
        session_nonce: session.session_nonce,
    };
    let profile_id = Uuid::new_v4();
    service
        .save_external_profile(
            "main",
            &envelope,
            &ObsProfile {
                id: profile_id,
                name: "cleanup profile".into(),
                kind: ProfileKind::ExternalConfig {
                    path: config.display().to_string(),
                },
                endpoint: None,
                default_bucket: Some("bucket".into()),
                aws: Default::default(),
                default_args: Vec::new(),
                created_at: Utc::now(),
            },
        )
        .unwrap();
    service
        .save_settings(
            "main",
            &envelope,
            &AppSettings {
                aws_cli_source: AwsCliSourceMode::Custom,
                aws_cli_path: Some(executable.display().to_string()),
                active_obs_profile_id: Some(profile_id),
                ..AppSettings::default()
            },
        )
        .unwrap();
    (temporary, service, envelope, profile_id)
}

#[test]
#[ignore = "legacy obsutil integration fixture; AWS cleanup acceptance uses AWS S3 JSON responses"]
fn background_scan_replays_progress_and_completes_with_fixed_pages() {
    let (_temporary, service, envelope, profile_id) = service();
    let executor = InMemoryCommandExecutor::default();
    executor.push_output(CommandOutput {
        exit_code: Some(0),
        stdout_tail: "obsutil version 5.5.12".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    });
    executor.push_output(CommandOutput {
        exit_code: Some(0),
        stdout_tail:
            "Folder list:\nObject list:\n0 s3://bucket/prefix/.DS_Store\nNext marker: page-2"
                .into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    });
    executor.push_output(CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Folder list:\nObject list:\n0 s3://bucket/prefix/ordinary.bin".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    });
    let request = ObsCleanupScanServiceRequest {
        profile_id,
        location: "s3://bucket/prefix/",
    };
    let started = service
        .start_obs_cleanup_scan("main", &envelope, request)
        .unwrap();
    assert!(started.start_worker);
    let repeated = service
        .start_obs_cleanup_scan("main", &envelope, request)
        .unwrap();
    assert!(!repeated.start_worker);
    assert_eq!(repeated.snapshot.scan_id, started.snapshot.scan_id);

    let sink = std::sync::Arc::new(RecordingSink::default());
    service
        .subscribe_obs_cleanup_scan("main", &envelope, started.snapshot.scan_id, sink.clone())
        .unwrap();
    let terminal = service
        .execute_obs_cleanup_scan(
            started.snapshot.scan_id,
            &executor,
            &InMemorySecretProtector::default(),
        )
        .unwrap();

    assert_eq!(terminal.status, ObsCleanupScanStatus::Succeeded);
    assert_eq!(terminal.pages_scanned, 2);
    assert_eq!(terminal.entries_scanned, 2);
    assert_eq!(terminal.candidates_retained, 1);
    let snapshots = sink.snapshots.lock().unwrap();
    assert!(snapshots
        .windows(2)
        .all(|pair| pair[0].revision < pair[1].revision));
    assert!(snapshots.iter().any(|snapshot| snapshot.pages_scanned == 1));
    assert_eq!(
        snapshots.last().unwrap().status,
        ObsCleanupScanStatus::Succeeded
    );
    let plans = executor.plans();
    assert!(plans[1].args.contains(&"-limit=1000".into()));
    assert!(plans[2].args.contains(&"-limit=1000".into()));
}

#[test]
fn cancellation_finishes_without_starting_obsutil() {
    let (_temporary, service, envelope, profile_id) = service();
    let executor = InMemoryCommandExecutor::default();
    let started = service
        .start_obs_cleanup_scan(
            "main",
            &envelope,
            ObsCleanupScanServiceRequest {
                profile_id,
                location: "s3://bucket/prefix/",
            },
        )
        .unwrap();
    service
        .cancel_obs_cleanup_scan("main", &envelope, started.snapshot.scan_id)
        .unwrap();
    let terminal = service
        .execute_obs_cleanup_scan(
            started.snapshot.scan_id,
            &executor,
            &InMemorySecretProtector::default(),
        )
        .unwrap();

    assert_eq!(terminal.status, ObsCleanupScanStatus::Cancelled);
    assert!(terminal.result.is_none());
    assert!(terminal.error.is_none());
    assert!(executor.plans().is_empty());
    assert!(!service.has_active_tasks().unwrap());
}

#[test]
#[ignore = "legacy obsutil integration fixture; cancellation without an AWS manager remains covered by service tests"]
fn cancellation_reaches_the_running_obsutil_version_probe() {
    let (_temporary, service, envelope, profile_id) = service();
    let service = Arc::new(service);
    let executor = Arc::new(BlockingProbeExecutor::default());
    let started = service
        .start_obs_cleanup_scan(
            "main",
            &envelope,
            ObsCleanupScanServiceRequest {
                profile_id,
                location: "s3://bucket/prefix/",
            },
        )
        .unwrap();
    let worker_service = Arc::clone(&service);
    let worker_executor = Arc::clone(&executor);
    let scan_id = started.snapshot.scan_id;
    let worker = std::thread::spawn(move || {
        worker_service.execute_obs_cleanup_scan(
            scan_id,
            worker_executor.as_ref(),
            &InMemorySecretProtector::default(),
        )
    });

    executor.wait_until_started();
    service
        .cancel_obs_cleanup_scan("main", &envelope, scan_id)
        .unwrap();
    executor.release();
    let terminal = worker.join().unwrap().unwrap();

    assert!(executor.observed_cancelled());
    assert_eq!(terminal.status, ObsCleanupScanStatus::Cancelled);
    assert!(!service.has_active_tasks().unwrap());
}

#[test]
#[ignore = "legacy obsutil integration fixture; AWS cleanup acceptance uses paginated list-objects-v2"]
fn scan_continues_after_one_thousand_pages() {
    let (_temporary, service, envelope, profile_id) = service();
    let executor = InMemoryCommandExecutor::default();
    executor.push_output(CommandOutput {
        exit_code: Some(0),
        stdout_tail: "obsutil version 5.5.12".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    });
    for page in 0..=1_000 {
        let marker = (page < 1_000).then(|| format!("\nNext marker: page-{:04}", page + 1));
        executor.push_output(CommandOutput {
            exit_code: Some(0),
            stdout_tail: format!(
                "Folder list:\nObject list:\n0 s3://bucket/prefix/ordinary-{page}.bin{}",
                marker.unwrap_or_default()
            ),
            stderr_tail: String::new(),
            timed_out: false,
            cancelled: false,
        });
    }

    let result = service
        .scan_obs_cleanup(
            filetools_tauri::service::ObsServiceContext {
                window_label: "main",
                envelope: &envelope,
                executor: &executor,
                protector: &InMemorySecretProtector::default(),
            },
            ObsCleanupScanServiceRequest {
                profile_id,
                location: "s3://bucket/prefix/",
            },
        )
        .unwrap();

    assert!(result.candidates.is_empty());
    let plans = executor.plans();
    assert_eq!(plans.len(), 1_002);
    assert!(plans
        .iter()
        .skip(1)
        .all(|plan| plan.args.contains(&"-limit=1000".into())));
    assert!(plans
        .last()
        .unwrap()
        .args
        .contains(&"-marker=page-1000".into()));
}

#[test]
#[ignore = "legacy obsutil integration fixture; AWS cleanup acceptance uses continuation tokens"]
fn scan_rejects_non_advancing_markers_without_tracking_history() {
    let (_temporary, service, envelope, profile_id) = service();
    let executor = InMemoryCommandExecutor::default();
    executor.push_output(CommandOutput {
        exit_code: Some(0),
        stdout_tail: "obsutil version 5.5.12".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    });
    executor.push_output(CommandOutput {
        exit_code: Some(0),
        stdout_tail:
            "Folder list:\nObject list:\n0 s3://bucket/prefix/first.bin\nNext marker: page-0002"
                .into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    });
    executor.push_output(CommandOutput {
        exit_code: Some(0),
        stdout_tail:
            "Folder list:\nObject list:\n0 s3://bucket/prefix/second.bin\nNext marker: page-0001"
                .into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    });

    let error = service
        .scan_obs_cleanup(
            filetools_tauri::service::ObsServiceContext {
                window_label: "main",
                envelope: &envelope,
                executor: &executor,
                protector: &InMemorySecretProtector::default(),
            },
            ObsCleanupScanServiceRequest {
                profile_id,
                location: "s3://bucket/prefix/",
            },
        )
        .unwrap_err();

    assert!(error
        .to_string()
        .contains("repeated pagination marker or moved backwards"));
    assert_eq!(executor.plans().len(), 3);
}
