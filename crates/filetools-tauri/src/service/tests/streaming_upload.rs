use super::*;

enum AfterFirst {
    Continue,
    Cancel(filetools_core::CancellationFlag),
    DiskFull,
}

// The first probe admits the transfer. Hold the first inventory batch
// until the task has committed a real item, not just CLI progress text.
struct HoldFirstBatch {
    calls: AtomicUsize,
    store: Arc<SqliteStore>,
    task: Uuid,
    after_first: AfterFirst,
}
impl DiskSpaceProbe for HoldFirstBatch {
    fn available_bytes(&self, _: &Path) -> Result<Option<u64>> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 1 {
            let start = Instant::now();
            loop {
                let records = self
                    .store
                    .records_page(self.task, 0, 1, Some("transfer_item"))?;
                if let Some(first) = records.items.first() {
                    assert_eq!(first.data["status"], "succeeded");
                    assert_eq!(first.data["bytes"], 3);
                    let task = self.store.task(self.task)?.unwrap();
                    assert_eq!(task.status, TaskStatus::Running);
                    assert!(task.statistics.processed > 0 && task.statistics.bytes >= 3);
                    match &self.after_first {
                        AfterFirst::Continue => (),
                        AfterFirst::Cancel(flag) => flag.cancel(),
                        AfterFirst::DiskFull => return Ok(Some(0)),
                    }
                    break;
                }
                if start.elapsed() > Duration::from_secs(5) {
                    return Err(FileToolsError::Timeout(
                        "upload waited for inventory".into(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        Ok(Some(u64::MAX))
    }
}

#[test]
fn recursive_upload_persists_results_while_the_directory_scan_is_blocked() {
    for operation in [OperationKind::Copy, OperationKind::Sync] {
        let (temporary, mut service, protector, profile_id, executable) =
            managed_aws_sync_service();
        let request = local_to_obs_recursive_request(&temporary, profile_id, operation);
        let source = local_location(request.source.as_ref()).unwrap().path();
        let upload = |relative: &str| {
            CommandStreamEvent::Item(filetools_core::CommandItem {
                action: "upload".into(),
                source: external_local_path_text(&source.join(relative)),
                destination: Some(format!("s3://bucket/archive/{relative}")),
            })
        };
        let mut events = vec![upload("one.txt")];
        for n in 0..128 {
            let relative = format!("目录 {n}/tiny.txt");
            fs::create_dir(source.join(format!("目录 {n}"))).unwrap();
            fs::write(source.join(&relative), b"x").unwrap();
            events.push(upload(&relative));
        }
        let executor = AwsStreamCommandExecutor::successful(events);
        let id = persist_bound_aws_task(&service, request, &executable, 0, 0);
        let mut task = service.store.task(id).unwrap().unwrap();
        clear_aws_sync_preflight_binding(&mut task.request);
        service.store.save_task(&task, &BTreeSet::new()).unwrap();
        let probe = Arc::new(HoldFirstBatch {
            calls: AtomicUsize::new(0),
            store: service.store.clone(),
            task: id,
            after_first: AfterFirst::Continue,
        });
        service.config.disk_space_probe = probe.clone();

        let summary = service.execute_task(id, &executor, &protector).unwrap();
        assert_eq!(summary.status, TaskStatus::Succeeded, "{:?}", summary.error);
        assert!(
            probe.calls.load(Ordering::SeqCst) >= 3,
            "expected multiple scan batches"
        );
        assert_eq!(executor.plans().len(), 1);
        let stats = summary.statistics;
        assert_eq!(
            (stats.discovered, stats.processed, stats.copied),
            (129, 129, 129)
        );
        assert_eq!((stats.bytes, stats.total_bytes), (131, 131));
        assert_eq!(
            service
                .store
                .records_page(id, 0, 200, Some("transfer_item"))
                .unwrap()
                .items
                .len(),
            129
        );
    }
}

#[test]
fn recursive_upload_stops_the_command_on_scan_error_or_cancellation() {
    struct WaitingUpload {
        item: filetools_core::CommandItem,
        stopped: AtomicBool,
    }
    impl CommandExecutor for WaitingUpload {
        fn execute(&self, _: &CommandPlan, _: &dyn Cancellation) -> Result<CommandOutput> {
            unreachable!()
        }
        fn execute_with_stream_observer(
            &self,
            _: &CommandPlan,
            cancellation: &dyn Cancellation,
            send: &mut dyn FnMut(CommandStreamEvent) -> Result<()>,
            _: &mut dyn FnMut(CommandActivity) -> Result<()>,
        ) -> Result<CommandOutput> {
            send(CommandStreamEvent::Item(self.item.clone()))?;
            let start = Instant::now();
            while !cancellation.is_cancelled() && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(5));
            }
            self.stopped
                .store(cancellation.is_cancelled(), Ordering::SeqCst);
            Err(FileToolsError::Cancelled)
        }
    }
    for cancel in [false, true] {
        let (temporary, mut service, protector, profile, executable) = managed_aws_sync_service();
        let request = local_to_obs_recursive_request(&temporary, profile, OperationKind::Copy);
        let source = local_location(request.source.as_ref()).unwrap().path();
        let executor = WaitingUpload {
            item: filetools_core::CommandItem {
                action: "upload".into(),
                source: external_local_path_text(&source.join("one.txt")),
                destination: Some("s3://bucket/archive/one.txt".into()),
            },
            stopped: AtomicBool::new(false),
        };
        let id = persist_bound_aws_task(&service, request, &executable, 0, 0);
        service.config.disk_space_probe = Arc::new(HoldFirstBatch {
            calls: AtomicUsize::new(0),
            task: id,
            store: service.store.clone(),
            after_first: if cancel {
                AfterFirst::Cancel(service.cancellations.lock()[&id].clone())
            } else {
                AfterFirst::DiskFull
            },
        });
        let summary = service.execute_task(id, &executor, &protector).unwrap();
        assert!(executor.stopped.load(Ordering::SeqCst));
        assert!(!service.has_active_tasks().unwrap());
        assert_eq!(summary.statistics.copied, 1);
        if cancel {
            assert_eq!(summary.status, TaskStatus::Cancelled);
        } else {
            assert_eq!(summary.status, TaskStatus::Failed);
            assert_eq!(summary.error.unwrap().code, "FT_INSUFFICIENT_STORAGE");
        }
    }
}
