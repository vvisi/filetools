use filetools_core::redaction::redact_text;
use filetools_core::{
    AwsS3StreamContext, AwsStreamDecoder, Cancellation, CommandActivity, CommandExecutor,
    CommandOutput, CommandOutputProtocol, CommandPlan, CommandProgress, CommandStreamEvent,
    FileToolsError, ProcessTreeControl, Result,
};
use parking_lot::Mutex;
use std::{
    borrow::Cow,
    collections::VecDeque,
    fs,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;

const DEFAULT_TAIL_BYTES: usize = 64 * 1024;
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const DEFAULT_TERMINATION_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PROGRESS_SEGMENT_BYTES: usize = 16 * 1024;
const MAX_ACTIVITY_PATHS: usize = 8;
const MAX_ACTIVITY_DIRECTORY_ENTRIES: usize = 64;
const DEFAULT_ACTIVITY_POLL_INTERVAL: Duration = Duration::from_millis(100);
const DEFAULT_CAPACITY_POLL_INTERVAL: Duration = Duration::from_secs(1);
const MAX_PENDING_STREAM_EVENTS: usize = 256;
const MAX_AWS_LIST_PAGE_BYTES: usize = 16 * 1024 * 1024;

struct CleanupFiles {
    paths: Vec<PathBuf>,
}

struct ProcessTreeRegistration {
    process_tree: Option<Arc<dyn ProcessTreeControl>>,
    process_id: u32,
}

impl Drop for ProcessTreeRegistration {
    fn drop(&mut self) {
        if let Some(process_tree) = &self.process_tree {
            process_tree.detach(self.process_id);
        }
    }
}

impl CleanupFiles {
    fn new(paths: &[PathBuf]) -> Self {
        Self {
            paths: paths.to_vec(),
        }
    }
}

impl Drop for CleanupFiles {
    fn drop(&mut self) {
        for path in self.paths.drain(..) {
            // Only remove regular files or symlinks explicitly registered by
            // the backend. Never recurse into a directory from a command plan.
            let is_file = fs::symlink_metadata(&path)
                .map(|metadata| metadata.is_file() || metadata.file_type().is_symlink())
                .unwrap_or(false);
            if is_file {
                let _ = fs::remove_file(path);
            }
        }
    }
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Default)]
struct LatestProgress {
    value: Mutex<Option<CommandProgress>>,
}

impl LatestProgress {
    fn publish(&self, progress: CommandProgress) {
        *self.value.lock() = Some(progress);
    }

    fn take(&self) -> Option<CommandProgress> {
        self.value.lock().take()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ActivityFingerprint {
    exists: bool,
    bytes: u64,
    modified_nanos: Option<u128>,
    sampled_entries: u64,
}

#[derive(Clone)]
pub struct SystemCommandExecutor {
    process_tree: Option<Arc<dyn ProcessTreeControl>>,
    tail_bytes: usize,
    poll_interval: Duration,
    termination_timeout: Duration,
}

impl SystemCommandExecutor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_process_tree(process_tree: Arc<dyn ProcessTreeControl>) -> Self {
        Self {
            process_tree: Some(process_tree),
            ..Self::default()
        }
    }

    pub fn with_options(
        process_tree: Option<Arc<dyn ProcessTreeControl>>,
        tail_bytes: usize,
        poll_interval: Duration,
        termination_timeout: Duration,
    ) -> Self {
        Self {
            process_tree,
            tail_bytes,
            poll_interval,
            termination_timeout,
        }
    }

    fn terminate(&self, child: &mut Child) -> Result<()> {
        if let Some(process_tree) = &self.process_tree {
            if let Err(error) =
                process_tree.terminate_and_wait(child.id(), self.termination_timeout)
            {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        } else {
            match child.kill() {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => {}
                Err(error) => return Err(error.into()),
            }
        }

        child.wait()?;
        if let Some(process_tree) = &self.process_tree {
            process_tree.wait_after_terminate(child.id(), self.termination_timeout)?;
        }
        Ok(())
    }

    fn terminate_after_error(&self, child: &mut Child) {
        let _ = self.terminate(child);
    }

    fn execute_internal(
        &self,
        plan: &CommandPlan,
        cancellation: &dyn Cancellation,
        mut on_progress: Option<&mut dyn FnMut(CommandProgress) -> Result<()>>,
        mut on_stream_event: Option<&mut dyn FnMut(CommandStreamEvent) -> Result<()>>,
        mut on_activity: Option<&mut dyn FnMut(CommandActivity) -> Result<()>>,
    ) -> Result<CommandOutput> {
        let _cleanup_files = CleanupFiles::new(&plan.cleanup_paths);
        cancellation.check()?;
        ensure_capacity_guard(plan)?;
        let inherited_working_directory = std::env::current_dir().ok();

        let mut command = Command::new(&plan.program);
        for key in &plan.environment_remove {
            command.env_remove(key);
        }
        command
            .args(&plan.args)
            .envs(&plan.environment)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        #[cfg(unix)]
        command.process_group(0);

        let mut child = command.spawn()?;
        let process_id = child.id();

        if let Some(process_tree) = &self.process_tree {
            if let Err(error) = process_tree.attach_kill_on_close(process_id) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        let _process_tree_registration = ProcessTreeRegistration {
            process_tree: self.process_tree.clone(),
            process_id,
        };

        let output_capture_bytes = plan.output_capture_bytes.unwrap_or(self.tail_bytes);
        let capture_bytes = output_capture_bytes.saturating_add(
            plan.sensitive_values
                .iter()
                .map(String::len)
                .max()
                .unwrap_or(0)
                .saturating_sub(1),
        );
        let stdout_pipe = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                self.terminate_after_error(&mut child);
                return Err(FileToolsError::Internal(
                    "child stdout pipe is unavailable".into(),
                ));
            }
        };
        let stderr_pipe = match child.stderr.take() {
            Some(stderr) => stderr,
            None => {
                self.terminate_after_error(&mut child);
                return Err(FileToolsError::Internal(
                    "child stderr pipe is unavailable".into(),
                ));
            }
        };
        let progress_slot = (on_progress.is_some() || on_stream_event.is_some())
            .then(|| Arc::new(LatestProgress::default()));
        let streams_list_pages = plan.output_protocol == CommandOutputProtocol::AwsS3ApiListPages;
        let (stream_sender, mut stream_receiver) = if on_stream_event.is_some() {
            let (sender, receiver) = sync_channel(if streams_list_pages {
                2
            } else {
                MAX_PENDING_STREAM_EVENTS
            });
            (Some(sender), Some(receiver))
        } else {
            (None, None)
        };
        let stdout = match spawn_tail_reader(
            stdout_pipe,
            capture_bytes,
            plan.output_protocol.clone(),
            progress_slot.clone(),
            stream_sender.clone(),
            plan.sensitive_values.clone(),
            inherited_working_directory.clone(),
        ) {
            Ok(reader) => reader,
            Err(error) => {
                self.terminate_after_error(&mut child);
                return Err(error);
            }
        };
        let stderr = match spawn_tail_reader(
            stderr_pipe,
            capture_bytes,
            if streams_list_pages {
                CommandOutputProtocol::AwsS3ApiJson
            } else {
                plan.output_protocol.clone()
            },
            progress_slot.clone().filter(|_| !streams_list_pages),
            stream_sender.clone().filter(|_| !streams_list_pages),
            plan.sensitive_values.clone(),
            inherited_working_directory,
        ) {
            Ok(reader) => reader,
            Err(error) => {
                self.terminate_after_error(&mut child);
                drop(stream_receiver.take());
                drop(stream_sender);
                let _ =
                    join_tail_reader(stdout, "stdout", Instant::now(), self.termination_timeout);
                return Err(error);
            }
        };
        drop(stream_sender);

        let started_at = Instant::now();
        let mut last_activity_at = started_at;
        let timeout = Duration::from_millis(plan.timeout_ms);
        let activity_poll_interval = DEFAULT_ACTIVITY_POLL_INTERVAL
            .min(timeout / 2)
            .max(self.poll_interval);
        let mut last_activity_probe_at = started_at;
        let mut observed_activity = activity_fingerprints(&plan.activity_paths);
        let mut last_capacity_probe_at = started_at;
        let mut timed_out = false;
        let mut cancelled = false;
        let mut execution_error = None;
        let mut activity_observer_failed = false;
        let exit_code = loop {
            if let Some(observer) = on_stream_event.as_deref_mut() {
                match drain_stream_observer(
                    progress_slot.as_deref(),
                    stream_receiver.as_ref(),
                    observer,
                ) {
                    Ok(true) => last_activity_at = Instant::now(),
                    Ok(false) => {}
                    Err(error) => {
                        self.terminate_after_error(&mut child);
                        execution_error = Some(error);
                        stream_receiver = None;
                        break None;
                    }
                }
            } else if let Some(observer) = on_progress.as_deref_mut() {
                match drain_progress(progress_slot.as_deref(), observer) {
                    Ok(true) => last_activity_at = Instant::now(),
                    Ok(false) => {}
                    Err(error) => {
                        self.terminate_after_error(&mut child);
                        execution_error = Some(error);
                        break None;
                    }
                }
            }
            if !plan.activity_paths.is_empty()
                && last_activity_probe_at.elapsed() >= activity_poll_interval
            {
                let current = activity_fingerprints(&plan.activity_paths);
                if current != observed_activity {
                    last_activity_at = Instant::now();
                    observed_activity = current;
                    if let Some(observer) = on_activity.as_deref_mut() {
                        if let Err(error) = observer(CommandActivity { final_pass: false }) {
                            self.terminate_after_error(&mut child);
                            execution_error = Some(error);
                            activity_observer_failed = true;
                            break None;
                        }
                    }
                }
                last_activity_probe_at = Instant::now();
            }
            if plan.capacity_guard.is_some()
                && last_capacity_probe_at.elapsed() >= DEFAULT_CAPACITY_POLL_INTERVAL
            {
                if let Err(error) = ensure_capacity_guard(plan) {
                    self.terminate_after_error(&mut child);
                    execution_error = Some(error);
                    break None;
                }
                last_capacity_probe_at = Instant::now();
            }
            if cancellation.is_cancelled() {
                cancelled = true;
                if let Err(error) = self.terminate(&mut child) {
                    execution_error = Some(error);
                }
                break None;
            }

            let timeout_anchor = if on_progress.is_some()
                || on_stream_event.is_some()
                || !plan.activity_paths.is_empty()
            {
                last_activity_at
            } else {
                started_at
            };
            if timeout_anchor.elapsed() >= timeout {
                timed_out = true;
                if let Err(error) = self.terminate(&mut child) {
                    execution_error = Some(error);
                }
                break None;
            }

            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) => {
                    // Wake immediately when the CLI fills a page or produces an
                    // item. A fixed sleep between batches can stall both pipes.
                    if let (Some(receiver), Some(observer)) =
                        (stream_receiver.as_ref(), on_stream_event.as_deref_mut())
                    {
                        match receiver.recv_timeout(self.poll_interval) {
                            Ok(event) => {
                                if let Err(error) = observer(event) {
                                    self.terminate_after_error(&mut child);
                                    execution_error = Some(error);
                                    stream_receiver = None;
                                    break None;
                                }
                                last_activity_at = Instant::now();
                            }
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => {
                                thread::sleep(self.poll_interval.min(Duration::from_millis(5)))
                            }
                        }
                    } else {
                        thread::sleep(self.poll_interval);
                    }
                }
                Err(error) => {
                    self.terminate_after_error(&mut child);
                    execution_error = Some(error.into());
                    break None;
                }
            }
        };

        if execution_error.is_none() {
            let mut reader_drain_started = Instant::now();
            while !stdout.is_finished() || !stderr.is_finished() {
                let drained = if let Some(observer) = on_stream_event.as_deref_mut() {
                    drain_stream_observer(
                        progress_slot.as_deref(),
                        stream_receiver.as_ref(),
                        observer,
                    )
                } else if let Some(observer) = on_progress.as_deref_mut() {
                    drain_progress(progress_slot.as_deref(), observer)
                } else {
                    Ok(false)
                };
                if let Err(error) = drained {
                    execution_error = Some(error);
                    stream_receiver = None;
                    break;
                }
                // An observer may legitimately spend minutes draining a page of
                // image probes. Only idle pipes count towards the exit timeout.
                if streams_list_pages && matches!(drained, Ok(true)) {
                    reader_drain_started = Instant::now();
                }
                if reader_drain_started.elapsed() >= self.termination_timeout {
                    execution_error = Some(FileToolsError::Timeout(
                        "child output pipes did not close after process exit".into(),
                    ));
                    stream_receiver = None;
                    break;
                }
                thread::sleep(self.poll_interval.min(Duration::from_millis(5)));
            }
        } else {
            stream_receiver = None;
        }
        let readers = join_tail_readers(stdout, stderr, self.termination_timeout);
        if execution_error.is_none() {
            if let Some(observer) = on_stream_event {
                if let Err(error) = drain_stream_observer(
                    progress_slot.as_deref(),
                    stream_receiver.as_ref(),
                    observer,
                ) {
                    execution_error = Some(error);
                }
            } else if let Some(observer) = on_progress {
                if let Err(error) = drain_progress(progress_slot.as_deref(), observer) {
                    execution_error = Some(error);
                }
            }
        }
        if !activity_observer_failed {
            if let Some(observer) = on_activity {
                if let Err(error) = observer(CommandActivity { final_pass: true }) {
                    if execution_error.is_none() {
                        execution_error = Some(error);
                    }
                }
            }
        }
        if let Some(error) = execution_error {
            return Err(error);
        }
        let (stdout_tail, stderr_tail) = readers?;

        let mut output = CommandOutput {
            exit_code,
            stdout_tail,
            stderr_tail,
            timed_out,
            cancelled,
        }
        .redacted(plan);
        output.stdout_tail = bounded_utf8_tail(&output.stdout_tail, output_capture_bytes);
        output.stderr_tail = bounded_utf8_tail(&output.stderr_tail, output_capture_bytes);
        Ok(output)
    }
}

fn ensure_capacity_guard(plan: &CommandPlan) -> Result<()> {
    let Some(guard) = plan.capacity_guard.as_ref() else {
        return Ok(());
    };
    if crate::windows::available_space_bytes(&guard.path)?
        .is_some_and(|bytes| bytes < guard.minimum_available_bytes)
    {
        return Err(FileToolsError::InsufficientStorage(format!(
            "task-data volume crossed the hard reserve of {} bytes",
            guard.minimum_available_bytes
        )));
    }
    Ok(())
}

impl Default for SystemCommandExecutor {
    fn default() -> Self {
        Self {
            process_tree: None,
            tail_bytes: DEFAULT_TAIL_BYTES,
            poll_interval: DEFAULT_POLL_INTERVAL,
            termination_timeout: DEFAULT_TERMINATION_TIMEOUT,
        }
    }
}

impl CommandExecutor for SystemCommandExecutor {
    fn execute(
        &self,
        plan: &CommandPlan,
        cancellation: &dyn Cancellation,
    ) -> Result<CommandOutput> {
        self.execute_internal(plan, cancellation, None, None, None)
    }

    fn execute_with_progress(
        &self,
        plan: &CommandPlan,
        cancellation: &dyn Cancellation,
        on_progress: &mut dyn FnMut(CommandProgress) -> Result<()>,
    ) -> Result<CommandOutput> {
        self.execute_internal(plan, cancellation, Some(on_progress), None, None)
    }

    fn execute_with_observers(
        &self,
        plan: &CommandPlan,
        cancellation: &dyn Cancellation,
        on_progress: &mut dyn FnMut(CommandProgress) -> Result<()>,
        on_activity: &mut dyn FnMut(CommandActivity) -> Result<()>,
    ) -> Result<CommandOutput> {
        self.execute_internal(
            plan,
            cancellation,
            Some(on_progress),
            None,
            Some(on_activity),
        )
    }

    fn execute_with_stream_observer(
        &self,
        plan: &CommandPlan,
        cancellation: &dyn Cancellation,
        on_stream_event: &mut dyn FnMut(CommandStreamEvent) -> Result<()>,
        on_activity: &mut dyn FnMut(CommandActivity) -> Result<()>,
    ) -> Result<CommandOutput> {
        self.execute_internal(
            plan,
            cancellation,
            None,
            Some(on_stream_event),
            Some(on_activity),
        )
    }
}

fn spawn_tail_reader<R>(
    reader: R,
    capacity: usize,
    output_protocol: CommandOutputProtocol,
    progress_slot: Option<Arc<LatestProgress>>,
    stream_sender: Option<SyncSender<CommandStreamEvent>>,
    sensitive_values: Vec<String>,
    local_base: Option<PathBuf>,
) -> Result<JoinHandle<io::Result<String>>>
where
    R: Read + Send + 'static,
{
    thread::Builder::new()
        .name("filetools-process-output".into())
        .spawn(move || {
            if output_protocol == CommandOutputProtocol::AwsS3ApiListPages {
                return read_aws_list_frames(reader, stream_sender);
            }
            read_tail_with_progress(
                reader,
                capacity,
                &output_protocol,
                progress_slot,
                stream_sender,
                &sensitive_values,
                local_base,
            )
        })
        .map_err(Into::into)
}

fn read_aws_list_frames(
    reader: impl Read,
    sender: Option<SyncSender<CommandStreamEvent>>,
) -> io::Result<String> {
    let sender = sender.ok_or_else(|| io::Error::other("AWS list requires a page observer"))?;
    let mut reader = BufReader::new(reader);
    let mut frame = Vec::new();
    loop {
        let offset = frame.len();
        let count = (&mut reader)
            .take((MAX_AWS_LIST_PAGE_BYTES - offset + 1) as u64)
            .read_until(b'\n', &mut frame)?;
        if count == 0 {
            // Preserve the command's cancellation and provider-error precedence.
            return Ok(if frame.is_empty() {
                ""
            } else {
                "Incomplete AWS list page"
            }
            .into());
        }
        if frame.len() > MAX_AWS_LIST_PAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "AWS list page exceeds its size limit",
            ));
        }
        if matches!(
            &frame[offset..],
            b"  ZPageEnd: true\n" | b"  ZPageEnd: true\r\n"
        ) {
            sender
                .send(CommandStreamEvent::AwsListPage(std::mem::take(&mut frame)))
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::BrokenPipe, "AWS list observer closed")
                })?;
        }
    }
}

fn drain_progress(
    progress_slot: Option<&LatestProgress>,
    observer: &mut dyn FnMut(CommandProgress) -> Result<()>,
) -> Result<bool> {
    if let Some(progress) = progress_slot.and_then(LatestProgress::take) {
        observer(progress)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

fn drain_stream_observer(
    progress_slot: Option<&LatestProgress>,
    stream_receiver: Option<&Receiver<CommandStreamEvent>>,
    observer: &mut dyn FnMut(CommandStreamEvent) -> Result<()>,
) -> Result<bool> {
    let mut observed = false;
    if let Some(progress) = progress_slot.and_then(LatestProgress::take) {
        observer(CommandStreamEvent::Progress(progress))?;
        observed = true;
    }
    let Some(receiver) = stream_receiver else {
        return Ok(observed);
    };
    // Recheck cancellation, disk and timeout even under continuous output.
    // The final drain after joining both readers covers the entire queue.
    for _ in 0..MAX_PENDING_STREAM_EVENTS {
        match receiver.try_recv() {
            Ok(event) => {
                observer(event)?;
                observed = true;
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return Ok(observed),
        }
    }
    Ok(observed)
}

fn join_tail_reader(
    reader: JoinHandle<io::Result<String>>,
    stream: &str,
    started_at: Instant,
    timeout: Duration,
) -> Result<String> {
    while !reader.is_finished() {
        let elapsed = started_at.elapsed();
        if elapsed >= timeout {
            return Err(FileToolsError::Timeout(format!(
                "child {stream} pipe did not close within {timeout:?}"
            )));
        }
        thread::sleep(Duration::from_millis(5).min(timeout.saturating_sub(elapsed)));
    }
    let output = reader.join().map_err(|_| {
        FileToolsError::Internal(format!("child {stream} reader thread panicked"))
    })??;
    Ok(output)
}

fn join_tail_readers(
    stdout: JoinHandle<io::Result<String>>,
    stderr: JoinHandle<io::Result<String>>,
    timeout: Duration,
) -> Result<(String, String)> {
    let started_at = Instant::now();
    let stdout = join_tail_reader(stdout, "stdout", started_at, timeout);
    let stderr = join_tail_reader(stderr, "stderr", started_at, timeout);
    match (stdout, stderr) {
        (Ok(stdout), Ok(stderr)) => Ok((stdout, stderr)),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

#[cfg(test)]
fn read_tail(mut reader: impl Read, capacity: usize) -> io::Result<String> {
    read_tail_with_progress(
        &mut reader,
        capacity,
        &CommandOutputProtocol::None,
        None,
        None,
        &[],
        std::env::current_dir().ok(),
    )
}

fn read_tail_with_progress(
    mut reader: impl Read,
    capacity: usize,
    output_protocol: &CommandOutputProtocol,
    progress_slot: Option<Arc<LatestProgress>>,
    stream_sender: Option<SyncSender<CommandStreamEvent>>,
    sensitive_values: &[String],
    local_base: Option<PathBuf>,
) -> io::Result<String> {
    let mut tail = VecDeque::with_capacity(capacity.min(8192));
    let mut buffer = [0_u8; 8 * 1024];
    let mut pending = Vec::new();
    let aws_decoder = match output_protocol {
        CommandOutputProtocol::AwsS3(context) => aws_stream_decoder(context, local_base),
        _ => None,
    };

    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        append_tail(&mut tail, &buffer[..count], capacity);
        if progress_slot.is_some() || stream_sender.is_some() {
            pending.extend_from_slice(&buffer[..count]);
            emit_output_segments(
                &mut pending,
                output_protocol,
                aws_decoder.as_ref(),
                progress_slot.as_deref(),
                stream_sender.as_ref(),
                sensitive_values,
            )?;
            if pending.len() > MAX_PROGRESS_SEGMENT_BYTES {
                pending.drain(..pending.len() - MAX_PROGRESS_SEGMENT_BYTES);
            }
        }
    }
    if !pending.is_empty() && (progress_slot.is_some() || stream_sender.is_some()) {
        emit_output_segment(
            &pending,
            output_protocol,
            aws_decoder.as_ref(),
            progress_slot.as_deref(),
            stream_sender.as_ref(),
            sensitive_values,
        )?;
    }

    let decoded = decode_output_text(tail.make_contiguous(), output_protocol);
    Ok(bounded_utf8_tail(&decoded, capacity))
}

fn emit_output_segments(
    pending: &mut Vec<u8>,
    output_protocol: &CommandOutputProtocol,
    aws_decoder: Option<&AwsStreamDecoder>,
    progress_slot: Option<&LatestProgress>,
    stream_sender: Option<&SyncSender<CommandStreamEvent>>,
    sensitive_values: &[String],
) -> io::Result<()> {
    let mut segment_start = 0;
    for (index, byte) in pending.iter().enumerate() {
        if !matches!(byte, b'\r' | b'\n') {
            continue;
        }
        if index > segment_start {
            emit_output_segment(
                &pending[segment_start..index],
                output_protocol,
                aws_decoder,
                progress_slot,
                stream_sender,
                sensitive_values,
            )?;
        }
        segment_start = index + 1;
    }
    if segment_start > 0 {
        pending.drain(..segment_start);
    }
    Ok(())
}

fn emit_output_segment(
    segment: &[u8],
    output_protocol: &CommandOutputProtocol,
    aws_decoder: Option<&AwsStreamDecoder>,
    progress_slot: Option<&LatestProgress>,
    stream_sender: Option<&SyncSender<CommandStreamEvent>>,
    sensitive_values: &[String],
) -> io::Result<()> {
    let segment = decode_output_text(segment, output_protocol);
    let event = match output_protocol {
        CommandOutputProtocol::AwsS3(_) => {
            aws_decoder.and_then(|decoder| decoder.decode_line(&segment))
        }
        _ => return Ok(()),
    };
    match event.map(|event| redact_stream_event(event, sensitive_values)) {
        Some(CommandStreamEvent::Progress(progress)) => {
            if let Some(slot) = progress_slot {
                slot.publish(progress);
            }
        }
        Some(event) => {
            if let Some(sender) = stream_sender {
                sender.send(event).map_err(|_| {
                    io::Error::new(io::ErrorKind::BrokenPipe, "stream event observer closed")
                })?;
            }
        }
        None => {}
    }
    Ok(())
}

fn decode_output_text<'a>(
    bytes: &'a [u8],
    output_protocol: &CommandOutputProtocol,
) -> Cow<'a, str> {
    #[cfg(unix)]
    let _ = output_protocol;
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Cow::Borrowed(text);
    }

    // AWS CLI v2 emits high-level `aws s3` transfer lines through the active
    // Windows ANSI code page even when AWS_CLI_OUTPUT_ENCODING is UTF-8. JSON
    // from s3api remains UTF-8 and must not silently accept another encoding.
    #[cfg(windows)]
    if matches!(output_protocol, CommandOutputProtocol::AwsS3(_)) {
        let code_page = unsafe { windows_sys::Win32::Globalization::GetACP() };
        if let Some(text) = decode_windows_code_page(bytes, code_page) {
            return Cow::Owned(text);
        }
    }

    String::from_utf8_lossy(bytes)
}

#[cfg(windows)]
fn decode_windows_code_page(bytes: &[u8], code_page: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::MultiByteToWideChar;

    if bytes.is_empty() {
        return Some(String::new());
    }
    let byte_count = i32::try_from(bytes.len()).ok()?;
    let required = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            byte_count,
            std::ptr::null_mut(),
            0,
        )
    };
    if required <= 0 {
        return None;
    }
    let mut wide = vec![0_u16; usize::try_from(required).ok()?];
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            byte_count,
            wide.as_mut_ptr(),
            required,
        )
    };
    if written != required {
        return None;
    }
    Some(String::from_utf16_lossy(&wide))
}

#[cfg(windows)]
fn windows_ansi_roundtrip(value: &str) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Globalization::{GetACP, WideCharToMultiByte, WC_NO_BEST_FIT_CHARS};

    let code_page = unsafe { GetACP() };
    let wide = std::ffi::OsStr::new(value)
        .encode_wide()
        .collect::<Vec<_>>();
    let wide_len = i32::try_from(wide.len()).ok()?;
    let default_character = *b"?";
    let required = unsafe {
        WideCharToMultiByte(
            code_page,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            wide_len,
            std::ptr::null_mut(),
            0,
            default_character.as_ptr(),
            std::ptr::null_mut(),
        )
    };
    if required <= 0 {
        return None;
    }
    let mut encoded = vec![0_u8; usize::try_from(required).ok()?];
    let written = unsafe {
        WideCharToMultiByte(
            code_page,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            wide_len,
            encoded.as_mut_ptr(),
            required,
            default_character.as_ptr(),
            std::ptr::null_mut(),
        )
    };
    if written != required {
        return None;
    }
    decode_windows_code_page(&encoded, code_page)
}

fn redact_stream_event(
    event: CommandStreamEvent,
    sensitive_values: &[String],
) -> CommandStreamEvent {
    let redact = |value: String| {
        if sensitive_values
            .iter()
            .any(|secret| !secret.is_empty() && value.contains(secret))
        {
            redact_text(&value, sensitive_values.iter().cloned())
        } else {
            value
        }
    };
    match event {
        CommandStreamEvent::Progress(progress) => CommandStreamEvent::Progress(progress),
        CommandStreamEvent::Item(mut item) => {
            item.source = redact(item.source);
            item.destination = item.destination.map(redact);
            CommandStreamEvent::Item(item)
        }
        CommandStreamEvent::Diagnostic(mut diagnostic) => {
            diagnostic.code = diagnostic.code.map(redact);
            diagnostic.message = redact(diagnostic.message);
            CommandStreamEvent::Diagnostic(diagnostic)
        }
        CommandStreamEvent::AwsListPage(_) => event,
    }
}

fn aws_stream_decoder(
    context: &AwsS3StreamContext,
    local_base: Option<PathBuf>,
) -> Option<AwsStreamDecoder> {
    let action = match context.action.as_str() {
        "upload" => "upload",
        "download" => "download",
        "copy" => "copy",
        "move" => "move",
        "delete" => "delete",
        _ => return None,
    };
    #[cfg(windows)]
    let source_root_alias =
        windows_ansi_roundtrip(&context.source_root).filter(|alias| alias != &context.source_root);
    #[cfg(not(windows))]
    let source_root_alias = None;
    #[cfg(windows)]
    let destination_root_alias = context
        .destination_root
        .as_deref()
        .and_then(|root| windows_ansi_roundtrip(root).filter(|alias| alias != root));
    #[cfg(not(windows))]
    let destination_root_alias = None;
    Some(AwsStreamDecoder::with_local_base_and_aliases(
        action,
        context.source_root.clone(),
        source_root_alias,
        context.destination_root.clone(),
        destination_root_alias,
        local_base,
    ))
}

fn activity_fingerprints(paths: &[PathBuf]) -> Vec<ActivityFingerprint> {
    paths
        .iter()
        .take(MAX_ACTIVITY_PATHS)
        .map(|path| activity_fingerprint(path))
        .collect()
}

fn activity_fingerprint(path: &Path) -> ActivityFingerprint {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return ActivityFingerprint::default();
    };
    let mut fingerprint = ActivityFingerprint {
        exists: true,
        bytes: metadata.len(),
        modified_nanos: metadata_modified_nanos(&metadata),
        sampled_entries: 0,
    };
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return fingerprint;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return fingerprint;
    };
    for entry in entries.take(MAX_ACTIVITY_DIRECTORY_ENTRIES).flatten() {
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        fingerprint.sampled_entries = fingerprint.sampled_entries.saturating_add(1);
        fingerprint.bytes = fingerprint.bytes.saturating_add(metadata.len());
        fingerprint.modified_nanos = fingerprint
            .modified_nanos
            .max(metadata_modified_nanos(&metadata));
    }
    fingerprint
}

fn metadata_modified_nanos(metadata: &fs::Metadata) -> Option<u128> {
    metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_nanos())
}

fn bounded_utf8_tail(value: &str, capacity: usize) -> String {
    if value.len() <= capacity {
        return value.to_string();
    }

    let mut start = value.len() - capacity;
    while !value.is_char_boundary(start) {
        start += 1;
    }
    value[start..].to_string()
}

fn append_tail(tail: &mut VecDeque<u8>, bytes: &[u8], capacity: usize) {
    if capacity == 0 {
        return;
    }

    if bytes.len() >= capacity {
        tail.clear();
        tail.extend(bytes[bytes.len() - capacity..].iter().copied());
        return;
    }

    let overflow = tail
        .len()
        .saturating_add(bytes.len())
        .saturating_sub(capacity);
    tail.drain(..overflow);
    tail.extend(bytes.iter().copied());
}

#[cfg(test)]
mod tests {
    use super::{
        append_tail, read_aws_list_frames, read_tail, read_tail_with_progress, LatestProgress,
    };
    #[cfg(windows)]
    use super::{decode_windows_code_page, SystemCommandExecutor};
    use filetools_core::{AwsS3StreamContext, CommandOutputProtocol, CommandStreamEvent};
    #[cfg(windows)]
    use filetools_core::{CancellationFlag, CommandExecutor, CommandPlan};
    use std::{
        collections::VecDeque,
        io::Cursor,
        sync::{mpsc::sync_channel, Arc},
    };
    #[cfg(windows)]
    use std::{path::Path, time::Duration};

    #[test]
    fn append_tail_keeps_only_the_latest_bytes() {
        let mut tail = VecDeque::new();
        append_tail(&mut tail, b"abcdef", 4);
        append_tail(&mut tail, b"gh", 4);
        assert_eq!(tail.into_iter().collect::<Vec<_>>(), b"efgh");
    }

    #[test]
    fn read_tail_starts_at_a_utf8_boundary() {
        let value = read_tail(Cursor::new("a中b".as_bytes()), 3).unwrap();
        assert_eq!(value, "b");
    }

    #[test]
    fn aws_inventory_frames_keep_long_pages_and_detect_a_partial_tail() {
        let complete = format!(
            "- Page: '{{\"Contents\":[{{\"Key\":\"archive/中文%25\\n\\t {}\",\"Size\":3}}],\r\n    \"IsTruncated\":true,\"NextContinuationToken\":\"next\"}}'\r\n  ZPageEnd: true\r\n",
            "file ".repeat(4_000),
        );
        let second = "- Page: '{\"IsTruncated\":false}'\n  ZPageEnd: true\n";
        let (sender, receiver) = sync_channel(2);
        let tail = read_aws_list_frames(
            Cursor::new(format!("{complete}{second}- Page:\r\n")),
            Some(sender),
        )
        .unwrap();
        let CommandStreamEvent::AwsListPage(frame) = receiver.try_recv().unwrap() else {
            panic!("expected an AWS list page");
        };
        let page = filetools_core::decode_aws_list_page(&frame).unwrap();
        assert_eq!(
            page.contents[0].key,
            format!("archive/中文%\n\t {}", "file ".repeat(4_000))
        );
        assert_eq!(page.next_continuation_token.as_deref(), Some("next"));
        let CommandStreamEvent::AwsListPage(frame) = receiver.try_recv().unwrap() else {
            panic!("expected the final AWS list page");
        };
        assert!(
            !filetools_core::decode_aws_list_page(&frame)
                .unwrap()
                .is_truncated
        );
        assert!(receiver.try_recv().is_err());
        assert!(!tail.is_empty());
    }

    #[test]
    fn output_protocol_selects_aws_progress_without_parsing_json_or_untyped_output() {
        let aws_protocol = CommandOutputProtocol::AwsS3(AwsS3StreamContext {
            action: "upload".into(),
            source_root: "D:\\source folder".into(),
            destination_root: Some("s3://sample-bucket/target/".into()),
        });
        let slot = Arc::new(LatestProgress::default());
        read_tail_with_progress(
            Cursor::new(b"Completed 1.5 MiB/3.0 MiB (2.0 MiB/s)\r"),
            1024,
            &aws_protocol,
            Some(slot.clone()),
            None,
            &[],
            std::env::current_dir().ok(),
        )
        .unwrap();
        assert_eq!(slot.take().unwrap().percent_basis_points, Some(5_000));

        for protocol in [
            CommandOutputProtocol::None,
            CommandOutputProtocol::AwsS3ApiJson,
        ] {
            read_tail_with_progress(
                Cursor::new(b"[>] 100% 1/1 1MB/1MB\r"),
                1024,
                &protocol,
                Some(slot.clone()),
                None,
                &[],
                std::env::current_dir().ok(),
            )
            .unwrap();
            assert!(slot.take().is_none());
        }
    }

    #[test]
    fn output_protocol_decodes_native_move_items() {
        let protocol = CommandOutputProtocol::AwsS3(AwsS3StreamContext {
            action: "move".into(),
            source_root: "s3://sample-bucket/source/".into(),
            destination_root: Some("s3://sample-bucket/archive/".into()),
        });
        let (sender, receiver) = sync_channel(1);

        read_tail_with_progress(
            Cursor::new(b"move: s3://sample-bucket/source/a file.txt to s3://sample-bucket/archive/a file.txt\n"),
            1024,
            &protocol,
            None,
            Some(sender),
            &[],
            None,
        )
        .unwrap();

        let CommandStreamEvent::Item(item) = receiver.try_recv().unwrap() else {
            panic!("expected one decoded AWS move item event");
        };
        assert_eq!(item.action, "move");
        assert_eq!(item.source, "s3://sample-bucket/source/a file.txt");
        assert_eq!(
            item.destination.as_deref(),
            Some("s3://sample-bucket/archive/a file.txt")
        );
    }

    #[cfg(windows)]
    #[test]
    fn aws_stream_decodes_windows_ansi_cjk_item_lines_before_identity_matching() {
        assert_eq!(
            decode_windows_code_page(&[0xc4, 0xea], 936).as_deref(),
            Some("年")
        );
        let protocol = CommandOutputProtocol::AwsS3(AwsS3StreamContext {
            action: "upload".into(),
            source_root: r"D:\test".into(),
            destination_root: Some("s3://sample-bucket/target/".into()),
        });
        let (sender, receiver) = sync_channel(4);
        let output = read_tail_with_progress(
            Cursor::new(
                b"upload: D:\\test\\2026\xc4\xea.txt to s3://sample-bucket/target/2026\xc4\xea.txt\r\n",
            ),
            1024,
            &protocol,
            None,
            Some(sender),
            &[],
            None,
        )
        .unwrap();

        assert!(output.contains("2026年.txt"));
        let CommandStreamEvent::Item(item) = receiver.try_recv().unwrap() else {
            panic!("expected one decoded AWS item event");
        };
        assert_eq!(item.source, r"D:\test\2026年.txt");
        assert_eq!(
            item.destination.as_deref(),
            Some("s3://sample-bucket/target/2026年.txt")
        );
    }

    #[cfg(windows)]
    #[test]
    fn aws_stream_matches_a_windows_ansi_lossy_local_root_alias() {
        use windows_sys::Win32::Globalization::GetACP;

        if unsafe { GetACP() } != 936 {
            return;
        }
        let protocol = CommandOutputProtocol::AwsS3(AwsS3StreamContext {
            action: "upload".into(),
            source_root: r"D:\test\source®".into(),
            destination_root: Some("s3://sample-bucket/target/".into()),
        });
        let (sender, receiver) = sync_channel(1);

        read_tail_with_progress(
            Cursor::new(
                b"upload: D:\\test\\source?\\file.txt to s3://sample-bucket/target/file.txt\r\n",
            ),
            1024,
            &protocol,
            None,
            Some(sender),
            &[],
            Some(std::path::PathBuf::from(r"D:\fixtures\build\app")),
        )
        .unwrap();

        let CommandStreamEvent::Item(item) = receiver.try_recv().unwrap() else {
            panic!("expected one decoded AWS item event");
        };
        assert_eq!(item.source, r"D:\test\source?\file.txt");
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires an explicitly configured live OBS upload prefix"]
    fn live_aws_recursive_upload_emits_complete_cjk_item_evidence() {
        let required = |name: &str| {
            std::env::var(name).unwrap_or_else(|_| panic!("missing live test variable {name}"))
        };
        let program = required("FILETOOLS_LIVE_AWS_CLI");
        let profile = required("FILETOOLS_LIVE_AWS_PROFILE");
        let endpoint = required("FILETOOLS_LIVE_AWS_ENDPOINT");
        let region = required("FILETOOLS_LIVE_AWS_REGION");
        let source = required("FILETOOLS_LIVE_AWS_SOURCE");
        let destination = required("FILETOOLS_LIVE_AWS_DESTINATION");
        let expected_items = required("FILETOOLS_LIVE_AWS_EXPECTED_ITEMS")
            .parse::<usize>()
            .expect("live expected item count must be an integer");
        assert!(Path::new(&source).is_absolute());
        assert!(destination.starts_with("s3://"));

        let mut plan = CommandPlan::new(program, Duration::from_secs(180));
        plan.args = vec![
            "--profile".into(),
            profile,
            "--endpoint-url".into(),
            endpoint,
            "--region".into(),
            region,
            "--no-cli-pager".into(),
            "--color".into(),
            "off".into(),
            "s3".into(),
            "cp".into(),
            source.clone(),
            destination.clone(),
            "--recursive".into(),
            "--checksum-algorithm".into(),
            "SHA256".into(),
        ];
        plan.environment
            .insert("AWS_CLI_OUTPUT_ENCODING".into(), "UTF-8".into());
        plan.output_protocol = CommandOutputProtocol::AwsS3(AwsS3StreamContext {
            action: "upload".into(),
            source_root: source,
            destination_root: Some(destination),
        });
        let executor = SystemCommandExecutor::new();
        let cancellation = CancellationFlag::default();
        let mut items = Vec::new();
        let output = executor
            .execute_with_stream_observer(
                &plan,
                &cancellation,
                &mut |event| {
                    if let CommandStreamEvent::Item(item) = event {
                        items.push(item);
                    }
                    Ok(())
                },
                &mut |_| Ok(()),
            )
            .unwrap();

        assert_eq!(output.exit_code, Some(0), "{}", output.stderr_tail);
        assert_eq!(items.len(), expected_items, "{}", output.stdout_tail);
        assert!(items.iter().all(|item| {
            !item.source.contains('\u{fffd}')
                && item
                    .destination
                    .as_deref()
                    .is_some_and(|value| !value.contains('\u{fffd}'))
        }));
    }
}
