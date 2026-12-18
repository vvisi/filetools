use crate::aws_cli_manager::AwsCliToolStatus;
use crate::{
    process::SystemCommandExecutor,
    service::{
        completion_notification, should_notify_completion, AdapterService, AwsCliProfileValidation,
        BootstrapResponse, CreateTaskRequest, EventSink, EventSubscription,
        ObsBrowseServiceRequest, ObsCleanupScanServiceRequest, ObsCleanupScanSink,
        ObsCleanupScanSubscription, ObsIntegrityScanServiceRequest, ObsIntegrityScanSink,
        ObsIntegrityScanSubscription, ObsServiceContext, ObsSplitScanServiceRequest, PageQuery,
        SessionEnvelope,
    },
    windows::{select_local_path as show_local_path_dialog, LocalPathSelectionMode},
};
use filetools_core::{
    AppSettings, ConcurrencyOverrides, ErrorCode, ExportFormat, ExportSection, FileToolsError,
    LocalOperationOutcome, ManagedCredentials, NotificationSink, ObsBrowseResult,
    ObsCleanupScanSnapshot, ObsIntegrityScanSnapshot, ObsProfile, ObsResourceProperties,
    ObsSplitScanResult, Preflight, RetentionResult, TaskEvent, TaskPage, TaskRecord, TaskRequest,
    TaskSummary,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tauri::{ipc::Channel, AppHandle, State, WebviewWindow};
use uuid::Uuid;

#[derive(Clone)]
pub struct RuntimeState {
    pub service: Arc<AdapterService>,
    pub executor: Arc<SystemCommandExecutor>,
    pub installer_executor: Arc<SystemCommandExecutor>,
    pub protector: Arc<crate::secrets::PlatformSecretProtector>,
    pub notifications: Arc<dyn NotificationSink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl From<FileToolsError> for CommandError {
    fn from(error: FileToolsError) -> Self {
        let code = error.code();
        Self {
            code: code.as_str().into(),
            message: error.to_string(),
            retryable: matches!(
                code,
                ErrorCode::FtTimeout
                    | ErrorCode::FtTaskQueueFull
                    | ErrorCode::FtInsufficientStorage
                    | ErrorCode::FtObsServiceError
                    | ErrorCode::FtAwsCliInstallFailed
            ),
        }
    }
}

pub type CommandResult<T> = std::result::Result<T, CommandError>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    pub status: &'static str,
    pub schema_version: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitiesResponse {
    pub platform: &'static str,
    pub windows_v1: bool,
    pub supports_local: bool,
    pub supports_obs: bool,
    pub supports_cleanup: bool,
    pub supports_json_export: bool,
    pub supports_csv_export: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightCommandRequest {
    pub session: SessionEnvelope,
    pub request: TaskRequest,
    #[serde(default)]
    pub concurrency: ConcurrencyOverrides,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmCommandRequest {
    pub session: SessionEnvelope,
    pub preflight_id: Uuid,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCommandRequest {
    pub session: SessionEnvelope,
    pub preflight_id: Uuid,
    pub confirmation_token: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCommandRequest {
    pub session: SessionEnvelope,
    pub task_id: Uuid,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRecordCommandRequest {
    pub session: SessionEnvelope,
    pub task_id: Uuid,
    pub record_id: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsubscribeCommandRequest {
    pub session: SessionEnvelope,
    pub task_id: Uuid,
    pub subscription_id: Uuid,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileCommandRequest {
    pub session: SessionEnvelope,
    pub profile_id: Uuid,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListTasksRequest {
    pub session: SessionEnvelope,
    #[serde(default = "default_task_limit")]
    pub limit: usize,
    #[serde(default)]
    pub filter: Option<filetools_core::persistence::TaskListFilter>,
}

const fn default_task_limit() -> usize {
    100
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageCommandRequest {
    pub session: SessionEnvelope,
    pub task_id: Uuid,
    #[serde(default)]
    pub after: i64,
    #[serde(default = "default_task_limit")]
    pub limit: usize,
    pub kind: Option<String>,
    #[serde(default)]
    pub failed: bool,
    #[serde(default)]
    pub retryable: bool,
}

impl PageCommandRequest {
    fn query(&self) -> PageQuery {
        PageQuery {
            task_id: self.task_id,
            after: self.after,
            limit: self.limit,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportCommandRequest {
    pub session: SessionEnvelope,
    pub task_id: Uuid,
    #[serde(default)]
    pub after: i64,
    #[serde(default = "default_task_limit")]
    pub limit: usize,
    pub section: ExportSection,
    pub format: ExportFormat,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSettingsRequest {
    pub session: SessionEnvelope,
    pub settings: AppSettings,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveProfileRequest {
    pub session: SessionEnvelope,
    pub profile: ObsProfile,
    pub credentials: Option<ManagedCredentials>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalBrowseRequest {
    pub session: SessionEnvelope,
    pub root: String,
    pub path: String,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default = "default_browse_limit")]
    pub limit: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalPathSelectionRequest {
    pub session: SessionEnvelope,
    pub mode: String,
}

const fn default_browse_limit() -> usize {
    500
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsBrowseRequest {
    pub session: SessionEnvelope,
    pub profile_id: Uuid,
    pub location: String,
    pub marker: Option<String>,
    #[serde(default = "default_browse_limit")]
    pub limit: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartObsCleanupScanRequest {
    pub session: SessionEnvelope,
    pub profile_id: Uuid,
    pub location: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsCleanupScanIdRequest {
    pub session: SessionEnvelope,
    pub scan_id: Uuid,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsCleanupScanSubscriptionRequest {
    pub session: SessionEnvelope,
    pub scan_id: Uuid,
    pub subscription_id: Uuid,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartObsIntegrityScanRequest {
    pub session: SessionEnvelope,
    pub profile_id: Uuid,
    pub location: String,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsIntegrityScanIdRequest {
    pub session: SessionEnvelope,
    pub scan_id: Uuid,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsIntegrityScanSubscriptionRequest {
    pub session: SessionEnvelope,
    pub scan_id: Uuid,
    pub subscription_id: Uuid,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportObsIntegrityScanRequest {
    pub session: SessionEnvelope,
    pub scan_id: Uuid,
    pub format: ExportFormat,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsResourcePropertiesRequest {
    pub session: SessionEnvelope,
    pub profile_id: Uuid,
    pub location: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsSplitScanRequest {
    pub session: SessionEnvelope,
    pub profile_id: Uuid,
    pub location: String,
    pub max_files: usize,
    pub folder_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseDecision {
    pub has_active_tasks: bool,
}

struct ChannelSink(Channel<TaskEvent>);

impl EventSink for ChannelSink {
    fn send(&self, event: TaskEvent) -> filetools_core::Result<()> {
        self.0.send(event).map_err(|error| {
            FileToolsError::Internal(format!("task event channel closed: {error}"))
        })
    }
}

struct ObsCleanupScanChannelSink(Channel<ObsCleanupScanSnapshot>);

impl ObsCleanupScanSink for ObsCleanupScanChannelSink {
    fn send(&self, snapshot: ObsCleanupScanSnapshot) -> filetools_core::Result<()> {
        self.0.send(snapshot).map_err(|error| {
            FileToolsError::Internal(format!("OBS cleanup scan channel closed: {error}"))
        })
    }
}

struct ObsIntegrityScanChannelSink(Channel<ObsIntegrityScanSnapshot>);

impl ObsIntegrityScanSink for ObsIntegrityScanChannelSink {
    fn send(&self, snapshot: ObsIntegrityScanSnapshot) -> filetools_core::Result<()> {
        self.0.send(snapshot).map_err(|error| {
            FileToolsError::Internal(format!("OBS integrity scan channel closed: {error}"))
        })
    }
}

fn window_label(window: &WebviewWindow) -> &str {
    window.label()
}

async fn run_blocking<T: Send + 'static>(
    operation: &'static str,
    job: impl FnOnce() -> filetools_core::Result<T> + Send + 'static,
) -> CommandResult<T> {
    tauri::async_runtime::spawn_blocking(job)
        .await
        .map_err(|error| {
            CommandError::from(FileToolsError::Internal(format!(
                "{operation} blocking worker failed: {error}"
            )))
        })?
        .map_err(Into::into)
}

#[tauri::command]
pub fn health() -> HealthResponse {
    HealthResponse {
        status: "ok",
        schema_version: filetools_core::DOMAIN_SCHEMA_VERSION,
    }
}

#[tauri::command]
pub fn bootstrap_session(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
) -> CommandResult<BootstrapResponse> {
    state
        .service
        .bootstrap(window_label(&window))
        .map_err(Into::into)
}

#[tauri::command]
pub fn get_capabilities(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    session: SessionEnvelope,
) -> CommandResult<CapabilitiesResponse> {
    state
        .service
        .authenticate(window_label(&window), &session)?;
    Ok(CapabilitiesResponse {
        platform: std::env::consts::OS,
        windows_v1: cfg!(windows),
        supports_local: true,
        supports_obs: true,
        supports_cleanup: true,
        supports_json_export: true,
        supports_csv_export: true,
    })
}

#[tauri::command]
pub async fn get_settings(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    session: SessionEnvelope,
) -> CommandResult<AppSettings> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("get settings", move || {
        service.settings(&window_label, &session)
    })
    .await
}

#[tauri::command]
pub async fn save_settings(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: SaveSettingsRequest,
) -> CommandResult<()> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("save settings", move || {
        service.save_settings(&window_label, &payload.session, &payload.settings)
    })
    .await
}

#[tauri::command]
pub async fn get_aws_cli_status(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    session: SessionEnvelope,
) -> CommandResult<AwsCliToolStatus> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let window_label = window_label(&window).to_string();
    run_blocking("get AWS CLI status", move || {
        service.aws_cli_status(&window_label, &session, executor.as_ref())
    })
    .await
}

#[tauri::command]
pub async fn ensure_aws_cli_ready(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    session: SessionEnvelope,
) -> CommandResult<AwsCliToolStatus> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let installer_executor = Arc::clone(&state.installer_executor);
    let window_label = window_label(&window).to_string();
    run_blocking("ensure AWS CLI ready", move || {
        service.ensure_aws_cli_ready(
            &window_label,
            &session,
            executor.as_ref(),
            installer_executor.as_ref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn validate_obs_profile_readonly(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ProfileCommandRequest,
) -> CommandResult<AwsCliProfileValidation> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let protector = Arc::clone(&state.protector);
    let window_label = window_label(&window).to_string();
    run_blocking("validate OBS profile", move || {
        service.validate_obs_profile_readonly(
            ObsServiceContext {
                window_label: &window_label,
                envelope: &payload.session,
                executor: executor.as_ref(),
                protector: protector.as_ref(),
            },
            payload.profile_id,
        )
    })
    .await
}

#[tauri::command]
pub async fn list_profiles(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    session: SessionEnvelope,
) -> CommandResult<Vec<ObsProfile>> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("list profiles", move || {
        service.profiles(&window_label, &session)
    })
    .await
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AwsSharedProfileNamesRequest {
    pub session: SessionEnvelope,
    pub config_path: Option<String>,
    pub credentials_path: Option<String>,
}

#[tauri::command]
pub async fn list_aws_shared_profiles(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: AwsSharedProfileNamesRequest,
) -> CommandResult<Vec<String>> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let window_label = window_label(&window).to_string();
    run_blocking("list AWS shared profiles", move || {
        service.aws_shared_profile_names(
            &window_label,
            &payload.session,
            payload.config_path.as_deref(),
            payload.credentials_path.as_deref(),
            executor.as_ref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn save_profile(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: SaveProfileRequest,
) -> CommandResult<()> {
    let service = Arc::clone(&state.service);
    let protector = Arc::clone(&state.protector);
    let window_label = window_label(&window).to_string();
    run_blocking("save profile", move || {
        match (&payload.profile.kind, payload.credentials.as_ref()) {
            // External `.obsutilconfig` profiles are migration/history input
            // only.  Accepting them here would let a new write recreate an
            // executable legacy profile, bypassing the AWS shared-profile
            // remediation flow.
            (filetools_core::ProfileKind::ExternalConfig { .. }, _) => {
                Err(FileToolsError::AwsCliIncompatible(
                    "旧 .obsutilconfig profile 只能迁移读取，请选择 AWS profile 后保存".into(),
                ))
            }
            (filetools_core::ProfileKind::ManagedWindowsSecret { .. }, Some(credentials)) => {
                service.save_managed_profile(
                    &window_label,
                    &payload.session,
                    &payload.profile,
                    credentials,
                    protector.as_ref(),
                )
            }
            (filetools_core::ProfileKind::ManagedSecret { .. }, Some(credentials)) => service
                .save_managed_profile(
                    &window_label,
                    &payload.session,
                    &payload.profile,
                    credentials,
                    protector.as_ref(),
                ),
            (filetools_core::ProfileKind::AwsSharedProfile, None) => {
                service.save_aws_shared_profile(&window_label, &payload.session, &payload.profile)
            }
            (filetools_core::ProfileKind::LegacyProfileSelectionRequired { .. }, _) => Err(
                FileToolsError::AwsCliIncompatible("请选择 AWS profile 后再保存".into()),
            ),
            (filetools_core::ProfileKind::Environment, _) => Err(FileToolsError::BadRequest(
                "environment profiles are discovered at runtime and cannot be saved".into(),
            )),
            _ => Err(FileToolsError::BadRequest(
                "profile kind and credentials do not match".into(),
            )),
        }
    })
    .await
}

#[tauri::command]
pub async fn delete_profile(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ProfileCommandRequest,
) -> CommandResult<()> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("delete profile", move || {
        service.delete_profile(&window_label, &payload.session, payload.profile_id)
    })
    .await
}

#[derive(Debug, Deserialize)]
pub struct UploadSelection {
    pub session: SessionEnvelope,
    pub paths: Vec<std::path::PathBuf>,
}

#[tauri::command]
pub async fn inspect_upload_sources(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: UploadSelection,
) -> CommandResult<Vec<crate::drag::UploadSource>> {
    state
        .service
        .authenticate(window_label(&window), &payload.session)?;
    run_blocking("inspect upload sources", move || {
        crate::drag::inspect_sources(payload.paths)
    })
    .await
}

#[tauri::command]
pub async fn resolve_download_drop(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    session: SessionEnvelope,
) -> CommandResult<Option<std::path::PathBuf>> {
    use tauri::Manager;
    state
        .service
        .authenticate(window_label(&window), &session)?;
    let desktop = window.path().desktop_dir().ok();
    run_blocking("resolve download folder", move || {
        Ok(crate::drag::download_directory(desktop.as_deref()))
    })
    .await
}

#[tauri::command]
pub async fn select_local_path(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: LocalPathSelectionRequest,
) -> CommandResult<Option<String>> {
    state
        .service
        .authenticate(window_label(&window), &payload.session)?;
    let mode = LocalPathSelectionMode::parse(&payload.mode)?;

    #[cfg(windows)]
    let owner_window = window
        .hwnd()
        .map_err(|error| FileToolsError::Internal(format!("read main window handle: {error}")))?
        .0 as usize;
    #[cfg(not(windows))]
    let owner_window = 0;

    tauri::async_runtime::spawn_blocking(move || show_local_path_dialog(owner_window, mode))
        .await
        .map_err(|error| FileToolsError::Internal(format!("native path dialog failed: {error}")))?
        .map_err(Into::into)
}

#[tauri::command]
pub async fn browse_local(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: LocalBrowseRequest,
) -> CommandResult<LocalOperationOutcome> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("browse local", move || {
        service.browse_local(
            &window_label,
            &payload.session,
            payload.root,
            payload.path,
            payload.recursive,
            payload.limit,
        )
    })
    .await
}

#[tauri::command]
pub async fn browse_obs(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsBrowseRequest,
) -> CommandResult<ObsBrowseResult> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let protector = Arc::clone(&state.protector);
    let window_label = window_label(&window).to_string();
    run_blocking("browse OBS", move || {
        service.browse_obs(
            ObsServiceContext {
                window_label: &window_label,
                envelope: &payload.session,
                executor: executor.as_ref(),
                protector: protector.as_ref(),
            },
            ObsBrowseServiceRequest {
                profile_id: payload.profile_id,
                location: &payload.location,
                marker: payload.marker.as_deref(),
                limit: payload.limit,
            },
        )
    })
    .await
}

#[tauri::command]
pub async fn scan_obs_split(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsSplitScanRequest,
) -> CommandResult<ObsSplitScanResult> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let protector = Arc::clone(&state.protector);
    let window_label = window_label(&window).to_string();
    run_blocking("scan OBS split", move || {
        service.scan_obs_split(
            ObsServiceContext {
                window_label: &window_label,
                envelope: &payload.session,
                executor: executor.as_ref(),
                protector: protector.as_ref(),
            },
            ObsSplitScanServiceRequest {
                profile_id: payload.profile_id,
                location: &payload.location,
                max_files: payload.max_files,
                folder_prefix: payload.folder_prefix.as_deref(),
            },
        )
    })
    .await
}

#[tauri::command]
pub async fn get_obs_resource_properties(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsResourcePropertiesRequest,
) -> CommandResult<ObsResourceProperties> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("get OBS resource properties", move || {
        service.obs_resource_properties(
            &window_label,
            &payload.session,
            payload.profile_id,
            &payload.location,
        )
    })
    .await
}

#[tauri::command]
pub fn start_obs_cleanup_scan(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: StartObsCleanupScanRequest,
) -> CommandResult<ObsCleanupScanSnapshot> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let protector = Arc::clone(&state.protector);
    let window_label = window_label(&window).to_string();
    let outcome = service.start_obs_cleanup_scan(
        &window_label,
        &payload.session,
        ObsCleanupScanServiceRequest {
            profile_id: payload.profile_id,
            location: &payload.location,
        },
    )?;
    let snapshot = outcome.snapshot;
    if outcome.start_worker {
        let scan_id = snapshot.scan_id;
        let worker_service = Arc::clone(&service);
        if let Err(error) = std::thread::Builder::new()
            .name(format!("filetools-cleanup-scan-{scan_id}"))
            .spawn(move || {
                let _ = worker_service.execute_obs_cleanup_scan(
                    scan_id,
                    executor.as_ref(),
                    protector.as_ref(),
                );
            })
        {
            let message = format!("spawn OBS cleanup scan worker: {error}");
            let _ = service
                .fail_obs_cleanup_scan_worker(scan_id, FileToolsError::Internal(message.clone()));
            return Err(CommandError::from(FileToolsError::Internal(message)));
        }
    }
    Ok(snapshot)
}

#[tauri::command]
pub fn get_obs_cleanup_scan(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsCleanupScanIdRequest,
) -> CommandResult<ObsCleanupScanSnapshot> {
    state
        .service
        .get_obs_cleanup_scan(window_label(&window), &payload.session, payload.scan_id)
        .map_err(Into::into)
}

#[tauri::command]
pub fn cancel_obs_cleanup_scan(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsCleanupScanIdRequest,
) -> CommandResult<ObsCleanupScanSnapshot> {
    state
        .service
        .cancel_obs_cleanup_scan(window_label(&window), &payload.session, payload.scan_id)
        .map_err(Into::into)
}

#[tauri::command]
pub fn subscribe_obs_cleanup_scan(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsCleanupScanIdRequest,
    on_event: Channel<ObsCleanupScanSnapshot>,
) -> CommandResult<ObsCleanupScanSubscription> {
    state
        .service
        .subscribe_obs_cleanup_scan(
            window_label(&window),
            &payload.session,
            payload.scan_id,
            Arc::new(ObsCleanupScanChannelSink(on_event)),
        )
        .map_err(Into::into)
}

#[tauri::command]
pub fn unsubscribe_obs_cleanup_scan(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsCleanupScanSubscriptionRequest,
) -> CommandResult<()> {
    state
        .service
        .unsubscribe_obs_cleanup_scan(
            window_label(&window),
            &payload.session,
            ObsCleanupScanSubscription {
                scan_id: payload.scan_id,
                subscription_id: payload.subscription_id,
            },
        )
        .map_err(Into::into)
}

#[tauri::command]
pub async fn preflight_obs_cleanup_scan_task(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsCleanupScanIdRequest,
) -> CommandResult<Preflight> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let window_label = window_label(&window).to_string();
    run_blocking("preflight OBS cleanup scan task", move || {
        service.preflight_obs_cleanup_scan_task(
            &window_label,
            &payload.session,
            payload.scan_id,
            executor.as_ref(),
        )
    })
    .await
}

#[tauri::command]
pub fn start_obs_integrity_scan(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: StartObsIntegrityScanRequest,
) -> CommandResult<ObsIntegrityScanSnapshot> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let protector = Arc::clone(&state.protector);
    let window_label = window_label(&window).to_string();
    let outcome = service.start_obs_integrity_scan(
        &window_label,
        &payload.session,
        ObsIntegrityScanServiceRequest {
            profile_id: payload.profile_id,
            location: &payload.location,
            force: payload.force,
        },
    )?;
    let snapshot = outcome.snapshot;
    if outcome.start_worker {
        let scan_id = snapshot.scan_id;
        let worker_service = Arc::clone(&service);
        if let Err(error) = std::thread::Builder::new()
            .name(format!("filetools-integrity-scan-{scan_id}"))
            .spawn(move || {
                let _ = worker_service.execute_obs_integrity_scan(
                    scan_id,
                    executor.as_ref(),
                    protector.as_ref(),
                );
            })
        {
            let message = format!("spawn OBS integrity scan worker: {error}");
            let _ = service
                .fail_obs_integrity_scan_worker(scan_id, FileToolsError::Internal(message.clone()));
            return Err(CommandError::from(FileToolsError::Internal(message)));
        }
    }
    Ok(snapshot)
}

#[tauri::command]
pub fn get_obs_integrity_scan(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsIntegrityScanIdRequest,
) -> CommandResult<ObsIntegrityScanSnapshot> {
    state
        .service
        .get_obs_integrity_scan(window_label(&window), &payload.session, payload.scan_id)
        .map_err(Into::into)
}

#[tauri::command]
pub fn cancel_obs_integrity_scan(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsIntegrityScanIdRequest,
) -> CommandResult<ObsIntegrityScanSnapshot> {
    state
        .service
        .cancel_obs_integrity_scan(window_label(&window), &payload.session, payload.scan_id)
        .map_err(Into::into)
}

#[tauri::command]
pub fn subscribe_obs_integrity_scan(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsIntegrityScanIdRequest,
    on_event: Channel<ObsIntegrityScanSnapshot>,
) -> CommandResult<ObsIntegrityScanSubscription> {
    state
        .service
        .subscribe_obs_integrity_scan(
            window_label(&window),
            &payload.session,
            payload.scan_id,
            Arc::new(ObsIntegrityScanChannelSink(on_event)),
        )
        .map_err(Into::into)
}

#[tauri::command]
pub fn unsubscribe_obs_integrity_scan(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ObsIntegrityScanSubscriptionRequest,
) -> CommandResult<()> {
    state
        .service
        .unsubscribe_obs_integrity_scan(
            window_label(&window),
            &payload.session,
            ObsIntegrityScanSubscription {
                scan_id: payload.scan_id,
                subscription_id: payload.subscription_id,
            },
        )
        .map_err(Into::into)
}

#[tauri::command]
pub fn export_obs_integrity_scan(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ExportObsIntegrityScanRequest,
) -> CommandResult<Vec<u8>> {
    state
        .service
        .export_obs_integrity_scan(
            window_label(&window),
            &payload.session,
            payload.scan_id,
            payload.format,
        )
        .map_err(Into::into)
}

#[tauri::command]
pub async fn preflight_task(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: PreflightCommandRequest,
) -> CommandResult<Preflight> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let window_label = window_label(&window).to_string();
    run_blocking("preflight task", move || {
        service.preflight(
            &window_label,
            &payload.session,
            payload.request,
            payload.concurrency,
            executor.as_ref(),
        )
    })
    .await
}

#[tauri::command]
pub fn confirm_preflight(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ConfirmCommandRequest,
) -> CommandResult<filetools_core::ConfirmationGrant> {
    state
        .service
        .confirm(
            window_label(&window),
            &payload.session,
            payload.preflight_id,
        )
        .map_err(Into::into)
}

#[tauri::command]
pub async fn create_task(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: CreateCommandRequest,
) -> CommandResult<TaskSummary> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let protector = Arc::clone(&state.protector);
    let notifications = Arc::clone(&state.notifications);
    let window_label = window_label(&window).to_string();
    let create_service = Arc::clone(&service);
    let task = run_blocking("create task", move || {
        create_service.create_task(
            &window_label,
            &payload.session,
            CreateTaskRequest {
                preflight_id: payload.preflight_id,
                confirmation_token: payload.confirmation_token,
            },
        )
    })
    .await?;
    let task_id = task.id;
    std::thread::Builder::new()
        .name(format!("filetools-task-{task_id}"))
        .spawn(move || {
            if let Ok(completed) =
                service.execute_task(task_id, executor.as_ref(), protector.as_ref())
            {
                if should_notify_completion(&completed) {
                    let (title, body) = completion_notification(&completed);
                    let _ = notifications.notify(&title, &body);
                }
            }
        })
        .map_err(|error| {
            let error = FileToolsError::from(error);
            let _ = state.service.fail_reserved_worker(task_id, &error);
            error
        })?;
    Ok(task)
}

#[tauri::command]
pub async fn cancel_task(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: TaskCommandRequest,
) -> CommandResult<TaskSummary> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("cancel task", move || {
        service.cancel_task(&window_label, &payload.session, payload.task_id)
    })
    .await
}

#[tauri::command]
pub async fn retry_task(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: TaskCommandRequest,
) -> CommandResult<Preflight> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let window_label = window_label(&window).to_string();
    run_blocking("retry preflight", move || {
        service.retry_preflight(
            &window_label,
            &payload.session,
            payload.task_id,
            executor.as_ref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn retry_task_record(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: TaskRecordCommandRequest,
) -> CommandResult<Preflight> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let window_label = window_label(&window).to_string();
    run_blocking("retry task record preflight", move || {
        service.retry_record_preflight(
            &window_label,
            &payload.session,
            payload.task_id,
            payload.record_id,
            executor.as_ref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn retry_failed_task_records(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: TaskCommandRequest,
) -> CommandResult<Preflight> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let window_label = window_label(&window).to_string();
    run_blocking("retry failed task records preflight", move || {
        service.retry_failed_records_preflight(
            &window_label,
            &payload.session,
            payload.task_id,
            executor.as_ref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn resume_task(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: TaskCommandRequest,
) -> CommandResult<Preflight> {
    let service = Arc::clone(&state.service);
    let executor = Arc::clone(&state.executor);
    let protector = Arc::clone(&state.protector);
    let window_label = window_label(&window).to_string();
    run_blocking("resume preflight", move || {
        service.resume_preflight(
            &window_label,
            &payload.session,
            payload.task_id,
            executor.as_ref(),
            protector.as_ref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn get_task(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: TaskCommandRequest,
) -> CommandResult<TaskSummary> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("get task", move || {
        service.task(&window_label, &payload.session, payload.task_id)
    })
    .await
}

#[tauri::command]
pub async fn list_tasks(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ListTasksRequest,
) -> CommandResult<Vec<TaskSummary>> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("list tasks", move || match payload.filter {
        Some(filter) => {
            service.filtered_tasks(&window_label, &payload.session, payload.limit, &filter)
        }
        None => service.tasks(&window_label, &payload.session, payload.limit),
    })
    .await
}

#[tauri::command]
pub async fn get_task_events(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: PageCommandRequest,
) -> CommandResult<TaskPage<TaskEvent>> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("get task events", move || {
        service.events_page(&window_label, &payload.session, &payload.query())
    })
    .await
}

#[tauri::command]
pub async fn get_task_records(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: PageCommandRequest,
) -> CommandResult<TaskPage<TaskRecord>> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("get task records", move || {
        service.records_page(
            &window_label,
            &payload.session,
            &payload.query(),
            payload.kind.as_deref(),
            payload.failed,
            payload.retryable,
        )
    })
    .await
}

#[tauri::command]
pub async fn export_task(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: ExportCommandRequest,
) -> CommandResult<Vec<u8>> {
    let query = PageQuery {
        task_id: payload.task_id,
        after: payload.after,
        limit: payload.limit,
    };
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("export task", move || {
        service.export_page(
            &window_label,
            &payload.session,
            &query,
            payload.section,
            payload.format,
        )
    })
    .await
}

#[tauri::command]
pub fn subscribe_task_events(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: PageCommandRequest,
    on_event: Channel<TaskEvent>,
) -> CommandResult<EventSubscription> {
    state
        .service
        .subscribe(
            window_label(&window),
            &payload.session,
            payload.query(),
            Arc::new(ChannelSink(on_event)),
        )
        .map_err(Into::into)
}

#[tauri::command]
pub fn unsubscribe_task_events(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    payload: UnsubscribeCommandRequest,
) -> CommandResult<()> {
    state
        .service
        .unsubscribe(
            window_label(&window),
            &payload.session,
            EventSubscription {
                task_id: payload.task_id,
                subscription_id: payload.subscription_id,
            },
        )
        .map_err(Into::into)
}

#[tauri::command]
pub async fn apply_retention(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    session: SessionEnvelope,
) -> CommandResult<RetentionResult> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("apply retention", move || {
        service.apply_retention(&window_label, &session)
    })
    .await
}

#[tauri::command]
pub async fn request_close_decision(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    session: SessionEnvelope,
) -> CommandResult<CloseDecision> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("request close decision", move || {
        service.authenticate(&window_label, &session)?;
        Ok(CloseDecision {
            has_active_tasks: service.has_active_tasks()?,
        })
    })
    .await
}

#[tauri::command]
pub async fn cancel_tasks_and_exit(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    session: SessionEnvelope,
) -> CommandResult<()> {
    let service = Arc::clone(&state.service);
    let window_label = window_label(&window).to_string();
    run_blocking("cancel tasks and exit", move || {
        service.authenticate(&window_label, &session)?;
        service.begin_shutdown()
    })
    .await?;
    app.exit(0);
    Ok(())
}

pub fn invoke_handler() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        health,
        bootstrap_session,
        get_capabilities,
        get_settings,
        save_settings,
        get_aws_cli_status,
        ensure_aws_cli_ready,
        validate_obs_profile_readonly,
        list_profiles,
        list_aws_shared_profiles,
        save_profile,
        delete_profile,
        select_local_path,
        inspect_upload_sources,
        resolve_download_drop,
        crate::updates::get_update_source,
        crate::updates::save_update_source,
        crate::updates::check_app_update,
        crate::updates::download_app_update,
        crate::updates::apply_app_update,
        crate::updates::discard_app_update,
        browse_local,
        browse_obs,
        scan_obs_split,
        get_obs_resource_properties,
        start_obs_cleanup_scan,
        get_obs_cleanup_scan,
        cancel_obs_cleanup_scan,
        subscribe_obs_cleanup_scan,
        unsubscribe_obs_cleanup_scan,
        preflight_obs_cleanup_scan_task,
        start_obs_integrity_scan,
        get_obs_integrity_scan,
        cancel_obs_integrity_scan,
        subscribe_obs_integrity_scan,
        unsubscribe_obs_integrity_scan,
        export_obs_integrity_scan,
        preflight_task,
        confirm_preflight,
        create_task,
        cancel_task,
        retry_task,
        retry_task_record,
        retry_failed_task_records,
        resume_task,
        get_task,
        list_tasks,
        get_task_events,
        get_task_records,
        export_task,
        subscribe_task_events,
        unsubscribe_task_events,
        apply_retention,
        request_close_decision,
        cancel_tasks_and_exit,
    ]
}
