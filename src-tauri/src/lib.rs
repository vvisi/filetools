use filetools_core::{FileToolsError, NotificationSink};
#[cfg(windows)]
use filetools_core::{LegacyResetRequest, LegacyResetService};
use filetools_tauri::{
    process::SystemCommandExecutor, AdapterConfig, AdapterService, AwsCliManagerConfig,
    JobObjectControl, PlatformSecretProtector, RuntimeState,
};
use std::sync::Arc;
use std::thread;
#[cfg(windows)]
use std::{env, path::PathBuf};
use tauri::{plugin::PermissionState, AppHandle, Emitter, Manager, WindowEvent};
use tauri_plugin_notification::NotificationExt;

#[derive(Clone)]
struct TauriNotificationSink(AppHandle);

impl NotificationSink for TauriNotificationSink {
    fn notify(&self, title: &str, body: &str) -> filetools_core::Result<()> {
        if self
            .0
            .notification()
            .permission_state()
            .map_err(notification_error)?
            != PermissionState::Granted
        {
            return Ok(());
        }
        self.0
            .notification()
            .builder()
            .title(title)
            .body(body)
            .show()
            .map_err(notification_error)
    }
}

fn notification_error(error: tauri_plugin_notification::Error) -> FileToolsError {
    FileToolsError::Internal(format!("show desktop notification: {error}"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .manage(filetools_tauri::updates::UpdateState::default())
        .plugin(tauri_plugin_single_instance::init(
            |app, _arguments, _cwd| {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.unminimize();
                    let _ = window.set_focus();
                }
            },
        ))
        .setup(|app| {
            let app_data = app.path().app_local_data_dir()?;
            std::fs::create_dir_all(&app_data)?;
            #[cfg(windows)]
            reset_legacy_data(&app_data)?;
            let database_path = app_data.join("filetools-v2.db");
            #[cfg(windows)]
            let manager_config = {
                let bundled_root = app.path().resource_dir()?.join("aws-cli");
                let bundled_root = if bundled_root.join("installer-manifest.json").is_file() {
                    bundled_root
                } else {
                    env::current_dir()?
                        .join("release")
                        .join("aws-cli")
                        .join("windows-x86_64")
                };
                AwsCliManagerConfig::bundled(bundled_root)
            };
            #[cfg(unix)]
            let manager_config = AwsCliManagerConfig::external();
            let service = Arc::new(AdapterService::open(
                AdapterConfig::new(database_path).with_aws_cli_manager(manager_config),
            )?);
            let process_tree = Arc::new(JobObjectControl::new()?);
            let executor = Arc::new(SystemCommandExecutor::with_process_tree(process_tree));
            let installer_executor = Arc::new(SystemCommandExecutor::new());
            let notifications: Arc<dyn NotificationSink> =
                Arc::new(TauriNotificationSink(app.handle().clone()));
            app.manage(RuntimeState {
                service: Arc::clone(&service),
                executor: Arc::clone(&executor),
                installer_executor: Arc::clone(&installer_executor),
                protector: Arc::new(PlatformSecretProtector::default()),
                notifications,
            });
            spawn_aws_cli_startup_ensure(service, executor, installer_executor);
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<RuntimeState>();
                match state.service.has_active_tasks() {
                    Ok(true) | Err(_) => {
                        api.prevent_close();
                        let _ = window.emit("filetools://close-requested", ());
                    }
                    Ok(false) => {
                        let updates = window.state::<filetools_tauri::updates::UpdateState>();
                        if updates.install_on_exit(&state.service).is_err() {
                            api.prevent_close();
                            let _ = window.emit("filetools://update-failed", ());
                            return;
                        }
                        let _ = state.service.begin_shutdown();
                    }
                }
            }
        })
        .invoke_handler(filetools_tauri::invoke_handler());

    builder
        .run(tauri::generate_context!())
        .expect("FileTools Tauri runtime failed");
}

/// Run the same idempotent AWS CLI readiness check used by the NSIS hook for
/// portable and already-installed application starts.  The worker is
/// deliberately detached from Tauri setup: an unavailable/tampered MSI or a
/// transient installer failure is logged for diagnostics, while local-only
/// pages still open and OBS operations remain fail-closed until retry.
fn spawn_aws_cli_startup_ensure(
    service: Arc<AdapterService>,
    executor: Arc<SystemCommandExecutor>,
    installer_executor: Arc<SystemCommandExecutor>,
) {
    let worker = thread::Builder::new()
        .name("filetools-aws-cli-startup".into())
        .spawn(move || {
            if let Err(error) = service
                .ensure_aws_cli_ready_on_startup(executor.as_ref(), installer_executor.as_ref())
            {
                eprintln!("FileTools AWS CLI startup readiness failed: {error}");
            }
        });
    if let Err(error) = worker {
        eprintln!("FileTools AWS CLI startup readiness worker failed to start: {error}");
    }
}

/// Run the private NSIS/portable bootstrap without creating a Tauri window or
/// opening the application database. The command returns a stable non-zero
/// code on any manifest, signature, installer, or post-install probe failure;
/// the NSIS hook uses that code to abort installation rather than leaving OBS
/// operations in a partially initialized state.
#[cfg(windows)]
pub fn bootstrap_aws_cli() -> i32 {
    match bootstrap_aws_cli_inner() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("FileTools AWS CLI bootstrap failed: {error}");
            78
        }
    }
}

#[cfg(windows)]
fn bootstrap_aws_cli_inner() -> Result<(), Box<dyn std::error::Error>> {
    let executable = env::current_exe()?;
    let executable_dir = executable
        .parent()
        .ok_or("FileTools executable has no parent directory")?;
    let candidates = [
        executable_dir.join("resources").join("aws-cli"),
        executable_dir.join("aws-cli"),
        env::current_dir()?
            .join("release")
            .join("aws-cli")
            .join("windows-x86_64"),
    ];
    let bundled_root = candidates
        .into_iter()
        .find(|path| path.join("installer-manifest.json").is_file())
        .ok_or("bundled AWS CLI installer manifest was not found")?;
    let manager = filetools_tauri::AwsCliManager::new(AwsCliManagerConfig::bundled(bundled_root))?;
    let executor = SystemCommandExecutor::new();
    manager.ensure_ready(
        filetools_core::AwsCliSourceMode::Managed,
        None,
        &executor,
        &executor,
    )?;
    Ok(())
}

#[cfg(windows)]
fn reset_legacy_data(app_data: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let local_app_data = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or("LOCALAPPDATA is unavailable")?;
    let user_profile = env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .ok_or("USERPROFILE is unavailable")?;
    let workspace = env::current_dir()?;
    let request = LegacyResetRequest {
        local_app_data,
        user_profile,
        workspace,
        data_dir_override: env::var_os("FILETOOLS_DATA_DIR").map(PathBuf::from),
        completion_marker: app_data.join("legacy-reset-v1.marker"),
    };
    LegacyResetService::execute(&request)?;
    Ok(())
}
