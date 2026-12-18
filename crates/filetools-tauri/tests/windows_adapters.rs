use filetools_core::{ProcessTreeControl, SecretProtector};
use filetools_tauri::{DpapiProtector, JobObjectControl};
#[cfg(windows)]
use std::{
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

#[cfg(unix)]
use std::{
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[cfg(not(any(windows, unix)))]
use filetools_core::ErrorCode;

#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{CloseHandle, WAIT_OBJECT_0},
    System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
};

#[cfg(windows)]
#[test]
fn dpapi_round_trip_uses_current_user_scope() {
    let protector = DpapiProtector::new();
    let plaintext = b"filetools-dpapi-round-trip";

    let ciphertext = protector.protect(plaintext).expect("protect plaintext");

    assert_ne!(ciphertext, plaintext);
    assert_eq!(
        protector
            .unprotect(&ciphertext)
            .expect("unprotect ciphertext"),
        plaintext
    );
}

#[cfg(windows)]
#[test]
fn terminate_and_wait_stops_attached_process() {
    let control = JobObjectControl::new().expect("create job control");
    let child = ChildGuard::new(long_running_child());
    let process_id = child.id();

    control
        .attach_kill_on_close(process_id)
        .expect("attach child to job");
    control
        .terminate_and_wait(process_id, Duration::from_secs(5))
        .expect("terminate process job");

    assert!(process_exited(process_id, Duration::from_secs(1)));
}

#[cfg(windows)]
#[test]
fn dropping_control_kills_attached_process() {
    let child = ChildGuard::new(long_running_child());
    let process_id = child.id();

    {
        let control = JobObjectControl::new().expect("create job control");
        control
            .attach_kill_on_close(process_id)
            .expect("attach child to job");
    }

    assert!(process_exited(process_id, Duration::from_secs(5)));
}

#[cfg(windows)]
fn long_running_child() -> std::process::Child {
    Command::new("ping.exe")
        .args(["-n", "120", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn long-running child")
}

#[cfg(windows)]
struct ChildGuard(Child);

#[cfg(windows)]
impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(child)
    }

    fn id(&self) -> u32 {
        self.0.id()
    }
}

#[cfg(windows)]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(windows)]
fn process_exited(process_id: u32, timeout: Duration) -> bool {
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, process_id) };
    if process.is_null() {
        return true;
    }
    let timeout_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
    let wait = unsafe { WaitForSingleObject(process, timeout_ms) };
    unsafe {
        CloseHandle(process);
    }
    wait == WAIT_OBJECT_0
}

#[cfg(not(any(windows, unix)))]
#[test]
fn non_windows_adapters_return_stable_errors() {
    let protector = DpapiProtector::new();

    let protect_error = protector.protect(b"secret").expect_err("DPAPI unsupported");
    assert_eq!(protect_error.code(), ErrorCode::FtSecretUnavailable);
    assert_eq!(
        protect_error.to_string(),
        "secret unavailable: Windows current-user DPAPI is unavailable on this platform"
    );

    let new_error = JobObjectControl::new().expect_err("Job Objects unsupported");
    assert_eq!(new_error.code(), ErrorCode::FtInternalError);
    assert_eq!(
        new_error.to_string(),
        "internal error: Windows Job Objects are unavailable on this platform"
    );

    let attach_error = JobObjectControl::default()
        .attach_kill_on_close(1)
        .expect_err("Job Objects unsupported");
    assert_eq!(attach_error.code(), ErrorCode::FtInternalError);
    assert_eq!(
        attach_error.to_string(),
        "internal error: Windows Job Objects are unavailable on this platform"
    );
}

#[cfg(unix)]
#[test]
fn unix_process_groups_support_termination_and_preserve_dpapi_error() {
    let protector = DpapiProtector::new();
    let error = protector
        .protect(b"secret")
        .expect_err("DPAPI is Windows-only");
    assert_eq!(error.code(), filetools_core::ErrorCode::FtSecretUnavailable);

    let control = JobObjectControl::new().expect("create process-group control");
    let child = long_running_unix_child();
    let process_id = child.id();
    control
        .attach_kill_on_close(process_id)
        .expect("register child process group");
    control
        .terminate_and_wait(process_id, Duration::from_secs(5))
        .expect("terminate process group");
    wait_until_exited(child);
}

#[cfg(unix)]
#[test]
fn dropping_unix_process_control_kills_attached_groups() {
    let child = long_running_unix_child();
    let process_id = child.id();
    {
        let control = JobObjectControl::new().expect("create process-group control");
        control
            .attach_kill_on_close(process_id)
            .expect("register child process group");
    }
    wait_until_exited(child);
}

#[cfg(unix)]
fn long_running_unix_child() -> Child {
    let mut command = Command::new("sh");
    command
        .args(["-c", "sleep 120"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    command.spawn().expect("spawn long-running process")
}

#[cfg(unix)]
fn wait_until_exited(mut child: Child) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if child.try_wait().expect("read child exit status").is_some() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "child process was not terminated"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(windows)]
#[test]
fn job_control_supports_shared_trait_objects() {
    let control: Arc<dyn ProcessTreeControl> =
        Arc::new(JobObjectControl::new().expect("create job control"));

    assert_eq!(Arc::strong_count(&control), 1);
}
