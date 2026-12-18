#![cfg(windows)]

use filetools_core::{
    AwsS3StreamContext, CancellationFlag, CommandActivity, CommandExecutor, CommandOutputProtocol,
    CommandPlan, CommandStreamEvent, NeverCancelled, ProcessTreeControl, Result,
};
use filetools_tauri::process::SystemCommandExecutor;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    thread,
    time::Duration,
};

#[derive(Default)]
struct RecordingProcessTree {
    attached: Mutex<Vec<u32>>,
    terminated: Mutex<Vec<(u32, Duration)>>,
}

impl ProcessTreeControl for RecordingProcessTree {
    fn attach_kill_on_close(&self, process_id: u32) -> Result<()> {
        self.attached.lock().unwrap().push(process_id);
        Ok(())
    }

    fn terminate_and_wait(&self, process_id: u32, timeout: Duration) -> Result<()> {
        self.terminated.lock().unwrap().push((process_id, timeout));
        Ok(())
    }
}

#[test]
fn executes_exact_argv_with_child_only_environment_and_redaction() {
    let _environment_guard = environment_guard();
    let script = ScriptFile::new(
        "param([string]$value)\nwrite-output $value\nwrite-output $env:FILETOOLS_CHILD\nif (Test-Path Env:FILETOOLS_REMOVED) { write-output 'removed-present' } else { write-output 'removed-absent' }\nwrite-error $env:FILETOOLS_SECRET\n",
    );
    let mut plan = script_plan(
        &script,
        &["value with spaces; exit 99"],
        Duration::from_secs(5),
    );
    plan.environment
        .insert("FILETOOLS_CHILD".into(), "child-value".into());
    plan.environment
        .insert("FILETOOLS_SECRET".into(), "super-secret".into());
    plan.environment_remove.insert("FILETOOLS_REMOVED".into());
    plan.sensitive_values.push("super-secret".into());

    std::env::set_var("FILETOOLS_CHILD", "parent-value");
    std::env::set_var("FILETOOLS_REMOVED", "parent-value");
    let output = SystemCommandExecutor::new().execute(&plan, &NeverCancelled);
    assert_eq!(std::env::var("FILETOOLS_CHILD").unwrap(), "parent-value");
    assert_eq!(std::env::var("FILETOOLS_REMOVED").unwrap(), "parent-value");
    std::env::remove_var("FILETOOLS_CHILD");
    std::env::remove_var("FILETOOLS_REMOVED");
    let output = output.unwrap();

    assert_eq!(output.exit_code, Some(0));
    assert!(output.stdout_tail.contains("value with spaces; exit 99"));
    assert!(output.stdout_tail.contains("child-value"));
    assert!(output.stdout_tail.contains("removed-absent"));
    assert!(output.stderr_tail.contains("<redacted>"));
    assert!(!output.stderr_tail.contains("super-secret"));
}

#[test]
fn removes_only_plan_owned_cleanup_files_after_execution() {
    let temporary = tempfile::tempdir().unwrap();
    let cleanup_file = temporary.path().join("aws-config-overlay.ini");
    let preserved_directory = temporary.path().join("not-a-cleanup-file");
    fs::write(&cleanup_file, b"[profile obs]\n").unwrap();
    fs::create_dir(&preserved_directory).unwrap();

    let mut plan = command_plan(
        "[Console]::Out.Write('completed')",
        &[],
        Duration::from_secs(5),
    );
    plan.cleanup_paths = vec![cleanup_file.clone(), preserved_directory.clone()];

    let output = SystemCommandExecutor::new()
        .execute(&plan, &NeverCancelled)
        .unwrap();

    assert_eq!(output.exit_code, Some(0));
    assert!(!cleanup_file.exists());
    assert!(preserved_directory.is_dir());
}

#[test]
fn removes_plan_owned_cleanup_files_when_cancelled_before_spawn() {
    let temporary = tempfile::tempdir().unwrap();
    let cleanup_file = temporary.path().join("cancelled-aws-config-overlay.ini");
    fs::write(&cleanup_file, b"[profile obs]\n").unwrap();
    let mut plan = command_plan(
        "[Console]::Out.Write('must-not-run')",
        &[],
        Duration::from_secs(5),
    );
    plan.cleanup_paths.push(cleanup_file.clone());
    let cancellation = CancellationFlag::default();
    cancellation.cancel();

    let result = SystemCommandExecutor::new().execute(&plan, &cancellation);

    assert!(result.is_err());
    assert!(!cleanup_file.exists());
}

#[test]
fn drains_both_streams_and_keeps_bounded_tails() {
    let executor = SystemCommandExecutor::with_options(
        None,
        32,
        Duration::from_millis(5),
        Duration::from_secs(1),
    );
    let plan = command_plan(
        "1..2000 | ForEach-Object { [Console]::Out.Write('o'); [Console]::Error.Write('e') }; [Console]::Out.Write('stdout-end'); [Console]::Error.Write('stderr-end')",
        &[],
        Duration::from_secs(5),
    );

    let output = executor.execute(&plan, &NeverCancelled).unwrap();

    assert_eq!(output.exit_code, Some(0));
    assert!(output.stdout_tail.len() <= 32);
    assert!(output.stderr_tail.len() <= 32);
    assert!(output.stdout_tail.ends_with("stdout-end"));
    assert!(output.stderr_tail.ends_with("stderr-end"));
}

#[test]
fn aws_stream_items_are_lossless_beyond_the_bounded_channel_capacity() {
    let executor = SystemCommandExecutor::with_options(
        None,
        1024,
        Duration::from_millis(5),
        Duration::from_secs(1),
    );
    let mut plan = command_plan(
        "1..600 | ForEach-Object { [Console]::Out.WriteLine(('upload: D:\\source folder\\file {0}.txt to s3://sample-bucket/target/file {0}.txt' -f $_)) }; [Console]::Out.Write('Completed 1.5 MiB/3.0 MiB (2.0 MiB/s)`r'); [Console]::Error.WriteLine('An error occurred (AccessDenied) when calling the PutObject operation: denied')",
        &[],
        Duration::from_secs(5),
    );
    plan.output_protocol = CommandOutputProtocol::AwsS3(AwsS3StreamContext {
        action: "upload".into(),
        source_root: "D:\\source folder\\".into(),
        destination_root: Some("s3://sample-bucket/target/".into()),
    });
    plan.sensitive_values.push("denied".into());
    let mut events = Vec::new();
    let mut activity = Vec::new();

    let output = executor
        .execute_with_stream_observer(
            &plan,
            &NeverCancelled,
            &mut |event| {
                events.push(event);
                Ok(())
            },
            &mut |current| {
                activity.push(current);
                Ok(())
            },
        )
        .unwrap();

    assert_eq!(output.exit_code, Some(0));
    let items = events
        .iter()
        .filter_map(|event| match event {
            CommandStreamEvent::Item(item) => Some(item),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(items.len(), 600);
    assert_eq!(
        items.first().unwrap().source,
        "D:\\source folder\\file 1.txt"
    );
    assert_eq!(
        items.last().unwrap().destination.as_deref(),
        Some("s3://sample-bucket/target/file 600.txt")
    );
    assert!(events.iter().any(|event| matches!(
        event,
        CommandStreamEvent::Progress(progress)
            if progress.percent_basis_points == Some(5_000)
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        CommandStreamEvent::Diagnostic(diagnostic)
            if diagnostic.code.as_deref() == Some("AccessDenied")
                && diagnostic.message.contains("<redacted>")
                && !diagnostic.message.contains("denied")
    )));
    assert_eq!(
        activity.iter().filter(|current| current.final_pass).count(),
        1
    );
}

#[test]
fn aws_inventory_stream_delivers_a_page_before_exit_and_can_be_cancelled() {
    let mut plan = command_plan(
        r#"[Console]::Out.WriteLine('- Page: ''{"IsTruncated":true,"NextContinuationToken":"next"}'''); [Console]::Out.WriteLine('  ZPageEnd: true'); [Console]::Out.Flush(); Start-Sleep -Seconds 30"#,
        &[],
        Duration::from_secs(5),
    );
    plan.output_protocol = CommandOutputProtocol::AwsS3ApiListPages;
    let cancellation = CancellationFlag::default();
    let executor = SystemCommandExecutor::with_process_tree(Arc::new(
        filetools_tauri::JobObjectControl::new().unwrap(),
    ));
    let mut received = 0;
    let output = executor
        .execute_with_stream_observer(
            &plan,
            &cancellation,
            &mut |event| {
                let CommandStreamEvent::AwsListPage(frame) = event else {
                    panic!("expected an AWS list page");
                };
                let page = filetools_core::decode_aws_list_page(&frame)?;
                assert_eq!(page.next_continuation_token.as_deref(), Some("next"));
                received += 1;
                cancellation.cancel();
                Ok(())
            },
            &mut |_| Ok(()),
        )
        .unwrap();
    assert_eq!(received, 1);
    assert!(output.cancelled);
    assert!(!output.timed_out);
}

#[test]
fn owned_activity_file_growth_extends_the_no_progress_timeout() {
    let activity_path = std::env::temp_dir().join(format!(
        "filetools-process-activity-{}-{}.tmp",
        std::process::id(),
        thread::current().name().unwrap_or("test")
    ));
    fs::write(&activity_path, b"").unwrap();
    let mut plan = activity_fixture_plan(&activity_path, Duration::from_millis(1_500));
    plan.activity_paths.push(activity_path.clone());
    let executor = SystemCommandExecutor::with_options(
        None,
        1024,
        Duration::from_millis(5),
        Duration::from_secs(1),
    );

    let output = executor.execute(&plan, &NeverCancelled).unwrap();
    let _ = fs::remove_file(&activity_path);

    assert_eq!(output.exit_code, Some(0));
    assert!(!output.timed_out);
}

#[test]
fn owned_activity_changes_emit_live_and_single_final_callbacks() {
    let activity_path = std::env::temp_dir().join(format!(
        "filetools-process-observer-{}-{}.tmp",
        std::process::id(),
        thread::current().name().unwrap_or("test")
    ));
    fs::write(&activity_path, b"").unwrap();
    let mut plan = activity_fixture_plan(&activity_path, Duration::from_secs(3));
    plan.activity_paths.push(activity_path.clone());
    let executor = SystemCommandExecutor::with_options(
        None,
        1024,
        Duration::from_millis(5),
        Duration::from_secs(1),
    );
    let mut activity = Vec::new();

    let output = executor
        .execute_with_observers(
            &plan,
            &NeverCancelled,
            &mut |_| Ok(()),
            &mut |current: CommandActivity| {
                activity.push(current);
                Ok(())
            },
        )
        .unwrap();
    let _ = fs::remove_file(&activity_path);

    assert_eq!(output.exit_code, Some(0));
    assert!(activity.iter().any(|current| !current.final_pass));
    assert_eq!(
        activity.iter().filter(|current| current.final_pass).count(),
        1
    );
    assert!(activity.last().is_some_and(|current| current.final_pass));
}

#[test]
fn no_progress_timeout_with_an_observer_still_terminates_the_process_tree() {
    let process_tree = Arc::new(RecordingProcessTree::default());
    let executor = SystemCommandExecutor::with_options(
        Some(process_tree.clone()),
        1024,
        Duration::from_millis(5),
        Duration::from_millis(250),
    );
    let plan = command_plan(
        "Start-Sleep -Milliseconds 150",
        &[],
        Duration::from_millis(30),
    );

    let output = executor
        .execute_with_progress(&plan, &NeverCancelled, &mut |_| Ok(()))
        .unwrap();

    assert!(output.timed_out);
    assert_eq!(process_tree.attached.lock().unwrap().len(), 1);
    assert_eq!(process_tree.terminated.lock().unwrap().len(), 1);
}

#[test]
fn honors_plan_specific_output_capture_limit() {
    let executor = SystemCommandExecutor::with_options(
        None,
        32,
        Duration::from_millis(5),
        Duration::from_secs(1),
    );
    let mut plan = command_plan(
        "[Console]::Out.Write(('x' * 64) + 'stdout-end')",
        &[],
        Duration::from_secs(5),
    );
    plan.output_capture_bytes = Some(128);

    let output = executor.execute(&plan, &NeverCancelled).unwrap();

    assert!(output.stdout_tail.len() > 32);
    assert!(output.stdout_tail.ends_with("stdout-end"));
}

#[test]
fn redacts_secrets_that_cross_the_final_tail_boundary() {
    let executor = SystemCommandExecutor::with_options(
        None,
        8,
        Duration::from_millis(5),
        Duration::from_secs(1),
    );
    let mut plan = command_plan(
        "[Console]::Out.Write('prefix-super-secret-END')",
        &[],
        Duration::from_secs(5),
    );
    plan.sensitive_values.push("super-secret".into());

    let output = executor.execute(&plan, &NeverCancelled).unwrap();

    assert!(output.stdout_tail.len() <= 8);
    assert!(!output.stdout_tail.contains("super-secret"));
    assert!(!output.stdout_tail.contains("secret"));
}

#[test]
fn timeout_terminates_the_injected_process_tree() {
    let process_tree = Arc::new(RecordingProcessTree::default());
    let executor = SystemCommandExecutor::with_options(
        Some(process_tree.clone()),
        1024,
        Duration::from_millis(5),
        Duration::from_millis(250),
    );
    let plan = command_plan(
        "Start-Sleep -Milliseconds 150",
        &[],
        Duration::from_millis(30),
    );

    let output = executor.execute(&plan, &NeverCancelled).unwrap();

    assert!(output.timed_out);
    assert!(!output.cancelled);
    assert_eq!(process_tree.attached.lock().unwrap().len(), 1);
    assert_eq!(
        process_tree.terminated.lock().unwrap().as_slice(),
        &[(
            process_tree.attached.lock().unwrap()[0],
            Duration::from_millis(250)
        )]
    );
}

#[test]
fn cancellation_terminates_the_process_tree() {
    let process_tree = Arc::new(RecordingProcessTree::default());
    let executor = SystemCommandExecutor::with_options(
        Some(process_tree.clone()),
        1024,
        Duration::from_millis(5),
        Duration::from_millis(250),
    );
    let plan = command_plan("Start-Sleep -Milliseconds 150", &[], Duration::from_secs(5));
    let cancellation = CancellationFlag::default();
    let cancellation_trigger = cancellation.clone();
    let trigger = thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
        cancellation_trigger.cancel();
    });

    let output = executor.execute(&plan, &cancellation).unwrap();
    trigger.join().unwrap();

    assert!(output.cancelled);
    assert!(!output.timed_out);
    assert_eq!(process_tree.attached.lock().unwrap().len(), 1);
    assert_eq!(process_tree.terminated.lock().unwrap().len(), 1);
}

// Start the writer directly so the inactivity window exercises file growth independently of PowerShell startup time.
fn activity_fixture_plan(path: &Path, timeout: Duration) -> CommandPlan {
    let mut plan = CommandPlan::new(std::env::current_exe().unwrap(), timeout);
    plan.args = vec!["--exact".into(), "subprocess_activity_writer".into()];
    plan.environment.insert(
        "FILETOOLS_TEST_ACTIVITY_PATH".into(),
        path.to_string_lossy().into_owned(),
    );
    plan
}

#[test]
fn subprocess_activity_writer() {
    use std::io::Write;
    let Some(path) = std::env::var_os("FILETOOLS_TEST_ACTIVITY_PATH") else {
        return;
    };
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    for _ in 0..25 {
        file.write_all(b"x").unwrap();
        thread::sleep(Duration::from_millis(80));
    }
}

fn command_plan(script: &str, args: &[&str], timeout: Duration) -> CommandPlan {
    let mut plan = CommandPlan::new("powershell.exe", timeout);
    plan.args = vec![
        "-NoLogo".into(),
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-Command".into(),
        script.into(),
    ];
    plan.args
        .extend(args.iter().map(|value| (*value).to_string()));
    plan
}

fn script_plan(script: &ScriptFile, args: &[&str], timeout: Duration) -> CommandPlan {
    let mut plan = CommandPlan::new("powershell.exe", timeout);
    plan.args = vec![
        "-NoLogo".into(),
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-File".into(),
        script.path().to_string_lossy().into_owned(),
    ];
    plan.args
        .extend(args.iter().map(|value| (*value).to_string()));
    plan
}

fn environment_guard() -> MutexGuard<'static, ()> {
    static ENVIRONMENT: OnceLock<Mutex<()>> = OnceLock::new();
    ENVIRONMENT.get_or_init(|| Mutex::new(())).lock().unwrap()
}

struct ScriptFile(PathBuf);

impl ScriptFile {
    fn new(contents: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "filetools-process-executor-{}-{}.ps1",
            std::process::id(),
            thread::current().name().unwrap_or("test")
        ));
        fs::write(&path, contents).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScriptFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
