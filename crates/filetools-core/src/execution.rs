use crate::{
    error::{FileToolsError, Result},
    redaction::{redact_args, redact_text},
};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

#[derive(Clone, PartialEq, Eq)]
pub struct CommandPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub environment: BTreeMap<String, String>,
    /// Inherited variables removed before the controlled child environment is
    /// applied. This prevents host AWS profiles and role providers from
    /// changing a preflight-bound execution.
    pub environment_remove: BTreeSet<String>,
    pub timeout_ms: u64,
    pub sensitive_values: Vec<String>,
    pub forward_live_output: bool,
    pub output_capture_bytes: Option<usize>,
    /// Backend-owned files or directories whose bounded metadata changes count
    /// as command activity for no-progress timeout supervision.
    pub activity_paths: Vec<PathBuf>,
    /// Non-secret, backend-owned files created solely for this invocation
    /// (for example an AWS config override). The system executor removes them
    /// after the child exits, including spawn/pipe failures.
    pub cleanup_paths: Vec<PathBuf>,
    /// Resolved AWS CLI transfer-manager request concurrency. The adapter
    /// materializes this non-secret value in an execution-owned config file.
    pub aws_s3_max_concurrent_requests: Option<usize>,
    /// Backend-owned task-data volume guard. Adapters stop the child process
    /// before additional output is accepted once the hard reserve is crossed.
    pub capacity_guard: Option<CommandCapacityGuard>,
    pub output_protocol: CommandOutputProtocol,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CommandOutputProtocol {
    #[default]
    None,
    AwsS3(AwsS3StreamContext),
    AwsS3ApiJson,
    AwsS3ApiListPages,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsS3StreamContext {
    pub action: String,
    pub source_root: String,
    pub destination_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandCapacityGuard {
    pub path: PathBuf,
    pub minimum_available_bytes: u64,
}

impl fmt::Debug for CommandPlan {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommandPlan")
            .field("program", &self.program)
            .field("args", &self.redacted_args())
            .field(
                "environment_keys",
                &self.environment.keys().collect::<Vec<_>>(),
            )
            .field("environment_remove", &self.environment_remove)
            .field("timeout_ms", &self.timeout_ms)
            .field("sensitive_value_count", &self.sensitive_values.len())
            .field("forward_live_output", &self.forward_live_output)
            .field("output_capture_bytes", &self.output_capture_bytes)
            .field("activity_path_count", &self.activity_paths.len())
            .field("cleanup_path_count", &self.cleanup_paths.len())
            .field("capacity_guard", &self.capacity_guard)
            .field("output_protocol", &self.output_protocol)
            .finish()
    }
}

impl CommandPlan {
    pub fn new(program: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            environment: BTreeMap::new(),
            environment_remove: BTreeSet::new(),
            timeout_ms: timeout.as_millis().try_into().unwrap_or(u64::MAX),
            sensitive_values: Vec::new(),
            forward_live_output: true,
            output_capture_bytes: None,
            activity_paths: Vec::new(),
            cleanup_paths: Vec::new(),
            aws_s3_max_concurrent_requests: None,
            capacity_guard: None,
            output_protocol: CommandOutputProtocol::None,
        }
    }

    pub fn redacted_args(&self) -> Vec<String> {
        redact_args(&self.args)
    }

    pub fn add_cleanup_path(&mut self, path: impl Into<PathBuf>) {
        self.cleanup_paths.push(path.into());
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommandProgress {
    pub completed_items: Option<u64>,
    pub total_items: Option<u64>,
    pub transferred_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub percent_basis_points: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommandActivity {
    pub final_pass: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandStreamEvent {
    Progress(CommandProgress),
    Item(CommandItem),
    Diagnostic(CommandDiagnostic),
    AwsListPage(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandItem {
    pub action: String,
    pub source: String,
    pub destination: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandDiagnostic {
    pub code: Option<String>,
    pub message: String,
    pub retryable: bool,
    /// True when the diagnostic line is a per-file transfer failure
    /// (`upload failed: `, `download failed: `, …) rather than a systemic
    /// command error. Callers may tolerate a command whose every failure is
    /// per-file, but must fail closed when any diagnostic is systemic.
    pub file_failure: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandOutput {
    pub exit_code: Option<i32>,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub timed_out: bool,
    pub cancelled: bool,
}

impl CommandOutput {
    pub fn redacted(mut self, plan: &CommandPlan) -> Self {
        self.stdout_tail = redact_text(&self.stdout_tail, plan.sensitive_values.clone());
        self.stderr_tail = redact_text(&self.stderr_tail, plan.sensitive_values.clone());
        self
    }

    pub fn ensure_success(&self) -> Result<()> {
        if self.cancelled {
            return Err(FileToolsError::Cancelled);
        }
        if self.timed_out {
            return Err(FileToolsError::Timeout("external command".into()));
        }
        if self.exit_code == Some(0) {
            Ok(())
        } else {
            Err(FileToolsError::Internal(format!(
                "external command exited with {:?}",
                self.exit_code
            )))
        }
    }
}

pub trait CommandExecutor: Send + Sync {
    fn execute(&self, plan: &CommandPlan, cancellation: &dyn Cancellation)
        -> Result<CommandOutput>;

    fn execute_with_progress(
        &self,
        plan: &CommandPlan,
        cancellation: &dyn Cancellation,
        _on_progress: &mut dyn FnMut(CommandProgress) -> Result<()>,
    ) -> Result<CommandOutput> {
        self.execute(plan, cancellation)
    }

    fn execute_with_observers(
        &self,
        plan: &CommandPlan,
        cancellation: &dyn Cancellation,
        on_progress: &mut dyn FnMut(CommandProgress) -> Result<()>,
        on_activity: &mut dyn FnMut(CommandActivity) -> Result<()>,
    ) -> Result<CommandOutput> {
        let output = self.execute_with_progress(plan, cancellation, on_progress)?;
        on_activity(CommandActivity { final_pass: true })?;
        Ok(output)
    }

    fn execute_with_stream_observer(
        &self,
        plan: &CommandPlan,
        cancellation: &dyn Cancellation,
        on_stream_event: &mut dyn FnMut(CommandStreamEvent) -> Result<()>,
        on_activity: &mut dyn FnMut(CommandActivity) -> Result<()>,
    ) -> Result<CommandOutput> {
        let mut on_progress = |progress| on_stream_event(CommandStreamEvent::Progress(progress));
        self.execute_with_observers(plan, cancellation, &mut on_progress, on_activity)
    }
}

pub trait SecretProtector: Send + Sync {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>>;
    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>>;

    fn protect_for(&self, _reference: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        self.protect(plaintext)
    }

    fn unprotect_for(&self, _reference: &str, ciphertext: &[u8]) -> Result<Vec<u8>> {
        self.unprotect(ciphertext)
    }
}

pub trait ProcessTreeControl: Send + Sync {
    fn attach_kill_on_close(&self, process_id: u32) -> Result<()>;
    fn terminate_and_wait(&self, process_id: u32, timeout: Duration) -> Result<()>;
    fn detach(&self, _process_id: u32) {}
    fn wait_after_terminate(&self, _process_id: u32, _timeout: Duration) -> Result<()> {
        Ok(())
    }
}

pub trait NotificationSink: Send + Sync {
    fn notify(&self, title: &str, body: &str) -> Result<()>;
}

pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

pub trait Cancellation: Send + Sync {
    fn is_cancelled(&self) -> bool;

    fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(FileToolsError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CancellationFlag(Arc<AtomicBool>);

impl CancellationFlag {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Cancellation for CancellationFlag {
    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Debug, Default)]
pub struct NeverCancelled;

impl Cancellation for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
}

#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[derive(Debug, Default)]
pub struct InMemoryCommandExecutor {
    plans: Mutex<Vec<CommandPlan>>,
    outcomes: Mutex<VecDeque<Result<CommandOutput>>>,
}

impl InMemoryCommandExecutor {
    pub fn push_output(&self, output: CommandOutput) {
        self.outcomes.lock().push_back(Ok(output));
    }

    pub fn push_error(&self, error: FileToolsError) {
        self.outcomes.lock().push_back(Err(error));
    }

    pub fn plans(&self) -> Vec<CommandPlan> {
        self.plans.lock().clone()
    }
}

impl CommandExecutor for InMemoryCommandExecutor {
    fn execute(
        &self,
        plan: &CommandPlan,
        cancellation: &dyn Cancellation,
    ) -> Result<CommandOutput> {
        cancellation.check()?;
        self.plans.lock().push(plan.clone());
        let output = self.outcomes.lock().pop_front().ok_or_else(|| {
            FileToolsError::Internal("in-memory executor has no configured outcome".into())
        })??;
        Ok(output.redacted(plan))
    }
}

#[derive(Debug, Clone)]
pub struct InMemorySecretProtector {
    key: Vec<u8>,
}

impl Default for InMemorySecretProtector {
    fn default() -> Self {
        Self {
            key: b"filetools-in-memory-test-key".to_vec(),
        }
    }
}

impl InMemorySecretProtector {
    pub fn new(key: impl AsRef<[u8]>) -> Result<Self> {
        let key = key.as_ref().to_vec();
        if key.is_empty() {
            return Err(FileToolsError::BadRequest(
                "in-memory protector key cannot be empty".into(),
            ));
        }
        Ok(Self { key })
    }
}

impl SecretProtector for InMemorySecretProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        Ok(xor(plaintext, &self.key))
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        Ok(xor(ciphertext, &self.key))
    }
}

pub fn managed_obs_plan(
    program: impl AsRef<Path>,
    args: Vec<String>,
    endpoint: &str,
    access_key: &str,
    secret_key: &str,
    security_token: Option<&str>,
    timeout: Duration,
) -> CommandPlan {
    let mut plan = CommandPlan::new(program.as_ref(), timeout);
    plan.args = args;
    plan.environment
        .insert("OBS_ENDPOINT".into(), endpoint.to_string());
    plan.environment
        .insert("OBS_ACCESS_KEY_ID".into(), access_key.to_string());
    plan.environment
        .insert("OBS_SECRET_ACCESS_KEY".into(), secret_key.to_string());
    if let Some(token) = security_token {
        plan.environment
            .insert("OBS_SECURITY_TOKEN".into(), token.to_string());
    }
    plan.sensitive_values = [Some(access_key), Some(secret_key), security_token]
        .into_iter()
        .flatten()
        .map(str::to_string)
        .collect();
    plan.forward_live_output = false;
    plan
}

pub const INHERITED_AWS_ENVIRONMENT: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_PROFILE",
    "AWS_DEFAULT_PROFILE",
    // Region and CA environment variables have higher precedence than the
    // shared config file.  Remove them so a host-level AWS setup cannot
    // override the region/TLS context captured by FileTools for this task.
    "AWS_DEFAULT_REGION",
    "AWS_REGION",
    "AWS_CA_BUNDLE",
    "AWS_DATA_PATH",
    "AWS_DEFAULT_OUTPUT",
    "AWS_CONFIG_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_ROLE_ARN",
    "AWS_ROLE_SESSION_NAME",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    "AWS_EC2_METADATA_SERVICE_ENDPOINT",
    "AWS_ENDPOINT_URL",
];

pub const AWS_CLI_OUTPUT_ENCODING: &str = "UTF-8";

/// Keep every FileTools-owned AWS process on the AWS CLI's explicit UTF-8
/// output boundary so Windows active code pages cannot corrupt object keys.
pub fn bind_aws_cli_output_encoding(plan: &mut CommandPlan) {
    plan.environment.insert(
        "AWS_CLI_OUTPUT_ENCODING".into(),
        AWS_CLI_OUTPUT_ENCODING.into(),
    );
}

pub fn managed_aws_plan(
    program: impl AsRef<Path>,
    args: Vec<String>,
    access_key: &str,
    secret_key: &str,
    security_token: Option<&str>,
    timeout: Duration,
) -> CommandPlan {
    let mut plan = CommandPlan::new(program.as_ref(), timeout);
    plan.args = args;
    bind_managed_aws_environment(&mut plan, access_key, secret_key, security_token);
    plan
}

pub fn bind_managed_aws_environment(
    plan: &mut CommandPlan,
    access_key: &str,
    secret_key: &str,
    security_token: Option<&str>,
) {
    bind_aws_cli_output_encoding(plan);
    plan.environment_remove = INHERITED_AWS_ENVIRONMENT
        .iter()
        .map(|value| (*value).to_string())
        .collect();
    plan.environment
        .insert("AWS_ACCESS_KEY_ID".into(), access_key.to_string());
    plan.environment
        .insert("AWS_SECRET_ACCESS_KEY".into(), secret_key.to_string());
    if let Some(token) = security_token {
        plan.environment
            .insert("AWS_SESSION_TOKEN".into(), token.to_string());
    }
    plan.environment
        .insert("AWS_EC2_METADATA_DISABLED".into(), "true".into());
    plan.environment
        .insert("AWS_CLI_AUTO_PROMPT".into(), "off".into());
    plan.environment.insert("AWS_PAGER".into(), String::new());
    plan.sensitive_values = [Some(access_key), Some(secret_key), security_token]
        .into_iter()
        .flatten()
        .map(str::to_string)
        .collect();
    plan.forward_live_output = false;
}

fn xor(value: &[u8], key: &[u8]) -> Vec<u8> {
    value
        .iter()
        .enumerate()
        .map(|(index, byte)| byte ^ key[index % key.len()])
        .collect()
}
