use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex, OnceLock, Weak},
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    codex::{OperationCancellation, ProfileAccountProvider},
    PollSnapshot, ProfileExecutionContext, Settings, SettingsStore, UsageError, UsageProfileId,
    UsageProfileRoot,
};

const MAX_LOG_BYTES: u64 = 1024 * 1024;
static LOGGER_GATES: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();

/// A stable diagnostic code that can be logged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticCode {
    /// Codex CLI check failure.
    CliUnavailable,
    /// An RPC request failure.
    RpcFailed,
    /// Indicates a login state issue.
    LoginUnavailable,
    /// Indicates a problem with the configuration file.
    SettingsInvalid,
    /// Reports the result of checking for proxy presence.
    ProxyPresence,
    /// Reports the result of checking taskbar compatibility.
    TaskbarCheck,
    /// Reports the result of the taskbar rendering stage.
    TaskbarRender,
    /// Indicates failure in rendering the usage detail popup or the tray menu.
    PopupRender,
    /// Represents the aggregated state of usage profiles.
    Profiles,
    /// Indicates a failure in safely performing usage history operations.
    UsageHistory,
}

/// Provides a fixed operation code for usage history diagnostics.
///
/// Provides a fixed operation code for usage history diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageHistoryOperation {
    /// Represents the task of reading the usage history file.
    Load,
    /// Represents the task of saving the usage history file.
    Save,
    /// Represents the task of validating and recording received usage samples.
    Record,
}

impl UsageHistoryOperation {
    fn as_str(self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Save => "save",
            Self::Record => "record",
        }
    }
}

impl DiagnosticCode {
    fn as_str(self) -> &'static str {
        match self {
            Self::CliUnavailable => "cli_unavailable",
            Self::RpcFailed => "rpc_failed",
            Self::LoginUnavailable => "login_unavailable",
            Self::SettingsInvalid => "settings_invalid",
            Self::ProxyPresence => "proxy_presence",
            Self::TaskbarCheck => "taskbar_check",
            Self::TaskbarRender => "taskbar_render",
            Self::PopupRender => "popup_render",
            Self::Profiles => "profiles",
            Self::UsageHistory => "usage_history",
        }
    }
}

/// Represents a safe diagnostic event information.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SafeDiagnostic {
    /// Checks for the existence of the CLI file path.
    Cli { path: PathBuf, exists: bool },
    /// Represents a stable error code for RPC.
    Rpc { code: DiagnosticCode },
    /// Represents the authentication file path and its existence.
    Login { auth_path: PathBuf, exists: bool },
    /// Reports the result of processing the configuration file.
    Settings { valid: bool },
    /// Indicates whether a proxy has been configured.
    Proxy { present: bool },
    /// Reports the success of the taskbar check.
    Taskbar { available: bool },
    /// Reports the result of the taskbar rendering stage and a non-sensitive operating system error
    /// code.
    TaskbarRender {
        stage: &'static str,
        error_code: Option<i32>,
    },
    /// Reports a non-sensitive operating system error, recording only the popup surface and
    /// rendering stage.
    PopupRender {
        /// Indicates a failed fixed surface classification.
        surface: &'static str,
        /// Indicates a failed fixed rendering stage.
        stage: &'static str,
        /// The operating system provides a numeric error code.
        error_code: Option<i32>,
    },
    /// Aggregates counts only for valid settings and profile statuses.
    ///
    /// Each value is limited to a maximum of 8, which is the support time when recording, and
    /// cannot include names, identifiers, paths, or account information.
    Profiles {
        /// Indicates whether the configuration file is valid.
        settings_valid: bool,
        /// The number of profiles, including the system profile.
        configured: u8,
        /// The number of profiles that are in a normal state after the last polling.
        ok: u8,
        /// The number of profiles that require login.
        login_required: u8,
        /// The number of profiles with failed request states classified as safe.
        request_failed: u8,
    },
    /// A failure diagnostic that contains only fixed codes for usage history operations.
    UsageHistory {
        /// A fixed classification of failed history operations.
        operation: UsageHistoryOperation,
    },
}

/// A local diagnostic log recorder that removes sensitive information.
#[derive(Clone, Debug)]
pub struct DiagnosticLogger {
    path: PathBuf,
    gate: Arc<Mutex<()>>,
}

impl DiagnosticLogger {
    /// Creates a diagnostic log recorder using the default temporary directory.
    pub fn new() -> Self {
        Self::for_path(std::env::temp_dir().join("codex-peek.log"))
    }

    /// Creates a diagnostic log recorder using the specified path.
    ///
    /// The parent directory of the `path` is created only during the first recording. The returned
    /// recorder serializes the logs on the same path within the process and rotates them to
    /// `.log.1` once when the size exceeds 1 MiB.
    pub fn for_path(path: impl Into<PathBuf>) -> Self {
        let path = normalized_path(path.into());
        Self {
            gate: shared_gate(&path),
            path,
        }
    }

    /// Records stable code and controlled descriptions in a single line.
    fn record(&self, code: DiagnosticCode, description: &str) -> io::Result<()> {
        let _gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut line = format!(
            "{} {} {}\n",
            unix_now(),
            code.as_str(),
            sanitize(description)
        );
        line.truncate(line.trim_end_matches('\n').len());
        truncate_at_char_boundary(&mut line, (MAX_LOG_BYTES.saturating_sub(1)) as usize);
        line.push('\n');
        let existing = fs::metadata(&self.path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        if existing.saturating_add(line.len() as u64) > MAX_LOG_BYTES && self.path.exists() {
            let backup = self.path.with_extension("log.1");
            let _ = fs::remove_file(&backup);
            fs::rename(&self.path, backup)?;
        }
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())
    }

    /// Records the safe model with the minimum required information.
    ///
    /// Log only the paths, boolean values, and stable codes allowed by `event` . Never log tokens,
    /// account identifiers, email addresses, proxy values, or raw RPC data. Report file I/O
    /// failures to the caller.
    pub fn record_safe(&self, event: SafeDiagnostic) -> io::Result<()> {
        match event {
            SafeDiagnostic::Cli { path, exists } => self.record(
                DiagnosticCode::CliUnavailable,
                &format!("path={} exists={exists}", path.display()),
            ),
            SafeDiagnostic::Rpc { code } => self.record(code, "request_failed"),
            SafeDiagnostic::Login { auth_path, exists } => self.record(
                DiagnosticCode::LoginUnavailable,
                &format!("auth_path={} exists={exists}", auth_path.display()),
            ),
            SafeDiagnostic::Settings { valid } => {
                self.record(DiagnosticCode::SettingsInvalid, &format!("valid={valid}"))
            }
            SafeDiagnostic::Proxy { present } => {
                self.record(DiagnosticCode::ProxyPresence, &format!("present={present}"))
            }
            SafeDiagnostic::Taskbar { available } => self.record(
                DiagnosticCode::TaskbarCheck,
                &format!("available={available}"),
            ),
            SafeDiagnostic::TaskbarRender { stage, error_code } => self.record(
                DiagnosticCode::TaskbarRender,
                &format!("stage={stage} error_code={error_code:?}"),
            ),
            SafeDiagnostic::PopupRender {
                surface,
                stage,
                error_code,
            } => self.record(
                DiagnosticCode::PopupRender,
                &format!("surface={surface} stage={stage} error_code={error_code:?}"),
            ),
            SafeDiagnostic::Profiles {
                settings_valid,
                configured,
                ok,
                login_required,
                request_failed,
            } => self.record(
                DiagnosticCode::Profiles,
                &format!(
                    "settings_valid={settings_valid} configured={} ok={} login_required={} request_failed={}",
                    configured.min(8),
                    ok.min(8),
                    login_required.min(8),
                    request_failed.min(8),
                ),
            ),
            SafeDiagnostic::UsageHistory { operation } => {
                self.record(DiagnosticCode::UsageHistory, operation.as_str())
            }
        }
    }
}

fn normalized_path(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

fn shared_gate(path: &Path) -> Arc<Mutex<()>> {
    let gates = LOGGER_GATES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut gates = gates.lock().unwrap_or_else(|error| error.into_inner());
    gates.retain(|_, gate| gate.strong_count() > 0);
    if let Some(gate) = gates.get(path).and_then(Weak::upgrade) {
        return gate;
    }
    let gate = Arc::new(Mutex::new(()));
    gates.insert(path.to_path_buf(), Arc::downgrade(&gate));
    gate
}

fn truncate_at_char_boundary(value: &mut String, max_bytes: usize) {
    if value.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
}

impl Default for DiagnosticLogger {
    fn default() -> Self {
        Self::new()
    }
}

trait DiagnosticEventSink: Send + 'static {
    fn record(&self, event: SafeDiagnostic) -> io::Result<()>;
}

impl DiagnosticEventSink for DiagnosticLogger {
    fn record(&self, event: SafeDiagnostic) -> io::Result<()> {
        self.record_safe(event)
    }
}

enum DiagnosticWriterCommand {
    Event(SafeDiagnostic),
    Stop,
}

/// The diagnostic event from the UI thread is received by a limited queue and processed by a file
/// logging worker.
///
/// `enqueue` does not perform file system I/O or waiting. If the queue is full or the worker has
/// terminated, the event is safely discarded, and `false` is returned. `stop` drains all previous
/// events and joins the worker only from the exit path.
pub struct AsyncDiagnosticWriter {
    commands: mpsc::SyncSender<DiagnosticWriterCommand>,
    worker: Option<JoinHandle<io::Result<()>>>,
}

impl AsyncDiagnosticWriter {
    /// Starts an asynchronous diagnostic logger with the specified logger and queue capacity.
    ///
    /// `capacity` is adjusted to a minimum of 1. After returning, all file creation, rotation, and
    /// appending are performed only by a dedicated worker, and the UI caller only checks the
    /// `enqueue` queue submission result.
    pub fn start(logger: DiagnosticLogger, capacity: usize) -> Self {
        Self::start_with_sink(logger, capacity)
    }

    /// Submits diagnostic events to a limited worker queue without waiting for them.
    ///
    /// Returns `true` if successful, and `false` if the queue is full or the worker has terminated.
    /// Does not create any other diagnostic events recursively to record failures, and does not
    /// access the file system.
    pub fn enqueue(&self, event: SafeDiagnostic) -> bool {
        self.commands
            .try_send(DiagnosticWriterCommand::Event(event))
            .is_ok()
    }

    /// Processes all submitted events and waits for the worker to terminate.
    ///
    /// Submit termination command and join are blocked if they exist, so they are called only in
    /// the application shutdown. The worker returns a safe `io::Error` if the first file I/O error
    /// or panic occurs.
    pub fn stop(mut self) -> io::Result<()> {
        let _ = self.commands.send(DiagnosticWriterCommand::Stop);
        join_diagnostic_worker(self.worker.take())
    }

    fn start_with_sink(sink: impl DiagnosticEventSink, capacity: usize) -> Self {
        let (commands, receiver) = mpsc::sync_channel(capacity.max(1));
        let worker = thread::spawn(move || diagnostic_writer_loop(sink, receiver));
        Self {
            commands,
            worker: Some(worker),
        }
    }
}

impl Drop for AsyncDiagnosticWriter {
    fn drop(&mut self) {
        let _ = self.commands.try_send(DiagnosticWriterCommand::Stop);
        drop(self.worker.take());
    }
}

fn diagnostic_writer_loop(
    sink: impl DiagnosticEventSink,
    receiver: mpsc::Receiver<DiagnosticWriterCommand>,
) -> io::Result<()> {
    let mut first_error = None;
    while let Ok(command) = receiver.recv() {
        match command {
            DiagnosticWriterCommand::Event(event) if first_error.is_none() => {
                if let Err(error) = sink.record(event) {
                    first_error = Some(error);
                }
            }
            DiagnosticWriterCommand::Event(_) => {}
            DiagnosticWriterCommand::Stop => break,
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn join_diagnostic_worker(worker: Option<JoinHandle<io::Result<()>>>) -> io::Result<()> {
    match worker {
        Some(worker) => worker
            .join()
            .map_err(|_| io::Error::other("diagnostic writer worker panicked"))?,
        None => Ok(()),
    }
}

/// This is a non-sensitive aggregation of all verified diagnostic profiles and system profile
/// results.
///
/// Profile name, internal identifier, management path, and usage payload are not stored. Each
/// aggregate sum is always equal to `configured` and `system_result` contains only the safe error
/// type needed for existing diagnostic summaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileDiagnosticRun {
    /// The number of system profiles, including the system profile, is configured.
    pub configured: u8,
    /// The number of profiles that were successfully queried is ok.
    pub ok: u8,
    /// The number of profiles that require login is login_required.
    pub login_required: u8,
    /// The number of profiles that failed RPC or failed to verify the startup path is
    /// request_failed.
    pub request_failed: u8,
    /// This is the system profile result used to generate the existing CLI, app-server, and login
    /// summaries.
    pub system_result: Result<(), UsageError>,
}

impl ProfileDiagnosticRun {
    /// This function returns a `SafeDiagnostic` event, including only the valid settings and
    /// aggregate count.
    pub fn safe_diagnostic(self, settings_valid: bool) -> SafeDiagnostic {
        SafeDiagnostic::Profiles {
            settings_valid,
            configured: self.configured,
            ok: self.ok,
            login_required: self.login_required,
            request_failed: self.request_failed,
        }
    }
}

/// This function diagnoses profile contexts sequentially, using a provider for profiles that have
/// passed startup recovery and verification.
///
/// The `configured` field includes profiles that were excluded from verification. The function
/// queries profiles in the `contexts` order synchronously, using a new cancellation token for each
/// call. Configuration profiles that are not present in the context are aggregated into
/// `request_failed` , ensuring that the aggregate counts match, and no names, paths, or account
/// information, or original RPC responses are returned.
pub fn diagnose_profile_contexts(
    provider: &dyn ProfileAccountProvider,
    configured: u8,
    contexts: &[ProfileExecutionContext],
) -> ProfileDiagnosticRun {
    let checked = contexts.len().min(crate::MAX_USAGE_PROFILES) as u8;
    let configured = configured.min(crate::MAX_USAGE_PROFILES as u8).max(checked);
    let mut run = ProfileDiagnosticRun {
        configured,
        ok: 0,
        login_required: 0,
        request_failed: configured.saturating_sub(checked),
        system_result: Err(UsageError::RequestFailed),
    };

    for context in contexts.iter().take(usize::from(checked)) {
        let result = provider.fetch_profile(context, false, OperationCancellation::default());
        if context.id() == UsageProfileId::System {
            run.system_result = result.as_ref().map(|_| ()).map_err(|error| *error);
        }
        match result {
            Ok(_) => run.ok = run.ok.saturating_add(1),
            Err(UsageError::NotLoggedIn | UsageError::AuthenticationExpired) => {
                run.login_required = run.login_required.saturating_add(1);
            }
            Err(_) => run.request_failed = run.request_failed.saturating_add(1),
        }
    }
    run
}

/// This function passes the polling state of a profile to the profile diagnostic input, which is
/// non-sensitive.
///
/// Profile name, management path, and account identifier are not stored. The `snapshot` only
/// contains the usage/error status that has already been safely classified, and `login_required` is
/// the result of the runtime login operation.
#[derive(Clone, Debug)]
pub struct ProfileDiagnosticSnapshot {
    /// This is a number-based identifier that connects the configuration catalog and polling state.
    pub id: UsageProfileId,
    /// This is a current independent polling copy of the profile.
    pub snapshot: Option<PollSnapshot>,
    /// This is the recent login cancellation or authentication failure status.
    pub login_required: bool,
}

/// This function aggregates the profile diagnostics into an aggregate-only diagnostic event,
/// connecting the configuration catalog and profile-specific safe snapshots.
///
/// The profile name within `settings` and the management path derived from `root` are used only
/// while verifying a valid execution context, and are not copied to the return value. Configuration
/// profiles not present in `profiles` are not included in the state count, and all output counts
/// are limited to a maximum of 8 even in the logging stage.
pub fn aggregate_profile_diagnostics(
    settings_valid: bool,
    settings: &Settings,
    root: &UsageProfileRoot,
    profiles: &[ProfileDiagnosticSnapshot],
) -> SafeDiagnostic {
    let ids = std::iter::once(UsageProfileId::System).chain(
        settings
            .usage_profiles
            .managed()
            .iter()
            .map(|profile| profile.id()),
    );
    let mut ok = 0_u8;
    let mut login_required = 0_u8;
    let mut request_failed = 0_u8;
    for id in ids {
        let context_valid = match id {
            UsageProfileId::System => true,
            UsageProfileId::Managed(_) => ProfileExecutionContext::managed(root, id).is_ok(),
        };
        if !context_valid {
            request_failed = request_failed.saturating_add(1);
            continue;
        }
        let Some(profile) = profiles.iter().find(|profile| profile.id == id) else {
            continue;
        };
        let authentication_failed = profile.login_required
            || profile.snapshot.as_ref().is_some_and(|snapshot| {
                matches!(
                    snapshot.last_error,
                    Some(UsageError::NotLoggedIn | UsageError::AuthenticationExpired)
                )
            });
        if authentication_failed {
            login_required = login_required.saturating_add(1);
        } else if profile
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.last_error.is_some())
        {
            request_failed = request_failed.saturating_add(1);
        } else if profile
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.usage.is_some())
        {
            ok = ok.saturating_add(1);
        }
    }

    SafeDiagnostic::Profiles {
        settings_valid,
        configured: (settings.usage_profiles.managed().len() + 1).min(8) as u8,
        ok,
        login_required,
        request_failed,
    }
}

/// This function validates the settings file without modifying it, generating a safe diagnostic
/// log.
///
/// If the setting file is not found in `store` , it is considered valid based on the default
/// settings. Validity is logged by the `logger` to the extent possible, and file read errors are
/// returned. Damaged files are not recovered or moved.
pub fn inspect_settings_for_diagnostics(
    store: &SettingsStore,
    logger: &DiagnosticLogger,
) -> io::Result<bool> {
    let valid = store.inspect_validity()?;
    let _ = logger.record_safe(SafeDiagnostic::Settings { valid });
    Ok(valid)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn sanitize(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    if [
        "bearer",
        "authorization",
        "token",
        "secret",
        "credential",
        "account",
        "email",
        "proxy",
    ]
    .iter()
    .any(|key| lower.contains(key))
    {
        return "[redacted]".to_owned();
    }
    let one_line = value.replace(['\r', '\n'], " ");
    let mut hide_next = false;
    one_line
        .split_whitespace()
        .map(|word| {
            let lower = word.to_ascii_lowercase();
            let redact = hide_next
                || lower == "bearer"
                || lower.starts_with("bearer=")
                || lower.contains("token=")
                || lower.contains("secret=")
                || lower.contains("credential=")
                || lower.contains("account=")
                || lower.contains("email=")
                || lower.contains("proxy=")
                || lower.contains('@');
            hide_next = lower == "bearer";
            if redact {
                "[redacted]"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{mpsc, Arc, Mutex},
        thread,
        time::Duration,
    };

    use super::{
        sanitize, AsyncDiagnosticWriter, DiagnosticEventSink, DiagnosticLogger, SafeDiagnostic,
    };

    struct ThreadRecordingSink {
        caller: thread::ThreadId,
        called: mpsc::Sender<thread::ThreadId>,
    }

    impl DiagnosticEventSink for ThreadRecordingSink {
        fn record(&self, _event: SafeDiagnostic) -> io::Result<()> {
            let worker = thread::current().id();
            assert_ne!(worker, self.caller);
            self.called.send(worker).unwrap();
            Ok(())
        }
    }

    #[derive(Clone)]
    struct CountingSink {
        events: Arc<Mutex<Vec<SafeDiagnostic>>>,
    }

    impl DiagnosticEventSink for CountingSink {
        fn record(&self, event: SafeDiagnostic) -> io::Result<()> {
            self.events.lock().unwrap().push(event);
            Ok(())
        }
    }

    #[test]
    fn default_logger_uses_codex_peek_log_name() {
        assert_eq!(
            DiagnosticLogger::new().path,
            std::env::temp_dir().join("codex-peek.log")
        );
    }

    #[test]
    fn async_enqueue_never_calls_the_sink_on_the_ui_thread() {
        let (called, observed) = mpsc::channel();
        let writer = AsyncDiagnosticWriter::start_with_sink(
            ThreadRecordingSink {
                caller: thread::current().id(),
                called,
            },
            4,
        );

        assert!(writer.enqueue(SafeDiagnostic::Settings { valid: false }));
        observed.recv_timeout(Duration::from_secs(2)).unwrap();
        writer.stop().unwrap();
    }

    #[test]
    fn async_shutdown_drains_events_and_joins_the_worker() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let writer = AsyncDiagnosticWriter::start_with_sink(
            CountingSink {
                events: Arc::clone(&events),
            },
            8,
        );
        assert!(writer.enqueue(SafeDiagnostic::Settings { valid: true }));
        assert!(writer.enqueue(SafeDiagnostic::Proxy { present: false }));
        assert!(writer.enqueue(SafeDiagnostic::Taskbar { available: true }));

        writer.stop().unwrap();

        assert_eq!(events.lock().unwrap().len(), 3);
    }

    #[test]
    fn sanitizer_removes_json_camel_snake_colon_and_spaced_secrets() {
        let value = sanitize(
            r#"{"accessToken":"secret","account_id":"abc","email":"a@b.com","proxy" : "http://proxy"} authorization: Bearer token refresh_token = xyz"#,
        );
        for secret in ["secret", "abc", "a@b.com", "http://proxy", "xyz"] {
            assert!(!value.contains(secret), "{value}");
        }
    }
}
