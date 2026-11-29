//! Application layer that combines runtime services with the Windows UI.

use std::{
    collections::HashSet,
    ffi::OsString,
    io,
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::{
    aggregate_profile_diagnostics,
    codex::{locate_supported_cli, AppServerUsageProvider},
    diagnose_profile_contexts,
    domain::{
        format_russian_duration, reset_credits_label, reset_unavailable_label, russian_plural,
        DurationUnit, ResetDateTime,
    },
    inspect_settings_for_diagnostics, localized_text, prepare_and_spawn_update_helper,
    run_update_helper_mode, signal_restart_ready, take_restart_ready_argument,
    windows::{
        autostart::{set_autostart, WindowsRegistry},
        initial_widget_visible, native, profile_taskbar_tooltip, resolve_windows_language, taskbar,
        time::local_reset_time,
        ConsumptionPaceState, ConsumptionPaceView, ForecastView, LaunchMode, ProfileUsageStatus,
        UiAction, UiBackend, UiSettings, UsageProfileView, UsageRowView, WidgetDataState,
        WidgetViewModel,
    },
    AsyncDiagnosticWriter, ConsumptionPaceAssessment, ConsumptionPaceLevel,
    CorrelatedProfileSettingsEvent, DiagnosticCode, DiagnosticLogger, ForecastResult, Language,
    LanguagePreference, LocalizationKey, NativeProfileFileSystem, PollSnapshot, PollTrigger,
    ProfileDiagnosticRun, ProfileDiagnosticSnapshot, ProfileExecutionContext, ProfilePollEvent,
    ProfilePollingService, ProfileSettingsMutation, ProfileSettingsOperation,
    ProfileSettingsRequestId, ProfileSettingsService, ProfileValidationError, ResetCredits,
    SafeDiagnostic, SelfUpdateError, Settings, SettingsStore, UpdateCheckIntent, UpdateCheckNotice,
    UpdateCheckStart, UpdateChecker, UpdatePresentation, UpdatePresentationStatus,
    UpdateUserAction, UreqHttpClient, UreqSelfUpdateHttpClient, UsageError, UsageForecastService,
    UsageHistoryStore, UsageProfileId, UsageProfileRoot, UsageWindow, WindowKind,
};

/// Executes command-line mode diagnostics or native applications.
pub fn run(arguments: impl IntoIterator<Item = OsString>) -> io::Result<()> {
    let mut arguments = arguments.into_iter().collect::<Vec<_>>();
    if run_update_helper_mode(arguments.clone())
        .map_err(|_| io::Error::other("self-update helper failed"))?
        .is_some()
    {
        return Ok(());
    }
    let restart_ready = take_restart_ready_argument(&mut arguments)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid update handshake"))?;
    let arguments = arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let mode = LaunchMode::parse(arguments.iter())
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
    if mode == LaunchMode::Diagnose {
        native::attach_parent_console();
        return run_safe_diagnostics(true).map(|_| ());
    }

    let _instance_guard = native::acquire_single_instance()?;
    let store = SettingsStore::new();
    let settings = store.load()?;
    let startup_hidden =
        !initial_widget_visible(mode, settings.startup_view, settings.widget_visible)
            && settings.widget_visible;
    let relaunch_args = relaunch_args_for_mode(mode);
    let mut runtime = AppRuntime::new(
        store,
        settings,
        startup_hidden,
        relaunch_args,
        restart_ready,
    )?;
    runtime.start_automatic_update_check();
    let result = native::run(&mut runtime);
    runtime.shutdown();
    result
}

fn is_official_release_build() -> bool {
    is_official_release_marker(option_env!("CODEX_PEEK_OFFICIAL_BUILD"))
}

fn is_official_release_marker(value: Option<&str>) -> bool {
    value == Some("1")
}

fn relaunch_args_for_mode(mode: LaunchMode) -> Vec<OsString> {
    match mode {
        LaunchMode::Startup => vec![OsString::from("--startup")],
        LaunchMode::Normal | LaunchMode::Diagnose => Vec::new(),
    }
}

/// A command to adjust the ordering between persistence events and account worker events for
/// profile settings.
///
/// The command includes only a validated numeric identifier and the execution context. The profile
/// name is temporarily passed only in the settings save command and is not stored for diagnostics
/// or account status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileRuntimeCommand {
    /// The change to submit to the ordered sequence settings worker.
    Settings(ProfileSettingsMutation),
    /// Registers the persistently added profile context with the polling worker.
    AddPollContext(ProfileExecutionContext),
    /// Changes the target of the polling worker's display.
    SelectPoll(UsageProfileId),
    /// Refreshes the selected profile to the policy specified for it.
    RefreshSelected(PollTrigger),
    /// Submits the login for the specified profile to the polling worker.
    Login(UsageProfileId),
    /// Submits the logout for the specified profile to the polling worker.
    Logout(UsageProfileId),
    /// Stops the ongoing work for the profile before deletion.
    Quiesce(UsageProfileId),
    /// Reactivates the existing profile polling state after a failed persistence delete.
    Resume(UsageProfileId),
    /// Removes the profile state from the polling worker after persistence delete is complete.
    Remove(UsageProfileId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingProfileOperation {
    Settings {
        operation: ProfileSettingsOperation,
        request_id: Option<ProfileSettingsRequestId>,
        login_after_add: bool,
    },
    Login(UsageProfileId),
    Logout(UsageProfileId),
    DeleteQuiesce(UsageProfileId),
    DeleteSettings {
        id: UsageProfileId,
        request_id: Option<ProfileSettingsRequestId>,
    },
}

/// Adjusts the pure state transition between profile runtime requests and the completion events of
/// the two serial workers.
///
/// Input is validated `Settings` , an app-specific `UsageProfileRoot` , and formatted completion
/// events. The return command must be submitted to the asynchronous worker, and this type itself
/// does not perform file, network, or Codex authentication I/O. The rendering target settings are
/// not modified before a successful settings event.
pub struct ProfileRuntimeState {
    settings: Settings,
    root: UsageProfileRoot,
    pending: Option<PendingProfileOperation>,
    login_required: HashSet<UsageProfileId>,
}

impl ProfileRuntimeState {
    /// Generates the runtime adjustment state from the persisted settings and the app-specific
    /// profile root.
    ///
    /// Does not read from disk or authentication files, and assumes that the selected state is the
    /// value persistently stored in the passed settings.
    pub fn new(settings: Settings, root: UsageProfileRoot) -> Self {
        Self {
            settings,
            root,
            pending: None,
            login_required: HashSet::new(),
        }
    }

    /// Returns the settings reflecting the most durable successful event.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Returns whether a profile change or account operation is pending.
    pub fn mutation_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Returns whether a recent login cancellation or authentication failure occurred in the
    /// specified profile.
    pub fn login_required(&self, id: UsageProfileId) -> bool {
        self.login_required.contains(&id)
    }

    /// Validates the new profile name and generates an add command for the settings worker.
    ///
    /// The profile context is created only after a successful `Added` event, and browser logins are
    /// not scheduled. To request adding with login confirmation, use
    /// `request_add_with_login_confirmation` .
    pub fn request_add(
        &mut self,
        label: String,
    ) -> Result<Vec<ProfileRuntimeCommand>, ProfileValidationError> {
        self.request_add_with_login_confirmation(label, false)
    }

    /// Adds the new profile and saves it only if explicitly confirmed, and then reserves a login if
    /// necessary.
    ///
    /// Even if `login_confirmed` is false, profile addition continues, and the login required state
    /// remains. When it is true, no execution context or login command is created before the
    /// settings save succeeds.
    pub fn request_add_with_login_confirmation(
        &mut self,
        label: String,
        login_confirmed: bool,
    ) -> Result<Vec<ProfileRuntimeCommand>, ProfileValidationError> {
        self.require_idle()?;
        let mut catalog = self.settings.usage_profiles.clone();
        let normalized = catalog.add(&label)?.label().to_owned();
        self.pending = Some(PendingProfileOperation::Settings {
            operation: ProfileSettingsOperation::Add,
            request_id: None,
            login_after_add: login_confirmed,
        });
        Ok(vec![ProfileRuntimeCommand::Settings(
            ProfileSettingsMutation::Add { label: normalized },
        )])
    }

    /// Validates the system or administrator profile name and generates a rename command for the
    /// settings worker.
    ///
    /// Passes only the validated name to the durable settings worker; before the success event, it
    /// does not modify the local display name, selection ID, execution context, or CLI/IDE account
    /// status.
    pub fn request_rename(
        &mut self,
        id: UsageProfileId,
        label: String,
    ) -> Result<Vec<ProfileRuntimeCommand>, ProfileValidationError> {
        self.require_idle()?;
        let mut catalog = self.settings.usage_profiles.clone();
        catalog.rename(id, &label)?;
        let normalized = match id {
            UsageProfileId::System => catalog
                .system_label()
                .ok_or(ProfileValidationError::InvalidId)?
                .to_owned(),
            UsageProfileId::Managed(_) => catalog
                .managed()
                .iter()
                .find(|profile| profile.id() == id)
                .ok_or(ProfileValidationError::InvalidId)?
                .label()
                .to_owned(),
        };
        self.pending = Some(PendingProfileOperation::Settings {
            operation: ProfileSettingsOperation::Rename,
            request_id: None,
            login_after_add: false,
        });
        Ok(vec![ProfileRuntimeCommand::Settings(
            ProfileSettingsMutation::Rename {
                id,
                label: normalized,
            },
        )])
    }

    /// Generates a select command based on the validated changes.
    ///
    /// Maintains the current rendering selection before the success event.
    pub fn request_select(
        &mut self,
        id: UsageProfileId,
    ) -> Result<Vec<ProfileRuntimeCommand>, ProfileValidationError> {
        self.require_idle()?;
        let mut catalog = self.settings.usage_profiles.clone();
        catalog.select(id)?;
        self.pending = Some(PendingProfileOperation::Settings {
            operation: ProfileSettingsOperation::Select,
            request_id: None,
            login_after_add: false,
        });
        Ok(vec![ProfileRuntimeCommand::Settings(
            ProfileSettingsMutation::Select { id },
        )])
    }

    /// Validates the deletion target and first generates a polling stop command.
    ///
    /// The delete configuration command is created after the `ProfileQuiesced` event for the same
    /// identifier.
    pub fn request_delete(
        &mut self,
        id: UsageProfileId,
    ) -> Result<Vec<ProfileRuntimeCommand>, ProfileValidationError> {
        self.require_idle()?;
        let mut catalog = self.settings.usage_profiles.clone();
        catalog.remove(id)?;
        self.pending = Some(PendingProfileOperation::DeleteQuiesce(id));
        Ok(vec![ProfileRuntimeCommand::Quiesce(id)])
    }

    /// Validates an existing profile login request that has not been confirmed, but does not
    /// generate any operations.
    ///
    /// Once the UI has confirmed the browser account, it must pass `true` to
    /// `request_login_with_confirmation` . This compatibility method always returns without running
    /// a sign-in command to prevent bypassing confirmation.
    pub fn request_login(
        &mut self,
        id: UsageProfileId,
    ) -> Result<Vec<ProfileRuntimeCommand>, ProfileValidationError> {
        self.request_login_with_confirmation(id, false)
    }

    /// Generates a command to submit the verified login of an existing profile to the serial
    /// account worker.
    ///
    /// If `confirmed` is false, only the profile ID is validated, and the state or command is not
    /// modified. Only when it is true does the state transition to waiting for login completion and
    /// returns one `Login` command.
    pub fn request_login_with_confirmation(
        &mut self,
        id: UsageProfileId,
        confirmed: bool,
    ) -> Result<Vec<ProfileRuntimeCommand>, ProfileValidationError> {
        self.require_idle()?;
        self.validate_id(id)?;
        if !confirmed {
            return Ok(Vec::new());
        }
        self.pending = Some(PendingProfileOperation::Login(id));
        Ok(vec![ProfileRuntimeCommand::Login(id)])
    }

    /// Generates a command to submit the logout of an existing profile to the serial account
    /// worker.
    pub fn request_logout(
        &mut self,
        id: UsageProfileId,
    ) -> Result<Vec<ProfileRuntimeCommand>, ProfileValidationError> {
        self.require_idle()?;
        self.validate_id(id)?;
        self.pending = Some(PendingProfileOperation::Logout(id));
        Ok(vec![ProfileRuntimeCommand::Logout(id)])
    }

    /// The settings service associates the request ID issued by the settings service with the
    /// currently pending setting operation.
    ///
    /// If the `operation` is different from the current task or the request ID is already
    /// connected, the state is not changed and `false` is returned. State transitions are only
    /// possible when the ID matches a success or failure event.
    pub fn bind_settings_request(
        &mut self,
        request_id: ProfileSettingsRequestId,
        operation: ProfileSettingsOperation,
    ) -> bool {
        match &mut self.pending {
            Some(PendingProfileOperation::Settings {
                operation: expected,
                request_id: pending_id,
                ..
            }) if *expected == operation && pending_id.is_none() => {
                *pending_id = Some(request_id);
                true
            }
            Some(PendingProfileOperation::DeleteSettings {
                request_id: pending_id,
                ..
            }) if operation == ProfileSettingsOperation::Delete && pending_id.is_none() => {
                *pending_id = Some(request_id);
                true
            }
            _ => false,
        }
    }

    /// Reflects the settings worker's completion event and returns the next polling command.
    ///
    /// Failure events maintain the existing settings and selection. Selection success, including
    /// the `Selected` event after a successful login, generates polling selection and forced
    /// authentication refresh in order.
    pub fn apply_settings_event(
        &mut self,
        event: CorrelatedProfileSettingsEvent,
    ) -> Vec<ProfileRuntimeCommand> {
        match event {
            CorrelatedProfileSettingsEvent::Added {
                request_id,
                settings,
                id,
            } if self.matches_settings_request(request_id, ProfileSettingsOperation::Add) => {
                let login_after_add = matches!(
                    self.pending,
                    Some(PendingProfileOperation::Settings {
                        operation: ProfileSettingsOperation::Add,
                        request_id: Some(expected_id),
                        login_after_add: true,
                    }) if expected_id == request_id
                );
                self.settings.usage_profiles = settings.usage_profiles;
                self.login_required.insert(id);
                ProfileExecutionContext::managed(&self.root, id)
                    .map(|context| {
                        let mut commands = vec![ProfileRuntimeCommand::AddPollContext(context)];
                        if login_after_add {
                            self.pending = Some(PendingProfileOperation::Login(id));
                            commands.push(ProfileRuntimeCommand::Login(id));
                        } else {
                            self.pending = None;
                        }
                        commands
                    })
                    .unwrap_or_else(|_| {
                        self.pending = None;
                        Vec::new()
                    })
            }
            CorrelatedProfileSettingsEvent::Renamed {
                request_id,
                settings,
                ..
            } if self.matches_settings_request(request_id, ProfileSettingsOperation::Rename) => {
                self.settings.usage_profiles = settings.usage_profiles;
                self.pending = None;
                Vec::new()
            }
            CorrelatedProfileSettingsEvent::Selected {
                request_id,
                settings,
                id,
            } if self.matches_settings_request(request_id, ProfileSettingsOperation::Select) => {
                self.settings.usage_profiles = settings.usage_profiles;
                self.pending = None;
                self.login_required.remove(&id);
                vec![
                    ProfileRuntimeCommand::SelectPoll(id),
                    ProfileRuntimeCommand::RefreshSelected(PollTrigger::ForcedAuth),
                ]
            }
            CorrelatedProfileSettingsEvent::Deleted {
                request_id,
                settings,
                id,
            } if self.matches_settings_request(request_id, ProfileSettingsOperation::Delete) => {
                let selected = settings.usage_profiles.selected();
                self.settings.usage_profiles = settings.usage_profiles;
                self.pending = None;
                self.login_required.remove(&id);
                vec![
                    ProfileRuntimeCommand::Remove(id),
                    ProfileRuntimeCommand::SelectPoll(selected),
                ]
            }
            CorrelatedProfileSettingsEvent::Failed {
                request_id: Some(request_id),
                operation,
                ..
            } if self.matches_settings_request(request_id, operation) => {
                let resume = match self.pending {
                    Some(PendingProfileOperation::DeleteSettings { id, .. })
                        if operation == ProfileSettingsOperation::Delete =>
                    {
                        Some(id)
                    }
                    _ => None,
                };
                self.pending = None;
                resume
                    .map(ProfileRuntimeCommand::Resume)
                    .into_iter()
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// Returns the next setting command, reflecting the poll and account worker completion events.
    ///
    /// Login cancellations and errors leave the corresponding profile in a login required state.
    /// Deletion only proceeds to the settings worker when the quiesce completion for the same
    /// profile is confirmed.
    pub fn apply_poll_event(&mut self, event: ProfilePollEvent) -> Vec<ProfileRuntimeCommand> {
        match event {
            ProfilePollEvent::ProfileQuiesced(id)
                if self.pending == Some(PendingProfileOperation::DeleteQuiesce(id)) =>
            {
                self.pending = Some(PendingProfileOperation::DeleteSettings {
                    id,
                    request_id: None,
                });
                vec![ProfileRuntimeCommand::Settings(
                    ProfileSettingsMutation::Delete { id },
                )]
            }
            ProfilePollEvent::LoginFinished { id, result } => {
                if result == Ok(true) {
                    self.pending = Some(PendingProfileOperation::Settings {
                        operation: ProfileSettingsOperation::Select,
                        request_id: None,
                        login_after_add: false,
                    });
                    self.login_required.remove(&id);
                    vec![ProfileRuntimeCommand::Settings(
                        ProfileSettingsMutation::Select { id },
                    )]
                } else {
                    self.pending = None;
                    self.login_required.insert(id);
                    Vec::new()
                }
            }
            ProfilePollEvent::LogoutFinished { id, result } => {
                self.pending = None;
                if result.is_ok()
                    || matches!(
                        result,
                        Err(UsageError::NotLoggedIn | UsageError::AuthenticationExpired)
                    )
                {
                    self.login_required.insert(id);
                }
                Vec::new()
            }
            ProfilePollEvent::ProfileQuiesced(_) => Vec::new(),
        }
    }

    fn require_idle(&self) -> Result<(), ProfileValidationError> {
        if self.pending.is_some() {
            Err(ProfileValidationError::InvalidId)
        } else {
            Ok(())
        }
    }

    fn matches_settings_request(
        &self,
        request_id: ProfileSettingsRequestId,
        operation: ProfileSettingsOperation,
    ) -> bool {
        match self.pending {
            Some(PendingProfileOperation::Settings {
                operation: expected,
                request_id: Some(expected_id),
                ..
            }) => expected == operation && expected_id == request_id,
            Some(PendingProfileOperation::DeleteSettings {
                request_id: Some(expected_id),
                ..
            }) => operation == ProfileSettingsOperation::Delete && expected_id == request_id,
            _ => false,
        }
    }

    fn validate_id(&self, id: UsageProfileId) -> Result<(), ProfileValidationError> {
        let mut catalog = self.settings.usage_profiles.clone();
        catalog.select(id)
    }
}

struct AppRuntime {
    profile_settings: Option<ProfileSettingsService>,
    profile_poller: Option<ProfilePollingService>,
    usage_forecast: Option<Arc<UsageForecastService>>,
    profile_state: std::sync::Mutex<ProfileRuntimeState>,
    diagnostics: Option<AsyncDiagnosticWriter>,
    startup_hidden: bool,
    update_presentation: UpdatePresentation,
    update_client: Arc<dyn crate::ReleaseHttpClient>,
    official_release_build: bool,
    relaunch_args: Vec<OsString>,
    restart_ready: Option<PathBuf>,
}

impl AppRuntime {
    fn new(
        store: SettingsStore,
        settings: Settings,
        startup_hidden: bool,
        relaunch_args: Vec<OsString>,
        restart_ready: Option<PathBuf>,
    ) -> io::Result<Self> {
        let usage_provider = Arc::new(AppServerUsageProvider::new());
        let root = UsageProfileRoot::new(store.root().to_path_buf());
        let history_store = UsageHistoryStore::for_root(store.root().to_path_buf());
        let (profile_settings, startup) = ProfileSettingsService::start_with_recovery(
            store,
            settings.clone(),
            NativeProfileFileSystem::default(),
        );
        let (contexts, startup_report) = startup.into_parts();
        let mut runtime_settings = settings;
        if !contexts
            .iter()
            .any(|context| context.id() == runtime_settings.usage_profiles.selected())
        {
            let _ = runtime_settings
                .usage_profiles
                .select(UsageProfileId::System);
        }
        let profile_state = ProfileRuntimeState::new(runtime_settings, root);
        let selected = profile_state.settings().usage_profiles.selected();
        let provider: Arc<dyn crate::codex::ProfileAccountProvider> = usage_provider;
        let usage_forecast = Arc::new(UsageForecastService::start(
            history_store,
            contexts.iter().map(ProfileExecutionContext::id),
            crate::ForecastPolicy::new(std::time::Duration::from_secs(
                u64::from(profile_state.settings().refresh_interval_minutes) * 60,
            )),
        ));
        usage_forecast.set_enabled(profile_state.settings().usage_forecast_enabled);
        let profile_poller = ProfilePollingService::start_with_sample_sink(
            provider,
            usage_forecast.clone(),
            contexts,
            selected,
            profile_state.settings().refresh_interval_minutes,
            profile_state.settings().auto_auth_refresh,
        )
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
        let diagnostics = AsyncDiagnosticWriter::start(DiagnosticLogger::new(), 64);
        if startup_report.recovery_failed || startup_report.validation_failed != 0 {
            let _ = diagnostics.enqueue(SafeDiagnostic::Settings { valid: false });
        }
        Ok(Self {
            profile_settings: Some(profile_settings),
            profile_poller: Some(profile_poller),
            usage_forecast: Some(usage_forecast),
            profile_state: std::sync::Mutex::new(profile_state),
            diagnostics: Some(diagnostics),
            startup_hidden,
            update_presentation: UpdatePresentation::default(),
            official_release_build: is_official_release_build(),
            update_client: Arc::new(UreqHttpClient),
            relaunch_args,
            restart_ready,
        })
    }

    fn save_settings(&self) {
        let settings = self.settings_snapshot();
        if self.profile_settings().save_preferences(settings).is_err() {
            self.enqueue_diagnostic(SafeDiagnostic::Settings { valid: false });
        }
    }

    fn start_automatic_update_check(&mut self) {
        self.start_automatic_update_check_at(SystemTime::now());
    }

    fn start_automatic_update_check_at(&mut self, now: SystemTime) {
        if !self.official_release_build {
            self.queue_unofficial_build_warning(false);
            return;
        }
        let Some(checker) = update_checker() else {
            return;
        };
        let dismissed_version = self.settings_snapshot().dismissed_update_version;
        if self
            .update_presentation
            .begin_check(UpdateCheckIntent::Automatic)
            == UpdateCheckStart::AlreadyRunning
        {
            return;
        }
        self.spawn_update_worker(checker, now, dismissed_version);
    }

    fn handle_user_update_action(&mut self) {
        if !self.official_release_build {
            self.queue_unofficial_build_warning(true);
            return;
        }
        let Some(checker) = update_checker() else {
            self.update_presentation
                .queue_user_notice(UpdateCheckNotice::Failed);
            return;
        };
        match self.update_presentation.begin_user_action() {
            UpdateUserAction::Open(update) => self
                .update_presentation
                .queue_user_notice(UpdateCheckNotice::Available(update)),
            UpdateUserAction::StartCheck => {
                self.spawn_update_worker(checker, SystemTime::now(), None);
            }
            UpdateUserAction::WaitForRunning => {}
        }
    }

    fn queue_unofficial_build_warning(&self, force: bool) {
        let version = env!("CARGO_PKG_VERSION");
        let already_shown = self
            .settings_snapshot()
            .unofficial_build_warning_version
            .as_deref()
            == Some(version);
        if !force && already_shown {
            return;
        }
        if !already_shown {
            self.with_settings_mut(|settings| {
                settings.unofficial_build_warning_version = Some(version.to_owned());
            });
            self.save_settings();
        }
        self.update_presentation
            .queue_user_notice(UpdateCheckNotice::UnofficialBuild);
    }

    fn spawn_update_worker(
        &mut self,
        checker: UpdateChecker,
        now: SystemTime,
        dismissed_version: Option<String>,
    ) {
        self.with_settings_mut(|settings| {
            settings.last_update_check_unix = now
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|duration| duration.as_secs());
        });
        self.save_settings();
        let presentation = self.update_presentation.clone();
        let client = Arc::clone(&self.update_client);
        thread::spawn(move || {
            let result = checker.check_if_due(client.as_ref(), None, now);
            presentation.record_result_with_dismissed_version(result, dismissed_version.as_deref());
        });
    }

    fn start_install_worker(&self) {
        let Some(update) = self.update_presentation.take_install_request() else {
            return;
        };
        let presentation = self.update_presentation.clone();
        let relaunch_args = self.relaunch_args.clone();
        thread::spawn(move || {
            let result = std::env::current_exe()
                .map_err(|_| SelfUpdateError::Io)
                .and_then(|current_executable| {
                    prepare_and_spawn_update_helper(
                        &UreqSelfUpdateHttpClient,
                        &update,
                        env!("CARGO_PKG_VERSION"),
                        &current_executable,
                        relaunch_args,
                    )
                    .map(|_| ())
                });
            let notice = match result {
                Ok(()) => UpdateCheckNotice::InstallReady,
                Err(SelfUpdateError::Network | SelfUpdateError::TooLarge) => {
                    UpdateCheckNotice::DownloadFailed
                }
                Err(
                    SelfUpdateError::InvalidMetadata
                    | SelfUpdateError::SelectionMismatch
                    | SelfUpdateError::Integrity,
                ) => UpdateCheckNotice::VerificationFailed,
                Err(_) => UpdateCheckNotice::InstallFailed,
            };
            presentation.record_install_notice(notice);
        });
    }

    fn snapshot_inner(&self) -> PollSnapshot {
        let selected = self.settings_snapshot().usage_profiles.selected();
        self.profile_poller().snapshot(selected).unwrap_or_default()
    }

    fn profile_settings(&self) -> &ProfileSettingsService {
        self.profile_settings
            .as_ref()
            .expect("profile settings service is available")
    }

    fn profile_poller(&self) -> &ProfilePollingService {
        self.profile_poller
            .as_ref()
            .expect("profile polling service is available")
    }

    fn usage_forecast(&self) -> &UsageForecastService {
        self.usage_forecast
            .as_deref()
            .expect("usage forecast service is available")
    }

    fn enqueue_diagnostic(&self, event: SafeDiagnostic) {
        if let Some(writer) = self.diagnostics.as_ref() {
            let _ = writer.enqueue(event);
        }
    }

    fn settings_snapshot(&self) -> Settings {
        self.profile_state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .settings()
            .clone()
    }

    fn with_settings_mut(&self, update: impl FnOnce(&mut Settings)) {
        let mut state = self
            .profile_state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        update(&mut state.settings);
    }

    fn login_required(&self) -> bool {
        let selected = self.settings_snapshot().usage_profiles.selected();
        let state_required = self
            .profile_state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .login_required(selected);
        state_required
            || matches!(
                self.profile_poller()
                    .snapshot(selected)
                    .and_then(|snapshot| snapshot.last_error),
                Some(UsageError::NotLoggedIn | UsageError::AuthenticationExpired)
            )
    }

    fn drain_profile_events(&self) {
        for event in self.usage_forecast().take_diagnostics() {
            self.enqueue_diagnostic(event);
        }
        for event in self.profile_settings().take_correlated_events() {
            let failed = matches!(event, CorrelatedProfileSettingsEvent::Failed { .. });
            let commands = self
                .profile_state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .apply_settings_event(event);
            if failed {
                self.enqueue_diagnostic(SafeDiagnostic::Settings { valid: false });
            }
            self.execute_profile_commands(commands);
        }
        for event in self.profile_poller().take_events() {
            let account_failed = matches!(
                &event,
                ProfilePollEvent::LoginFinished { result: Err(_), .. }
                    | ProfilePollEvent::LogoutFinished { result: Err(_), .. }
            );
            let commands = self
                .profile_state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .apply_poll_event(event);
            if account_failed {
                self.enqueue_diagnostic(SafeDiagnostic::Rpc {
                    code: DiagnosticCode::RpcFailed,
                });
            }
            self.execute_profile_commands(commands);
        }
    }

    fn execute_profile_commands(&self, commands: Vec<ProfileRuntimeCommand>) {
        for command in commands {
            let result = match command {
                ProfileRuntimeCommand::Settings(mutation) => {
                    let operation = mutation.operation();
                    self.profile_settings()
                        .submit_correlated(mutation)
                        .map_err(|_| ())
                        .and_then(|request_id| {
                            self.profile_state
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .bind_settings_request(request_id, operation)
                                .then_some(())
                                .ok_or(())
                        })
                }
                ProfileRuntimeCommand::AddPollContext(context) => {
                    let id = context.id();
                    self.profile_poller()
                        .add(context)
                        .map(|_| self.usage_forecast().add_profile(id))
                        .map_err(|_| ())
                }
                ProfileRuntimeCommand::SelectPoll(id) => {
                    self.profile_poller().select(id).map_err(|_| ())
                }
                ProfileRuntimeCommand::RefreshSelected(trigger) => self
                    .profile_poller()
                    .refresh_selected(trigger)
                    .map_err(|_| ()),
                ProfileRuntimeCommand::Login(id) => self
                    .profile_poller()
                    .login(id, Arc::new(native::open_validated_login_page))
                    .map_err(|_| ()),
                ProfileRuntimeCommand::Logout(id) => {
                    self.profile_poller().logout(id).map_err(|_| ())
                }
                ProfileRuntimeCommand::Quiesce(id) => {
                    self.profile_poller().quiesce(id).map_err(|_| ())
                }
                ProfileRuntimeCommand::Resume(id) => {
                    self.profile_poller().resume(id).map_err(|_| ())
                }
                ProfileRuntimeCommand::Remove(id) => self
                    .profile_poller()
                    .remove(id)
                    .map(|_| self.usage_forecast().remove_profile(id))
                    .map_err(|_| ()),
            };
            if result.is_err() {
                self.profile_state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .pending = None;
                self.enqueue_diagnostic(SafeDiagnostic::Settings { valid: false });
                break;
            }
        }
    }

    fn submit_profile_request(
        &self,
        request: impl FnOnce(
            &mut ProfileRuntimeState,
        ) -> Result<Vec<ProfileRuntimeCommand>, ProfileValidationError>,
    ) {
        let commands = request(
            &mut self
                .profile_state
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        match commands {
            Ok(commands) => self.execute_profile_commands(commands),
            Err(_) => {
                self.enqueue_diagnostic(SafeDiagnostic::Settings { valid: false });
            }
        }
    }

    fn record_profile_diagnostics(&self) {
        let settings = self.settings_snapshot();
        let state = self
            .profile_state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let root = state.root.clone();
        let profiles = std::iter::once(UsageProfileId::System)
            .chain(
                settings
                    .usage_profiles
                    .managed()
                    .iter()
                    .map(|profile| profile.id()),
            )
            .map(|id| ProfileDiagnosticSnapshot {
                id,
                snapshot: self.profile_poller().snapshot(id),
                login_required: state.login_required(id),
            })
            .collect::<Vec<_>>();
        drop(state);
        self.enqueue_diagnostic(aggregate_profile_diagnostics(
            true, &settings, &root, &profiles,
        ));
    }

    fn shutdown(&mut self) {
        if let Some(poller) = self.profile_poller.take() {
            poller.stop();
        }
        if let Some(forecast) = self.usage_forecast.take() {
            forecast.stop();
        }
        if let Some(settings) = self.profile_settings.take() {
            let _ = settings.stop();
        }
        if let Some(writer) = self.diagnostics.take() {
            let _ = writer.stop();
        }
    }
}

impl UiBackend for AppRuntime {
    fn poll_background_tasks(&mut self, now: SystemTime) {
        if !self.official_release_build {
            return;
        }
        let interval = if self.update_presentation.status() == UpdatePresentationStatus::Failed {
            Duration::from_secs(15 * 60)
        } else {
            crate::update_check::CHECK_INTERVAL
        };
        let last_check = self
            .settings_snapshot()
            .last_update_check_unix
            .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)));
        // When the clock is reversed, a new check is performed to prevent indefinite waiting.
        if last_check.is_some_and(|last| {
            now.duration_since(last)
                .is_ok_and(|elapsed| elapsed < interval)
        }) {
            return;
        }
        self.start_automatic_update_check_at(now);
    }

    fn signal_restart_ready(&mut self) -> io::Result<()> {
        let Some(path) = self.restart_ready.take() else {
            return Ok(());
        };
        signal_restart_ready(&path).map_err(|_| io::Error::other("update handshake failed"))
    }

    fn snapshot(&self) -> WidgetViewModel {
        self.drain_profile_events();
        let settings = self.settings_snapshot();
        let snapshot = self.snapshot_inner();
        let language = effective_language(settings.language);
        let now = SystemTime::now();
        let selected = settings.usage_profiles.selected();
        let runtime_login_required = self
            .profile_state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .login_required(selected);
        let status = if runtime_login_required {
            localized_text(LocalizationKey::UsageProfileLoginRequired, language).to_owned()
        } else if snapshot.is_fetching {
            localized_text(LocalizationKey::Refreshing, language).to_owned()
        } else if let Some(error) = snapshot.last_error {
            error.user_message(language).to_owned()
        } else if snapshot.is_stale {
            localized_text(LocalizationKey::Stale, language).to_owned()
        } else {
            localized_text(LocalizationKey::Polling, language).to_owned()
        };
        let status = status_with_update(status, self.update_presentation.status(), language);
        let last_success = snapshot
            .last_success_at
            .and_then(|time| now.duration_since(time).ok())
            .map(|duration| last_success_text(duration.as_secs(), language))
            .unwrap_or_default();
        let primary_forecast = forecast_view(
            self.usage_forecast()
                .forecast_at(selected, WindowKind::Primary, now),
            settings.usage_forecast_enabled,
            now,
            language,
        );
        let secondary_forecast = forecast_view(
            self.usage_forecast()
                .forecast_at(selected, WindowKind::Secondary, now),
            settings.usage_forecast_enabled,
            now,
            language,
        );
        let pace_window_kind = snapshot.usage.as_ref().and_then(|usage| {
            if usage.secondary.is_some() {
                Some(WindowKind::Secondary)
            } else {
                usage.primary.as_ref().map(|_| WindowKind::Primary)
            }
        });
        let consumption_pace = consumption_pace_view(
            pace_window_kind.and_then(|kind| self.usage_forecast().pace_at(selected, kind, now)),
            settings.usage_forecast_enabled,
            language,
        );
        let primary = snapshot
            .usage
            .as_ref()
            .and_then(|usage| usage.primary.as_ref())
            .map(|window| {
                row_view_with_forecast(
                    window,
                    language,
                    settings.show_remaining_percent,
                    now,
                    primary_forecast.clone(),
                )
            });
        let secondary = snapshot
            .usage
            .as_ref()
            .and_then(|usage| usage.secondary.as_ref())
            .map(|window| {
                row_view_with_forecast(
                    window,
                    language,
                    settings.show_remaining_percent,
                    now,
                    secondary_forecast.clone(),
                )
            });
        let daily_usage = if settings.usage_forecast_enabled {
            daily_usage_window_kind(secondary.is_some(), primary.is_some())
                .and_then(|kind| self.usage_forecast().daily_usage_at(selected, kind))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let daily_token_usage = snapshot
            .usage
            .as_ref()
            .map(|usage| usage.daily_token_usage.clone())
            .unwrap_or_default();
        let weekly = secondary.as_ref().or(primary.as_ref());
        let reset_credits_text = snapshot
            .usage
            .as_ref()
            .and_then(|usage| reset_credits_text(usage.reset_credits.as_ref(), language));
        let taskbar = taskbar_copy(
            weekly,
            language,
            &status,
            settings.show_remaining_percent,
            reset_credits_text.as_deref(),
        );
        let usage_profile_label = selected_usage_profile_label(&settings, language);
        let details = append_consumption_pace_tooltip(&taskbar.tooltip, &consumption_pace);
        let details =
            append_forecast_tooltip(&details, primary.as_ref(), secondary.as_ref(), language);
        let taskbar_tooltip = profile_taskbar_tooltip(&usage_profile_label, &details, language);
        let data_state = data_state_for_snapshot(&snapshot, runtime_login_required);
        WidgetViewModel {
            usage_profile_label,
            primary,
            secondary,
            status,
            last_success,
            is_stale: snapshot.is_stale,
            show_remaining_percent: settings.show_remaining_percent,
            taskbar_label: taskbar.label,
            taskbar_tooltip,
            reset_credits_text,
            data_state,
            consumption_pace,
            daily_usage,
            daily_token_usage,
        }
    }

    fn settings(&self) -> UiSettings {
        self.drain_profile_events();
        let settings = self.settings_snapshot();
        ui_settings(
            &settings,
            self.startup_hidden,
            self.update_presentation.status(),
            self.login_required(),
            self.profile_poller(),
            &self.profile_state,
        )
    }

    fn take_update_notice(&self) -> Option<UpdateCheckNotice> {
        self.update_presentation.take_user_notice()
    }

    fn dispatch(&mut self, action: UiAction) -> UiSettings {
        self.drain_profile_events();
        let mut save_preferences = true;
        match action {
            UiAction::Refresh => {
                let _ = self.profile_poller().refresh_selected(PollTrigger::Manual);
            }
            UiAction::SetRefreshInterval(minutes) if matches!(minutes, 1 | 5 | 10 | 15 | 30) => {
                if self.settings_snapshot().refresh_interval_minutes != minutes {
                    self.with_settings_mut(|settings| {
                        settings.refresh_interval_minutes = minutes;
                    });
                    let _ = self.profile_poller().set_refresh_interval(minutes);
                }
            }
            UiAction::SetRefreshInterval(_) => {}
            UiAction::ToggleAutostart => {
                let enabled = !self.settings_snapshot().start_with_windows;
                if std::env::current_exe()
                    .and_then(|path| set_autostart(&WindowsRegistry, enabled, &path))
                    .is_ok()
                {
                    self.with_settings_mut(|settings| settings.start_with_windows = enabled);
                } else {
                    self.enqueue_diagnostic(SafeDiagnostic::Settings { valid: false });
                }
            }
            UiAction::SetStartupView(view) => {
                self.with_settings_mut(|settings| settings.startup_view = view)
            }
            UiAction::RefreshWithAuth => {
                let _ = self
                    .profile_poller()
                    .refresh_selected(PollTrigger::ForcedAuth);
            }
            UiAction::Login => {
                save_preferences = false;
            }
            UiAction::ToggleAutoAuthRefresh => {
                let enabled = !self.settings_snapshot().auto_auth_refresh;
                self.with_settings_mut(|settings| settings.auto_auth_refresh = enabled);
                let _ = self.profile_poller().set_auto_auth_refresh(enabled);
            }
            UiAction::SetLanguage(language) => {
                self.with_settings_mut(|settings| settings.language = language)
            }
            UiAction::RunDiagnostics => {
                self.record_profile_diagnostics();
                let language = effective_language(self.settings_snapshot().language);
                thread::spawn(move || {
                    if let Ok(summary) = run_safe_diagnostics(false) {
                        let (title, text) = summary.localized(language);
                        let _ = native::show_localized_diagnostic_summary(title, &text, language);
                    }
                });
            }
            UiAction::CheckForUpdates => self.handle_user_update_action(),
            UiAction::DismissUpdate(version) => {
                if self.update_presentation.dismiss_available_version(&version) {
                    self.with_settings_mut(|settings| {
                        settings.dismissed_update_version = Some(version);
                    });
                } else {
                    save_preferences = false;
                }
            }
            UiAction::InstallUpdate(update) => {
                if !self.official_release_build {
                    self.queue_unofficial_build_warning(true);
                } else if self.update_presentation.queue_install_request(update) {
                    self.start_install_worker();
                }
                save_preferences = false;
            }
            UiAction::ToggleWidget => {
                if self.startup_hidden {
                    self.startup_hidden = false;
                } else {
                    self.with_settings_mut(|settings| {
                        settings.widget_visible = !settings.widget_visible;
                    });
                }
            }
            UiAction::Exit => {}
            UiAction::ToggleShowRemaining => {
                self.with_settings_mut(|settings| {
                    settings.show_remaining_percent = !settings.show_remaining_percent;
                });
            }
            UiAction::ToggleUsageForecast => {
                let enabled = !self.settings_snapshot().usage_forecast_enabled;
                self.with_settings_mut(|settings| settings.usage_forecast_enabled = enabled);
                self.usage_forecast().set_enabled(enabled);
            }
            UiAction::ClearUsageHistory => {
                self.usage_forecast().clear_all();
                save_preferences = false;
            }
            UiAction::SetTaskbarDisplayMode(mode) => {
                self.with_settings_mut(|settings| settings.taskbar_display_mode = mode)
            }
            UiAction::SelectUsageProfile(id) => {
                self.submit_profile_request(|state| state.request_select(id));
                save_preferences = false;
            }
            UiAction::AddUsageProfile(label) => {
                self.submit_profile_request(|state| state.request_add(label));
                save_preferences = false;
            }
            UiAction::RenameUsageProfile(id, label) => {
                self.submit_profile_request(|state| state.request_rename(id, label));
                save_preferences = false;
            }
            UiAction::LoginUsageProfile(id) => {
                let _ = id;
                save_preferences = false;
            }
            UiAction::LogoutUsageProfile(id) => {
                self.submit_profile_request(|state| state.request_logout(id));
                save_preferences = false;
            }
            UiAction::DeleteUsageProfile(id) => {
                self.submit_profile_request(|state| state.request_delete(id));
                save_preferences = false;
            }
            UiAction::OpenAddUsageProfile | UiAction::OpenManageUsageProfiles => {
                save_preferences = false;
            }
        }
        if save_preferences {
            self.save_settings();
        }
        let settings = self.settings_snapshot();
        ui_settings(
            &settings,
            self.startup_hidden,
            self.update_presentation.status(),
            self.login_required(),
            self.profile_poller(),
            &self.profile_state,
        )
    }

    fn dispatch_confirmed_profile_login(&mut self, action: UiAction) -> UiSettings {
        self.drain_profile_events();
        match action {
            UiAction::AddUsageProfile(label) => self.submit_profile_request(|state| {
                state.request_add_with_login_confirmation(label, true)
            }),
            UiAction::Login => {
                let selected = self.settings_snapshot().usage_profiles.selected();
                self.submit_profile_request(|state| {
                    state.request_login_with_confirmation(selected, true)
                });
            }
            UiAction::LoginUsageProfile(id) => {
                self.submit_profile_request(|state| {
                    state.request_login_with_confirmation(id, true)
                });
            }
            _ => self.enqueue_diagnostic(SafeDiagnostic::Settings { valid: false }),
        }
        self.settings()
    }
}

fn data_state_for_snapshot(
    snapshot: &PollSnapshot,
    runtime_login_required: bool,
) -> WidgetDataState {
    if runtime_login_required || snapshot.last_error.is_some() {
        WidgetDataState::Error
    } else if snapshot.usage.is_none() {
        WidgetDataState::Loading
    } else {
        WidgetDataState::Ready
    }
}

fn daily_usage_window_kind(has_secondary: bool, has_primary: bool) -> Option<WindowKind> {
    has_secondary
        .then_some(WindowKind::Secondary)
        .or_else(|| has_primary.then_some(WindowKind::Primary))
}

fn ui_settings(
    settings: &Settings,
    startup_hidden: bool,
    update_status: UpdatePresentationStatus,
    login_required: bool,
    profile_poller: &ProfilePollingService,
    profile_state: &std::sync::Mutex<ProfileRuntimeState>,
) -> UiSettings {
    let resolved_language = effective_language(settings.language);
    let profile_state = profile_state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    UiSettings {
        widget_visible: settings.widget_visible && !startup_hidden,
        refresh_interval_minutes: settings.refresh_interval_minutes,
        start_with_windows: settings.start_with_windows,
        startup_view: settings.startup_view,
        auto_auth_refresh: settings.auto_auth_refresh,
        language: settings.language,
        resolved_language,
        taskbar_offset: settings.taskbar_offset,
        taskbar_display_mode: settings.taskbar_display_mode,
        update_status,
        show_remaining_percent: settings.show_remaining_percent,
        usage_forecast_enabled: settings.usage_forecast_enabled,
        login_required,
        usage_profiles: usage_profile_views(
            settings,
            resolved_language,
            profile_poller,
            &profile_state,
        ),
        usage_profile_mutation_pending: profile_state.mutation_pending(),
    }
}

/// This field transmits a safe summary of the profile row's usage and progress indicator values.
///
/// This value does not write to files or logs and uses the display fields of the polling snapshot
/// and stores memory-only emails.
struct ProfileUsagePresentation {
    account_email: Option<crate::AccountEmail>,
    summary: String,
    details: String,
    login_required: bool,
    used_percent: Option<u8>,
    usage_status: Option<ProfileUsageStatus>,
}

/// This function converts the usage window's profile row type-specific progress indicator value.
///
/// If the window is absent, no progress value is created, and the bar ratio of the valid window is
/// used as the drawing value, while the original usage rate is used for status color
/// classification.
fn profile_usage_presentation_for_window(window: Option<&UsageWindow>) -> ProfileUsagePresentation {
    let Some(window) = window else {
        return ProfileUsagePresentation {
            account_email: None,
            summary: String::new(),
            details: String::new(),
            login_required: false,
            used_percent: None,
            usage_status: None,
        };
    };

    ProfileUsagePresentation {
        account_email: None,
        summary: String::new(),
        details: String::new(),
        login_required: false,
        used_percent: Some(window.bar_percent().round() as u8),
        usage_status: Some(ProfileUsageStatus::from_used_percent(window.used_percent)),
    }
}

/// This function converts a polling snapshot of a profile into a safe summary and type-specific
/// progress indicator value.
///
/// If the login-required state is maintained, the preserved usage is hidden, even if the progress
/// value is hidden. If the last normal usage was preserved in an error, the existing summary rule
/// and the progress value are returned without change.
fn profile_usage_presentation_for_snapshot(
    snapshot: Option<&PollSnapshot>,
    login_required: bool,
    language: Language,
) -> ProfileUsagePresentation {
    if login_required {
        return ProfileUsagePresentation {
            account_email: None,
            summary: localized_text(LocalizationKey::UsageProfileLoginRequired, language)
                .to_string(),
            details: String::new(),
            login_required: true,
            used_percent: None,
            usage_status: None,
        };
    }

    let usage = snapshot.and_then(|snapshot| snapshot.usage.as_ref());
    let window = usage.and_then(|usage| usage.secondary.as_ref().or(usage.primary.as_ref()));
    let mut presentation = profile_usage_presentation_for_window(window);
    presentation.account_email = snapshot
        .filter(|snapshot| !snapshot.is_stale && snapshot.last_error.is_none())
        .and_then(|snapshot| snapshot.usage.as_ref())
        .and_then(|usage| usage.account_email.clone());
    presentation.summary = if snapshot.is_some_and(|snapshot| snapshot.is_fetching) {
        localized_text(LocalizationKey::Refreshing, language).to_string()
    } else if let Some(usage) = usage {
        profile_reset_credits_summary(usage.reset_credits.as_ref(), language)
    } else {
        localized_text(LocalizationKey::Unavailable, language).to_string()
    };
    presentation.details = if snapshot.is_some_and(|snapshot| snapshot.is_fetching) {
        String::new()
    } else if let Some(usage) = usage {
        profile_usage_details(usage, language)
    } else {
        String::new()
    };
    presentation
}

/// This function converts reset credit information into a safe one-line summary for the profile
/// management row.
///
/// If the server does not provide reset credit information, it does not estimate availability and
/// displays an ‘information unavailable’ status.
fn profile_reset_credits_summary(credits: Option<&ResetCredits>, language: Language) -> String {
    let label = localized_text(LocalizationKey::UsageProfileResetCredits, language);
    let Some(credits) = credits else {
        return format!(
            "{label}: {}",
            localized_text(LocalizationKey::Unavailable, language)
        );
    };
    let expiry = credits
        .nearest_expiry
        .and_then(|value| local_reset_time(value).ok())
        .map(|datetime| datetime.localized_label(language));
    let count = credits.available_count;
    match expiry {
        Some(expiry) => format!(
            "{label}: {count} · {} {expiry}",
            localized_text(LocalizationKey::UsageProfileEnds, language)
        ),
        None => format!("{label}: {count}"),
    }
}

/// This function converts short-term and weekly usage windows into a safe one-line summary for the
/// profile management row.
///
/// Each window uses the usage rate provided by the server and the initial visual time, and any
/// missing windows are not displayed.
fn profile_usage_details(usage: &crate::CodexUsage, language: Language) -> String {
    [usage.primary.as_ref(), usage.secondary.as_ref()]
        .into_iter()
        .flatten()
        .map(|window| {
            let label = match window.kind {
                WindowKind::Primary => {
                    localized_text(LocalizationKey::PrimaryWindowLabel, language)
                }
                WindowKind::Secondary => {
                    localized_text(LocalizationKey::SecondaryWindowLabel, language)
                }
            };
            let reset = window
                .resets_at
                .and_then(|value| local_reset_time(value).ok())
                .map(|datetime| datetime.localized_label(language));
            if language == Language::Russian {
                let reset = reset
                    .map(|time| format!("{}: {time}", reset_at_label(language)))
                    .unwrap_or_else(|| reset_unavailable_label(language).to_owned());
                return format!(
                    "{label} ({}): {} {:.0}% · {reset}",
                    window.period_label(language),
                    localized_text(LocalizationKey::UsageProfileUsed, language),
                    window.used_percent,
                );
            }
            let reset = reset.unwrap_or_else(|| reset_unavailable_label(language).to_owned());
            format!(
                "{label} ({}): {:.0}% {} · {} {reset}",
                window.period_label(language),
                window.used_percent,
                localized_text(LocalizationKey::UsageProfileUsed, language),
                localized_text(LocalizationKey::UsageProfileEnds, language),
            )
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

fn usage_profile_views(
    settings: &Settings,
    language: Language,
    profile_poller: &ProfilePollingService,
    profile_state: &ProfileRuntimeState,
) -> Vec<UsageProfileView> {
    let selected = settings.usage_profiles.selected();
    let presentation_for = |id| {
        let snapshot = profile_poller.snapshot(id);
        let login_required = profile_state.login_required(id)
            || snapshot.as_ref().is_some_and(|snapshot| {
                matches!(
                    snapshot.last_error,
                    Some(UsageError::NotLoggedIn | UsageError::AuthenticationExpired)
                )
            });
        profile_usage_presentation_for_snapshot(snapshot.as_ref(), login_required, language)
    };
    let system_presentation = presentation_for(UsageProfileId::System);
    let mut profiles = vec![UsageProfileView {
        account_email: system_presentation.account_email,
        id: UsageProfileId::System,
        label: system_profile_display_label(settings, language),
        summary: system_presentation.summary,
        details: system_presentation.details,
        selected: selected == UsageProfileId::System,
        login_required: system_presentation.login_required,
        used_percent: system_presentation.used_percent,
        usage_status: system_presentation.usage_status,
        managed: false,
    }];
    profiles.extend(settings.usage_profiles.managed().iter().map(|profile| {
        let id = profile.id();
        let presentation = presentation_for(id);
        UsageProfileView {
            account_email: presentation.account_email,
            id,
            label: profile.label().to_string(),
            summary: presentation.summary,
            details: presentation.details,
            selected: id == selected,
            login_required: presentation.login_required,
            used_percent: presentation.used_percent,
            usage_status: presentation.usage_status,
            managed: true,
        }
    }));
    profiles
}

fn selected_usage_profile_label(settings: &Settings, language: Language) -> String {
    match settings.usage_profiles.selected() {
        UsageProfileId::System => system_profile_display_label(settings, language),
        selected => settings
            .usage_profiles
            .managed()
            .iter()
            .find(|profile| profile.id() == selected)
            .map(|profile| profile.label().to_string())
            .unwrap_or_else(|| system_profile_display_label(settings, language)),
    }
}

/// This function returns the system profile’s custom name or the default display name in the
/// current language.
///
/// This function does not modify the `settings` ’s selection state or profile execution context,
/// and only uses the localized default name when a custom name is not present.
fn system_profile_display_label(settings: &Settings, language: Language) -> String {
    settings
        .usage_profiles
        .system_label()
        .map(str::to_owned)
        .unwrap_or_else(|| localized_text(LocalizationKey::UsageProfileSystem, language).to_owned())
}

fn update_status_key(status: UpdatePresentationStatus) -> Option<LocalizationKey> {
    match status {
        UpdatePresentationStatus::Idle => None,
        UpdatePresentationStatus::Checking => Some(LocalizationKey::UpdateChecking),
        UpdatePresentationStatus::Available => Some(LocalizationKey::UpdateAvailable),
        UpdatePresentationStatus::Current => Some(LocalizationKey::UpdateCurrent),
        UpdatePresentationStatus::Failed => Some(LocalizationKey::UpdateFailed),
        UpdatePresentationStatus::Downloading => Some(LocalizationKey::UpdateDownloading),
        UpdatePresentationStatus::Installing => Some(LocalizationKey::UpdateInstalling),
    }
}

fn status_with_update(
    mut usage_status: String,
    update_status: UpdatePresentationStatus,
    language: Language,
) -> String {
    if let Some(key) = update_status_key(update_status) {
        usage_status.push_str(" · ");
        usage_status.push_str(localized_text(key, language));
    }
    usage_status
}

#[allow(dead_code)]
fn row_view(window: &UsageWindow, language: Language, show_remaining: bool) -> UsageRowView {
    let reset_time = window
        .resets_at
        .and_then(|reset_at| local_reset_time(reset_at).ok());
    row_view_with_reset_time(window, language, show_remaining, reset_time)
}

#[allow(dead_code)]
fn row_view_with_reset_time(
    window: &UsageWindow,
    language: Language,
    show_remaining: bool,
    reset_time: Option<ResetDateTime>,
) -> UsageRowView {
    row_view_with_reset_time_and_forecast(
        window,
        language,
        show_remaining,
        reset_time,
        SystemTime::now(),
        ForecastView::Hidden,
    )
}

fn row_view_with_forecast(
    window: &UsageWindow,
    language: Language,
    show_remaining: bool,
    now: SystemTime,
    forecast: ForecastView,
) -> UsageRowView {
    let reset_time = window
        .resets_at
        .and_then(|reset_at| local_reset_time(reset_at).ok());
    row_view_with_reset_time_and_forecast(
        window,
        language,
        show_remaining,
        reset_time,
        now,
        forecast,
    )
}

fn row_view_with_reset_time_and_forecast(
    window: &UsageWindow,
    language: Language,
    show_remaining: bool,
    reset_time: Option<ResetDateTime>,
    now: SystemTime,
    forecast: ForecastView,
) -> UsageRowView {
    let display_percent = if show_remaining {
        (100.0 - window.used_percent).max(0.0)
    } else {
        window.used_percent
    };
    UsageRowView {
        label: window.compact_period_label(language),
        used_percent: window.used_percent,
        display_percent,
        percent_text: format!("{display_percent:.0}%"),
        reset_text: reset_time
            .map(|value| value.localized_label(language))
            .unwrap_or_else(|| reset_unavailable_label(language).to_owned()),
        reset_countdown: window
            .resets_at
            .map(|_| window.remaining_label(language, now)),
        level: window.level(),
        forecast,
    }
}

/// This function converts the pure prediction result into a localized state that can be rendered
/// directly by the UI.
///
/// If `enabled` is false, it returns a hidden state regardless of the stored result. The time is
/// only used for the difference between the caller’s `now` and the calculated depletion time, and
/// the decimal unit is not exposed to the user.
fn forecast_view(
    result: Option<ForecastResult>,
    enabled: bool,
    now: SystemTime,
    language: Language,
) -> ForecastView {
    if !enabled {
        return ForecastView::Hidden;
    }
    match result {
        None => collecting_forecast_view(0, language),
        Some(ForecastResult::Collecting { sample_count, .. }) => {
            collecting_forecast_view(sample_count, language)
        }
        Some(ForecastResult::InsufficientActivity) => ForecastView::InsufficientActivity {
            line: localized_text(LocalizationKey::UsageForecastInsufficientActivity, language)
                .to_owned(),
        },
        Some(ForecastResult::AlreadyExhausted) => ForecastView::AlreadyExhausted {
            line: localized_text(LocalizationKey::UsageForecastExhausted, language).to_owned(),
        },
        Some(ForecastResult::Stale) => ForecastView::Stale {
            line: localized_text(LocalizationKey::UsageForecastStale, language).to_owned(),
        },
        Some(ForecastResult::Invalid) => ForecastView::Invalid {
            line: localized_text(LocalizationKey::UsageForecastInvalid, language).to_owned(),
        },
        Some(ForecastResult::ForecastAvailable(forecast)) => {
            available_forecast_view(&forecast, now, language)
        }
    }
}

fn collecting_forecast_view(sample_count: usize, language: Language) -> ForecastView {
    let line = localized_text(LocalizationKey::UsageForecastCollecting, language)
        .replace("{count}", &sample_count.to_string())
        .replace(
            "{required}",
            &crate::ForecastPolicy::MINIMUM_SAMPLES.to_string(),
        );
    ForecastView::Collecting { line }
}

fn consumption_pace_view(
    assessment: Option<ConsumptionPaceAssessment>,
    enabled: bool,
    language: Language,
) -> ConsumptionPaceView {
    if !enabled {
        return ConsumptionPaceView {
            state: ConsumptionPaceState::Disabled,
            summary: localized_text(LocalizationKey::UsagePaceDisabled, language).to_owned(),
            detail: None,
        };
    }

    match assessment {
        None => measuring_pace_view(0, Duration::ZERO, language),
        Some(ConsumptionPaceAssessment::Measuring {
            sample_count,
            observation_span,
        }) => measuring_pace_view(sample_count, observation_span, language),
        Some(ConsumptionPaceAssessment::InsufficientActivity) => ConsumptionPaceView {
            state: ConsumptionPaceState::InsufficientActivity,
            summary: localized_text(LocalizationKey::UsageForecastInsufficientActivity, language)
                .to_owned(),
            detail: None,
        },
        Some(ConsumptionPaceAssessment::Ready(metrics)) => {
            let (state, key) = match metrics.level {
                ConsumptionPaceLevel::Comfortable => (
                    ConsumptionPaceState::Comfortable,
                    LocalizationKey::UsagePaceComfortable,
                ),
                ConsumptionPaceLevel::Normal => (
                    ConsumptionPaceState::Normal,
                    LocalizationKey::UsagePaceNormal,
                ),
                ConsumptionPaceLevel::Fast => {
                    (ConsumptionPaceState::Fast, LocalizationKey::UsagePaceFast)
                }
            };
            let duration = pace_duration_text(metrics.observation_span, language);
            let recent = localized_text(LocalizationKey::UsagePaceRecentActivity, language)
                .replace("{duration}", &duration)
                .replace("{rise}", &compact_decimal(metrics.total_rise, language))
                .replace("{rate}", &compact_decimal(metrics.hourly_rate, language));
            let outcome = if metrics.level == ConsumptionPaceLevel::Fast {
                localized_text(LocalizationKey::UsagePaceBeforeReset, language).to_owned()
            } else {
                localized_text(LocalizationKey::UsagePaceExpectedRemaining, language).replace(
                    "{percent}",
                    &compact_decimal(metrics.expected_remaining_percent_at_reset, language),
                )
            };
            ConsumptionPaceView {
                state,
                summary: localized_text(key, language).to_owned(),
                detail: Some(format!("{recent}\n{outcome}")),
            }
        }
        Some(ConsumptionPaceAssessment::Unavailable) => ConsumptionPaceView {
            state: ConsumptionPaceState::Unavailable,
            summary: localized_text(LocalizationKey::UsagePaceUnavailable, language).to_owned(),
            detail: None,
        },
        Some(ConsumptionPaceAssessment::Exhausted) => ConsumptionPaceView {
            state: ConsumptionPaceState::Exhausted,
            summary: localized_text(LocalizationKey::UsageForecastExhausted, language).to_owned(),
            detail: None,
        },
    }
}

fn measuring_pace_view(
    sample_count: usize,
    observation_span: Duration,
    language: Language,
) -> ConsumptionPaceView {
    let summary = localized_text(LocalizationKey::UsagePaceMeasuring, language)
        .replace(
            "{count}",
            &sample_count
                .min(crate::ForecastPolicy::MINIMUM_SAMPLES)
                .to_string(),
        )
        .replace(
            "{required}",
            &crate::ForecastPolicy::MINIMUM_SAMPLES.to_string(),
        )
        .replace(
            "{minutes}",
            &(observation_span.as_secs() / 60)
                .min(crate::ForecastPolicy::MINIMUM_OBSERVATION_SPAN.as_secs() / 60)
                .to_string(),
        )
        .replace(
            "{required_minutes}",
            &(crate::ForecastPolicy::MINIMUM_OBSERVATION_SPAN.as_secs() / 60).to_string(),
        );
    ConsumptionPaceView {
        state: ConsumptionPaceState::Measuring,
        summary,
        detail: None,
    }
}

fn compact_decimal(value: f64, language: Language) -> String {
    let value = value.max(0.0);
    let rounded = (value * 10.0).round() / 10.0;
    let text = if value > 0.0 && value < 0.1 {
        "<0.1".to_owned()
    } else if rounded.fract().abs() < f64::EPSILON {
        format!("{rounded:.0}")
    } else {
        format!("{rounded:.1}")
    };
    match language {
        Language::Russian => text.replace('.', ","),
        _ => text,
    }
}

fn pace_duration_text(duration: Duration, language: Language) -> String {
    forecast_duration_text(duration, language).unwrap_or_else(|| {
        let days = (duration.as_secs().saturating_add(43_200) / 86_400).max(1);
        if language == Language::Russian {
            return format_russian_duration(days, DurationUnit::Day);
        }
        let unit = localized_text(LocalizationKey::UsageForecastDayOther, language);
        match language {
            Language::Korean | Language::Japanese => format!("{days}{unit}"),
            _ => format!("{days} {unit}"),
        }
    })
}

fn available_forecast_view(
    forecast: &crate::Forecast,
    now: SystemTime,
    language: Language,
) -> ForecastView {
    let Some(remaining) = forecast.exhaustion_at.duration_since(now).ok() else {
        return ForecastView::Stale {
            line: localized_text(LocalizationKey::UsageForecastStale, language).to_owned(),
        };
    };
    let duration = forecast_duration_text(remaining, language);
    let Some(duration) = duration else {
        let long_term = localized_text(LocalizationKey::UsageForecastLongTerm, language).to_owned();
        let line = if forecast.exhausts_before_reset == Some(false) {
            forecast
                .expected_remaining_percent_at_reset
                .filter(|value| value.is_finite())
                .map(|value| {
                    let reset = localized_text(LocalizationKey::UsageForecastAtReset, language)
                        .replace("{percent}", &format_percent(value));
                    format!("{long_term} · {reset}")
                })
                .unwrap_or(long_term)
        } else {
            long_term
        };
        return ForecastView::ForecastAvailable { line };
    };
    let estimate = match forecast.exhausts_before_reset {
        Some(true) => localized_text(LocalizationKey::UsageForecastBeforeReset, language)
            .replace("{duration}", &duration),
        _ => localized_text(LocalizationKey::UsageForecastEstimate, language)
            .replace("{duration}", &duration),
    };
    let line = if forecast.exhausts_before_reset == Some(false) {
        forecast
            .expected_remaining_percent_at_reset
            .filter(|value| value.is_finite())
            .map(|value| {
                let reset = localized_text(LocalizationKey::UsageForecastAtReset, language)
                    .replace("{percent}", &format_percent(value));
                format!("{estimate} · {reset}")
            })
            .unwrap_or(estimate)
    } else {
        estimate
    };
    ForecastView::ForecastAvailable { line }
}

fn format_percent(value: f64) -> String {
    format!("{:.0}", value.clamp(0.0, 100.0))
}

/// This function rounds the remaining period to a meaningful precision for the user.
///
/// For durations greater than 7 days, a long-term prediction state is returned instead of a number.
/// For other units, the value is rounded to the nearest integer, and at least 1 is applied to
/// ensure that a period greater than 0 is not displayed as 0.
fn forecast_duration_text(duration: Duration, language: Language) -> Option<String> {
    let seconds = duration.as_secs();
    if seconds >= 7 * 24 * 60 * 60 {
        return None;
    }
    let (value, unit, singular, plural) = if seconds < 60 * 60 {
        (
            ((seconds + 30) / 60).max(1),
            DurationUnit::Minute,
            LocalizationKey::UsageForecastMinuteOne,
            LocalizationKey::UsageForecastMinuteOther,
        )
    } else if seconds < 24 * 60 * 60 {
        (
            ((seconds + 1_800) / 3_600).max(1),
            DurationUnit::Hour,
            LocalizationKey::UsageForecastHourOne,
            LocalizationKey::UsageForecastHourOther,
        )
    } else {
        (
            ((seconds + 43_200) / 86_400).max(1),
            DurationUnit::Day,
            LocalizationKey::UsageForecastDayOne,
            LocalizationKey::UsageForecastDayOther,
        )
    };
    if language == Language::Russian {
        // In Russian, the minutes following ‘через’ and ‘за’ are used for decimalization.
        return Some(match unit {
            DurationUnit::Minute => {
                let noun = russian_plural(value, ["минуту", "минуты", "минут"]);
                format!("{value} {noun}")
            }
            _ => format_russian_duration(value, unit),
        });
    }
    let unit = localized_text(if value == 1 { singular } else { plural }, language);
    let duration = match language {
        Language::Korean | Language::Japanese => format!("{value}{unit}"),
        _ => format!("{value} {unit}"),
    };
    Some(duration)
}

fn append_forecast_tooltip(
    tooltip: &str,
    _primary: Option<&UsageRowView>,
    secondary: Option<&UsageRowView>,
    language: Language,
) -> String {
    let mut result = tooltip.to_owned();
    let mut lines = Vec::new();
    if let Some(line) = secondary.and_then(|row| row.forecast.line()) {
        lines.push(format!(
            "{}: {line}",
            localized_text(LocalizationKey::SecondaryWindowLabel, language)
        ));
    }
    if !lines.is_empty() {
        result.push_str("\n\n");
        result.push_str(&lines.join("\n"));
    }
    result
}

fn append_consumption_pace_tooltip(
    tooltip: &str,
    consumption_pace: &ConsumptionPaceView,
) -> String {
    let mut result = format!("{tooltip}\n\n{}", consumption_pace.summary);
    if let Some(detail) = &consumption_pace.detail {
        result.push('\n');
        result.push_str(detail);
    }
    result
}

struct TaskbarCopy {
    label: String,
    tooltip: String,
}

/// This function converts reset credit information into localized display strings.
///
/// The expiration time is converted to the Windows local time for display, and if the conversion
/// fails, only the count is displayed. If the count is 0 or information is not available, `None` is
/// returned.
fn reset_credits_text(credits: Option<&ResetCredits>, language: Language) -> Option<String> {
    let credits = credits?;
    let expiry_text = credits
        .nearest_expiry
        .and_then(|value| local_reset_time(value).ok())
        .map(|datetime| datetime.localized_label(language));
    reset_credits_label(credits.available_count, expiry_text.as_deref(), language)
}

fn taskbar_copy(
    row: Option<&UsageRowView>,
    language: Language,
    status: &str,
    show_remaining: bool,
    reset_credits: Option<&str>,
) -> TaskbarCopy {
    let label = taskbar_label(show_remaining, language).to_owned();
    let reset_line = reset_credits
        .map(|text| format!("\n{text}"))
        .unwrap_or_default();
    let tooltip = match (row, language) {
        (Some(row), Language::Korean) => format!(
            "Codex {} 사용량\n현재 사용량: {:.0}% · 남은 사용량: {:.0}%\n초기화 시각: {}{reset_line}\n상태: {} · {status}",
            row.label,
            row.used_percent,
            (100.0 - row.used_percent).max(0.0),
            row.reset_text,
            taskbar_risk_text(row.used_percent, language),
        ),
        (Some(row), Language::English) => format!(
            "Codex {} usage\nCurrent usage: {:.0}% · Remaining: {:.0}%\nReset at: {}{reset_line}\nStatus: {} · {status}",
            row.label,
            row.used_percent,
            (100.0 - row.used_percent).max(0.0),
            row.reset_text,
            taskbar_risk_text(row.used_percent, language),
        ),
        (None, Language::Korean) => format!("Codex 사용량{reset_line}\n상태: {status}"),
        (None, Language::English) => format!("Codex usage{reset_line}\nStatus: {status}"),
        (Some(row), language) => format!(
            "{} {}\n{}: {:.0}% · {}: {:.0}%\n{}: {}{reset_line}\n{}: {} · {status}",
            taskbar_usage_title_prefix(language),
            row.label,
            current_usage_label(language),
            row.used_percent,
            remaining_usage_label(language),
            (100.0 - row.used_percent).max(0.0),
            reset_at_label(language),
            row.reset_text,
            status_label(language),
            taskbar_risk_text(row.used_percent, language),
        ),
        (None, language) => format!(
            "{}{reset_line}\n{}: {status}",
            codex_usage_title(language),
            status_label(language)
        ),
    };
    TaskbarCopy { label, tooltip }
}

fn last_success_text(seconds: u64, language: Language) -> String {
    match language {
        Language::Korean => format!("마지막 성공 {seconds}초 전"),
        Language::English => format!("Last success {seconds}s ago"),
        Language::Spanish => format!("Último éxito hace {seconds} s"),
        Language::PortugueseBrazil => format!("Último sucesso há {seconds} s"),
        Language::Indonesian => format!("Berhasil terakhir {seconds} dtk lalu"),
        Language::Japanese => format!("最後の成功は{seconds}秒前"),
        Language::Hindi => format!("अंतिम सफलता {seconds} सेकंड पहले"),
        Language::German => format!("Letzter Erfolg vor {seconds} s"),
        Language::French => format!("Dernier succès il y a {seconds} s"),
        Language::Vietnamese => format!("Thành công lần cuối {seconds} giây trước"),
        Language::Turkish => format!("Son başarılı deneme {seconds} sn önce"),
        Language::Arabic => format!("آخر نجاح قبل {seconds} ثانية"),
        Language::Russian => format!("Данные получены {seconds} с назад"),
    }
}

const fn taskbar_label(show_remaining: bool, language: Language) -> &'static str {
    match (show_remaining, language) {
        (true, Language::Korean) => "남은 사용량",
        (true, Language::English) => "Remaining usage",
        (true, Language::Spanish) => "Uso restante",
        (true, Language::PortugueseBrazil) => "Uso restante",
        (true, Language::Indonesian) => "Sisa penggunaan",
        (true, Language::Japanese) => "残り使用量",
        (true, Language::Hindi) => "शेष उपयोग",
        (true, Language::German) => "Verbleibende Nutzung",
        (true, Language::French) => "Utilisation restante",
        (true, Language::Vietnamese) => "Mức dùng còn lại",
        (true, Language::Turkish) => "Kalan kullanım",
        (true, Language::Arabic) => "الاستخدام المتبقي",
        (true, Language::Russian) => "Осталось",
        (false, Language::Korean) => "주간 사용량",
        (false, Language::English) => "Weekly usage",
        (false, Language::Spanish) => "Uso semanal",
        (false, Language::PortugueseBrazil) => "Uso semanal",
        (false, Language::Indonesian) => "Penggunaan mingguan",
        (false, Language::Japanese) => "週間使用量",
        (false, Language::Hindi) => "साप्ताहिक उपयोग",
        (false, Language::German) => "Wöchentliche Nutzung",
        (false, Language::French) => "Utilisation hebdomadaire",
        (false, Language::Vietnamese) => "Mức dùng hằng tuần",
        (false, Language::Turkish) => "Haftalık kullanım",
        (false, Language::Arabic) => "الاستخدام الأسبوعي",
        (false, Language::Russian) => "Использовано",
    }
}

const fn codex_usage_title(language: Language) -> &'static str {
    match language {
        Language::Korean => "Codex 사용량",
        Language::English => "Codex usage",
        Language::Spanish => "Uso de Codex",
        Language::PortugueseBrazil => "Uso do Codex",
        Language::Indonesian => "Penggunaan Codex",
        Language::Japanese => "Codex 使用量",
        Language::Hindi => "Codex उपयोग",
        Language::German => "Codex-Nutzung",
        Language::French => "Utilisation de Codex",
        Language::Vietnamese => "Mức dùng Codex",
        Language::Turkish => "Codex kullanımı",
        Language::Arabic => "استخدام Codex",
        Language::Russian => "Использование Codex",
    }
}

const fn taskbar_usage_title_prefix(language: Language) -> &'static str {
    match language {
        Language::Spanish => "Uso de Codex",
        Language::PortugueseBrazil => "Uso do Codex",
        Language::Indonesian => "Penggunaan Codex",
        Language::Japanese => "Codex 使用量",
        Language::Hindi => "Codex उपयोग",
        Language::German => "Codex-Nutzung",
        Language::French => "Utilisation de Codex",
        Language::Vietnamese => "Mức dùng Codex",
        Language::Turkish => "Codex kullanımı",
        Language::Arabic => "استخدام Codex",
        Language::Korean | Language::English | Language::Russian => codex_usage_title(language),
    }
}

pub(crate) const fn current_usage_label(language: Language) -> &'static str {
    match language {
        Language::Korean => "현재 사용량",
        Language::English => "Current usage",
        Language::Spanish => "Uso actual",
        Language::PortugueseBrazil => "Uso atual",
        Language::Indonesian => "Penggunaan saat ini",
        Language::Japanese => "現在の使用量",
        Language::Hindi => "वर्तमान उपयोग",
        Language::German => "Aktuelle Nutzung",
        Language::French => "Utilisation actuelle",
        Language::Vietnamese => "Mức dùng hiện tại",
        Language::Turkish => "Geçerli kullanım",
        Language::Arabic => "الاستخدام الحالي",
        Language::Russian => "Использовано",
    }
}

pub(crate) const fn remaining_usage_label(language: Language) -> &'static str {
    match language {
        Language::Korean => "남은 사용량",
        Language::English => "Remaining",
        Language::Spanish => "Restante",
        Language::PortugueseBrazil => "Restante",
        Language::Indonesian => "Tersisa",
        Language::Japanese => "残り",
        Language::Hindi => "शेष",
        Language::German => "Verbleibend",
        Language::French => "Restant",
        Language::Vietnamese => "Còn lại",
        Language::Turkish => "Kalan",
        Language::Arabic => "المتبقي",
        Language::Russian => "Осталось",
    }
}

pub(crate) const fn reset_at_label(language: Language) -> &'static str {
    match language {
        Language::Korean => "초기화 시각",
        Language::English => "Reset at",
        Language::Spanish => "Se restablece",
        Language::PortugueseBrazil => "Redefine em",
        Language::Indonesian => "Direset pada",
        Language::Japanese => "リセット時刻",
        Language::Hindi => "रीसेट समय",
        Language::German => "Zurücksetzen um",
        Language::French => "Réinitialisation à",
        Language::Vietnamese => "Đặt lại lúc",
        Language::Turkish => "Sıfırlanma zamanı",
        Language::Arabic => "إعادة التعيين عند",
        Language::Russian => "Сброс",
    }
}

pub(crate) const fn status_label(language: Language) -> &'static str {
    match language {
        Language::Korean => "상태",
        Language::English => "Status",
        Language::Spanish => "Estado",
        Language::PortugueseBrazil => "Status",
        Language::Indonesian => "Status",
        Language::Japanese => "状態",
        Language::Hindi => "स्थिति",
        Language::German => "Status",
        Language::French => "État",
        Language::Vietnamese => "Trạng thái",
        Language::Turkish => "Durum",
        Language::Arabic => "الحالة",
        Language::Russian => "Состояние",
    }
}

fn taskbar_risk_text(percent: f64, language: Language) -> &'static str {
    match (percent, language) {
        (value, Language::Korean) if value >= 90.0 => "위험",
        (value, Language::English) if value >= 90.0 => "Critical",
        (value, Language::Spanish) if value >= 90.0 => "Crítico",
        (value, Language::PortugueseBrazil) if value >= 90.0 => "Crítico",
        (value, Language::Indonesian) if value >= 90.0 => "Kritis",
        (value, Language::Japanese) if value >= 90.0 => "危険",
        (value, Language::Hindi) if value >= 90.0 => "गंभीर",
        (value, Language::German) if value >= 90.0 => "Kritisch",
        (value, Language::French) if value >= 90.0 => "Critique",
        (value, Language::Vietnamese) if value >= 90.0 => "Nghiêm trọng",
        (value, Language::Turkish) if value >= 90.0 => "Kritik",
        (value, Language::Arabic) if value >= 90.0 => "حرج",
        (value, Language::Russian) if value >= 90.0 => "Критический расход",
        (value, Language::Korean) if value >= 70.0 => "주의",
        (value, Language::English) if value >= 70.0 => "Warning",
        (value, Language::Spanish) if value >= 70.0 => "Advertencia",
        (value, Language::PortugueseBrazil) if value >= 70.0 => "Atenção",
        (value, Language::Indonesian) if value >= 70.0 => "Peringatan",
        (value, Language::Japanese) if value >= 70.0 => "注意",
        (value, Language::Hindi) if value >= 70.0 => "चेतावनी",
        (value, Language::German) if value >= 70.0 => "Warnung",
        (value, Language::French) if value >= 70.0 => "Avertissement",
        (value, Language::Vietnamese) if value >= 70.0 => "Cảnh báo",
        (value, Language::Turkish) if value >= 70.0 => "Uyarı",
        (value, Language::Arabic) if value >= 70.0 => "تحذير",
        (value, Language::Russian) if value >= 70.0 => "Высокий расход",
        (_, Language::Korean) => "안정",
        (_, Language::English) => "Healthy",
        (_, Language::Spanish) => "Correcto",
        (_, Language::PortugueseBrazil) => "Saudável",
        (_, Language::Indonesian) => "Sehat",
        (_, Language::Japanese) => "正常",
        (_, Language::Hindi) => "ठीक",
        (_, Language::German) => "In Ordnung",
        (_, Language::French) => "Sain",
        (_, Language::Vietnamese) => "Ổn định",
        (_, Language::Turkish) => "Sağlıklı",
        (_, Language::Arabic) => "سليم",
        (_, Language::Russian) => "В норме",
    }
}

fn effective_language(preference: LanguagePreference) -> Language {
    let (language, locale) = native::user_ui_language();
    resolve_windows_language(preference, language, locale.as_deref())
}

fn update_checker() -> Option<UpdateChecker> {
    UpdateChecker::new(
        env!("CARGO_PKG_VERSION"),
        option_env!("CARGO_PKG_REPOSITORY").filter(|value| !value.is_empty()),
        64 * 1024,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiagnosticSummary {
    settings_valid: bool,
    proxy_present: bool,
    auth_exists: bool,
    taskbar_available: bool,
    cli: &'static str,
    app_server: &'static str,
    login: &'static str,
    response_format: &'static str,
}

impl DiagnosticSummary {
    fn localized(&self, language: Language) -> (&'static str, String) {
        let copy = diagnostic_copy(language);
        match language {
            Language::Korean => (
                "Codex 사용량 모니터 진단",
                format!(
                    "설정: {}\n프록시 설정: {}\n로그인 파일: {}\n작업 표시줄 호환성: {}\nCodex CLI: {}\n앱 서버: {}\n로그인: {}\n응답 형식: {}",
                    pass_fail(self.settings_valid, language),
                    if self.proxy_present { "감지됨" } else { "없음" },
                    pass_fail(self.auth_exists, language),
                    pass_fail(self.taskbar_available, language),
                    diagnostic_status(self.cli, language),
                    diagnostic_status(self.app_server, language),
                    diagnostic_status(self.login, language),
                    diagnostic_status(self.response_format, language),
                ),
            ),
            Language::English => (
                "Codex Usage Monitor diagnostics",
                format!(
                    "Settings: {}\nProxy configuration: {}\nLogin file: {}\nTaskbar compatibility: {}\nCodex CLI: {}\nApp server: {}\nLogin: {}\nResponse format: {}",
                    pass_fail(self.settings_valid, language),
                    if self.proxy_present { "detected" } else { "none" },
                    pass_fail(self.auth_exists, language),
                    pass_fail(self.taskbar_available, language),
                    self.cli,
                    self.app_server,
                    self.login,
                    self.response_format,
                ),
            ),
            _ => (
                copy.title,
                format!(
                    "{}: {}\n{}: {}\n{}: {}\n{}: {}\n{}: {}\n{}: {}\n{}: {}\n{}: {}",
                    copy.settings,
                    pass_fail(self.settings_valid, language),
                    copy.proxy,
                    proxy_presence(self.proxy_present, language),
                    copy.login_file,
                    pass_fail(self.auth_exists, language),
                    copy.taskbar,
                    pass_fail(self.taskbar_available, language),
                    copy.cli,
                    diagnostic_status(self.cli, language),
                    copy.app_server,
                    diagnostic_status(self.app_server, language),
                    copy.login,
                    diagnostic_status(self.login, language),
                    copy.response_format,
                    diagnostic_status(self.response_format, language),
                ),
            ),
        }
    }
}

struct DiagnosticCopy {
    title: &'static str,
    settings: &'static str,
    proxy: &'static str,
    login_file: &'static str,
    taskbar: &'static str,
    cli: &'static str,
    app_server: &'static str,
    login: &'static str,
    response_format: &'static str,
}

const fn diagnostic_copy(language: Language) -> DiagnosticCopy {
    match language {
        Language::Korean => DiagnosticCopy {
            title: "Codex 사용량 모니터 진단",
            settings: "설정",
            proxy: "프록시 설정",
            login_file: "로그인 파일",
            taskbar: "작업 표시줄 호환성",
            cli: "Codex CLI",
            app_server: "앱 서버",
            login: "로그인",
            response_format: "응답 형식",
        },
        Language::English => DiagnosticCopy {
            title: "Codex Usage Monitor diagnostics",
            settings: "Settings",
            proxy: "Proxy configuration",
            login_file: "Login file",
            taskbar: "Taskbar compatibility",
            cli: "Codex CLI",
            app_server: "App server",
            login: "Login",
            response_format: "Response format",
        },
        Language::Spanish => DiagnosticCopy {
            title: "Diagnóstico de Codex Usage Monitor",
            settings: "Configuración",
            proxy: "Configuración de proxy",
            login_file: "Archivo de inicio de sesión",
            taskbar: "Compatibilidad con la barra de tareas",
            cli: "Codex CLI",
            app_server: "Servidor de la app",
            login: "Inicio de sesión",
            response_format: "Formato de respuesta",
        },
        Language::PortugueseBrazil => DiagnosticCopy {
            title: "Diagnóstico do Codex Usage Monitor",
            settings: "Configurações",
            proxy: "Configuração de proxy",
            login_file: "Arquivo de login",
            taskbar: "Compatibilidade com a barra de tarefas",
            cli: "Codex CLI",
            app_server: "Servidor do app",
            login: "Login",
            response_format: "Formato da resposta",
        },
        Language::Indonesian => DiagnosticCopy {
            title: "Diagnostik Codex Usage Monitor",
            settings: "Pengaturan",
            proxy: "Konfigurasi proxy",
            login_file: "File login",
            taskbar: "Kompatibilitas taskbar",
            cli: "Codex CLI",
            app_server: "Server aplikasi",
            login: "Login",
            response_format: "Format respons",
        },
        Language::Japanese => DiagnosticCopy {
            title: "Codex 使用量モニター診断",
            settings: "設定",
            proxy: "プロキシ設定",
            login_file: "ログインファイル",
            taskbar: "タスクバー互換性",
            cli: "Codex CLI",
            app_server: "アプリサーバー",
            login: "ログイン",
            response_format: "応答形式",
        },
        Language::Hindi => DiagnosticCopy {
            title: "Codex Usage Monitor निदान",
            settings: "सेटिंग्स",
            proxy: "प्रॉक्सी कॉन्फ़िगरेशन",
            login_file: "लॉगिन फ़ाइल",
            taskbar: "टास्कबार संगतता",
            cli: "Codex CLI",
            app_server: "ऐप सर्वर",
            login: "लॉगिन",
            response_format: "प्रतिक्रिया प्रारूप",
        },
        Language::German => DiagnosticCopy {
            title: "Codex Usage Monitor Diagnose",
            settings: "Einstellungen",
            proxy: "Proxy-Konfiguration",
            login_file: "Anmeldedatei",
            taskbar: "Taskleisten-Kompatibilität",
            cli: "Codex CLI",
            app_server: "App-Server",
            login: "Anmeldung",
            response_format: "Antwortformat",
        },
        Language::French => DiagnosticCopy {
            title: "Diagnostic de Codex Usage Monitor",
            settings: "Paramètres",
            proxy: "Configuration du proxy",
            login_file: "Fichier de connexion",
            taskbar: "Compatibilité avec la barre des tâches",
            cli: "Codex CLI",
            app_server: "Serveur d'application",
            login: "Connexion",
            response_format: "Format de réponse",
        },
        Language::Vietnamese => DiagnosticCopy {
            title: "Chẩn đoán Codex Usage Monitor",
            settings: "Cài đặt",
            proxy: "Cấu hình proxy",
            login_file: "Tệp đăng nhập",
            taskbar: "Tương thích thanh tác vụ",
            cli: "Codex CLI",
            app_server: "Máy chủ ứng dụng",
            login: "Đăng nhập",
            response_format: "Định dạng phản hồi",
        },
        Language::Turkish => DiagnosticCopy {
            title: "Codex Usage Monitor tanılama",
            settings: "Ayarlar",
            proxy: "Proxy yapılandırması",
            login_file: "Oturum açma dosyası",
            taskbar: "Görev çubuğu uyumluluğu",
            cli: "Codex CLI",
            app_server: "Uygulama sunucusu",
            login: "Oturum açma",
            response_format: "Yanıt biçimi",
        },
        Language::Arabic => DiagnosticCopy {
            title: "تشخيص Codex Usage Monitor",
            settings: "الإعدادات",
            proxy: "إعدادات الوكيل",
            login_file: "ملف تسجيل الدخول",
            taskbar: "توافق شريط المهام",
            cli: "Codex CLI",
            app_server: "خادم التطبيق",
            login: "تسجيل الدخول",
            response_format: "تنسيق الاستجابة",
        },
        Language::Russian => DiagnosticCopy {
            title: "Диагностика монитора использования Codex",
            settings: "Настройки",
            proxy: "Прокси",
            login_file: "Файл авторизации",
            taskbar: "Совместимость с панелью задач",
            cli: "Codex CLI",
            app_server: "Сервер приложения",
            login: "Вход",
            response_format: "Формат ответа",
        },
    }
}

const fn pass_fail(value: bool, language: Language) -> &'static str {
    match (value, language) {
        (true, Language::Korean) => "정상",
        (false, Language::Korean) => "확인 필요",
        (true, Language::English) => "OK",
        (false, Language::English) => "needs attention",
        (true, Language::Spanish) => "correcto",
        (false, Language::Spanish) => "requiere atención",
        (true, Language::PortugueseBrazil) => "OK",
        (false, Language::PortugueseBrazil) => "requer atenção",
        (true, Language::Indonesian) => "OK",
        (false, Language::Indonesian) => "perlu perhatian",
        (true, Language::Japanese) => "正常",
        (false, Language::Japanese) => "確認が必要",
        (true, Language::Hindi) => "ठीक",
        (false, Language::Hindi) => "ध्यान चाहिए",
        (true, Language::German) => "OK",
        (false, Language::German) => "Aufmerksamkeit erforderlich",
        (true, Language::French) => "OK",
        (false, Language::French) => "attention requise",
        (true, Language::Vietnamese) => "OK",
        (false, Language::Vietnamese) => "cần chú ý",
        (true, Language::Turkish) => "Tamam",
        (false, Language::Turkish) => "dikkat gerekiyor",
        (true, Language::Arabic) => "حسنًا",
        (false, Language::Arabic) => "يتطلب الانتباه",
        (true, Language::Russian) => "В норме",
        (false, Language::Russian) => "Требуется проверка",
    }
}

const fn proxy_presence(present: bool, language: Language) -> &'static str {
    match (present, language) {
        (true, Language::Korean) => "감지됨",
        (false, Language::Korean) => "없음",
        (true, Language::English) => "detected",
        (false, Language::English) => "none",
        (true, Language::Spanish) => "detectada",
        (false, Language::Spanish) => "ninguna",
        (true, Language::PortugueseBrazil) => "detectada",
        (false, Language::PortugueseBrazil) => "nenhuma",
        (true, Language::Indonesian) => "terdeteksi",
        (false, Language::Indonesian) => "tidak ada",
        (true, Language::Japanese) => "検出済み",
        (false, Language::Japanese) => "なし",
        (true, Language::Hindi) => "मिला",
        (false, Language::Hindi) => "कोई नहीं",
        (true, Language::German) => "erkannt",
        (false, Language::German) => "keine",
        (true, Language::French) => "détectée",
        (false, Language::French) => "aucune",
        (true, Language::Vietnamese) => "đã phát hiện",
        (false, Language::Vietnamese) => "không có",
        (true, Language::Turkish) => "algılandı",
        (false, Language::Turkish) => "yok",
        (true, Language::Arabic) => "تم الاكتشاف",
        (false, Language::Arabic) => "لا يوجد",
        (true, Language::Russian) => "Обнаружен",
        (false, Language::Russian) => "Отсутствует",
    }
}

fn diagnostic_status(value: &'static str, language: Language) -> &'static str {
    if matches!(language, Language::English) {
        return value;
    }
    match value {
        "ok" | "started" => diagnostic_ok(language),
        "unavailable" => diagnostic_unavailable(language),
        "failed" | "request failed" => diagnostic_failed(language),
        "invalid" => diagnostic_invalid(language),
        "not checked" => diagnostic_not_checked(language),
        "unknown" => diagnostic_unknown(language),
        _ => value,
    }
}

const fn diagnostic_ok(language: Language) -> &'static str {
    match language {
        Language::Korean => "정상",
        Language::English => "ok",
        Language::Spanish => "correcto",
        Language::PortugueseBrazil => "OK",
        Language::Indonesian => "OK",
        Language::Japanese => "正常",
        Language::Hindi => "ठीक",
        Language::German => "OK",
        Language::French => "OK",
        Language::Vietnamese => "OK",
        Language::Turkish => "Tamam",
        Language::Arabic => "حسنًا",
        Language::Russian => "В норме",
    }
}

const fn diagnostic_unavailable(language: Language) -> &'static str {
    match language {
        Language::Korean => "사용할 수 없음",
        Language::English => "unavailable",
        Language::Spanish => "no disponible",
        Language::PortugueseBrazil => "indisponível",
        Language::Indonesian => "tidak tersedia",
        Language::Japanese => "利用不可",
        Language::Hindi => "उपलब्ध नहीं",
        Language::German => "nicht verfügbar",
        Language::French => "indisponible",
        Language::Vietnamese => "không khả dụng",
        Language::Turkish => "kullanılamıyor",
        Language::Arabic => "غير متاح",
        Language::Russian => "Недоступно",
    }
}

const fn diagnostic_failed(language: Language) -> &'static str {
    match language {
        Language::Korean => "실패",
        Language::English => "failed",
        Language::Spanish => "falló",
        Language::PortugueseBrazil => "falhou",
        Language::Indonesian => "gagal",
        Language::Japanese => "失敗",
        Language::Hindi => "विफल",
        Language::German => "fehlgeschlagen",
        Language::French => "échec",
        Language::Vietnamese => "thất bại",
        Language::Turkish => "başarısız",
        Language::Arabic => "فشل",
        Language::Russian => "Ошибка",
    }
}

const fn diagnostic_invalid(language: Language) -> &'static str {
    match language {
        Language::Korean => "잘못됨",
        Language::English => "invalid",
        Language::Spanish => "no válido",
        Language::PortugueseBrazil => "inválido",
        Language::Indonesian => "tidak valid",
        Language::Japanese => "無効",
        Language::Hindi => "अमान्य",
        Language::German => "ungültig",
        Language::French => "invalide",
        Language::Vietnamese => "không hợp lệ",
        Language::Turkish => "geçersiz",
        Language::Arabic => "غير صالح",
        Language::Russian => "Некорректно",
    }
}

const fn diagnostic_not_checked(language: Language) -> &'static str {
    match language {
        Language::Korean => "확인하지 못함",
        Language::English => "not checked",
        Language::Spanish => "no comprobado",
        Language::PortugueseBrazil => "não verificado",
        Language::Indonesian => "belum diperiksa",
        Language::Japanese => "未確認",
        Language::Hindi => "जाँचा नहीं गया",
        Language::German => "nicht geprüft",
        Language::French => "non vérifié",
        Language::Vietnamese => "chưa kiểm tra",
        Language::Turkish => "kontrol edilmedi",
        Language::Arabic => "لم يتم الفحص",
        Language::Russian => "Без проверки",
    }
}

const fn diagnostic_unknown(language: Language) -> &'static str {
    match language {
        Language::Korean => "알 수 없음",
        Language::English => "unknown",
        Language::Spanish => "desconocido",
        Language::PortugueseBrazil => "desconhecido",
        Language::Indonesian => "tidak diketahui",
        Language::Japanese => "不明",
        Language::Hindi => "अज्ञात",
        Language::German => "unbekannt",
        Language::French => "inconnu",
        Language::Vietnamese => "không xác định",
        Language::Turkish => "bilinmiyor",
        Language::Arabic => "غير معروف",
        Language::Russian => "Неизвестно",
    }
}

fn run_safe_diagnostics(write_console: bool) -> io::Result<DiagnosticSummary> {
    let logger = DiagnosticLogger::new();
    let store = SettingsStore::new();
    let settings_valid = inspect_settings_for_diagnostics(&store, &logger)?;

    let proxy_present = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"]
        .into_iter()
        .any(|name| std::env::var_os(name).is_some());
    let _ = logger.record_safe(SafeDiagnostic::Proxy {
        present: proxy_present,
    });

    let auth_path = auth_path();
    let auth_exists = auth_path.is_file();
    let _ = logger.record_safe(SafeDiagnostic::Login {
        auth_path: auth_path.clone(),
        exists: auth_exists,
    });

    let taskbar_available = taskbar::taskbar_available();
    let _ = logger.record_safe(SafeDiagnostic::Taskbar {
        available: taskbar_available,
    });

    let cli_result = locate_supported_cli();
    match &cli_result {
        Ok(path) => {
            let _ = logger.record_safe(SafeDiagnostic::Cli {
                path: path.clone(),
                exists: path.is_file(),
            });
        }
        Err(_) => {
            let _ = logger.record_safe(SafeDiagnostic::Cli {
                path: PathBuf::from("<unavailable>"),
                exists: false,
            });
        }
    }

    let profile_diagnostics = diagnose_configured_profiles(&store, settings_valid)?;
    let rpc = profile_diagnostics.system_result;
    if let Err(error) = rpc {
        let code = match error {
            UsageError::CliNotFound | UsageError::UnsupportedCli => DiagnosticCode::CliUnavailable,
            UsageError::NotLoggedIn | UsageError::AuthenticationExpired => {
                DiagnosticCode::LoginUnavailable
            }
            _ => DiagnosticCode::RpcFailed,
        };
        let _ = logger.record_safe(SafeDiagnostic::Rpc { code });
    }

    let configured_profiles = profile_diagnostics.configured;
    let ok_profiles = profile_diagnostics.ok;
    let login_required_profiles = profile_diagnostics.login_required;
    let request_failed_profiles = profile_diagnostics.request_failed;
    let _ = logger.record_safe(profile_diagnostics.safe_diagnostic(settings_valid));

    let cli_status = if cli_result.is_ok() {
        "ok"
    } else {
        "unavailable"
    };
    let app_server_status = match rpc {
        Ok(_) => "ok",
        Err(UsageError::CliNotFound | UsageError::UnsupportedCli) => "not checked",
        Err(UsageError::AppServerStartFailed) => "failed",
        Err(_) => "started",
    };
    let login_status = match rpc {
        Ok(_) => "ok",
        Err(UsageError::NotLoggedIn | UsageError::AuthenticationExpired) => "failed",
        Err(
            UsageError::CliNotFound | UsageError::UnsupportedCli | UsageError::AppServerStartFailed,
        ) => "not checked",
        Err(_) => "unknown",
    };
    let response_format_status = match rpc {
        Ok(_) => "ok",
        Err(UsageError::InvalidResponse | UsageError::RateLimitUnavailable) => "invalid",
        Err(UsageError::RequestFailed | UsageError::RpcTimeout | UsageError::RpcOverloaded) => {
            "request failed"
        }
        Err(_) => "not checked",
    };
    let summary = DiagnosticSummary {
        settings_valid,
        proxy_present,
        auth_exists,
        taskbar_available,
        cli: cli_status,
        app_server: app_server_status,
        login: login_status,
        response_format: response_format_status,
    };

    if write_console {
        println!("settings_valid={settings_valid}");
        println!("proxy_present={proxy_present}");
        println!("auth_path={}", safe_path_text(&auth_path));
        println!("auth_exists={auth_exists}");
        println!("taskbar_available={taskbar_available}");
        println!("cli={cli_status}");
        println!("app_server={app_server_status}");
        println!("login={login_status}");
        println!("response_format={response_format_status}");
        println!("profiles_configured={configured_profiles}");
        println!("profiles_ok={ok_profiles}");
        println!("profiles_login_required={login_required_profiles}");
        println!("profiles_request_failed={request_failed_profiles}");
        if let Err(error) = rpc {
            println!("usage_check={}", error.diagnostic_code());
        }
    }
    Ok(summary)
}

fn diagnose_configured_profiles(
    store: &SettingsStore,
    settings_valid: bool,
) -> io::Result<ProfileDiagnosticRun> {
    let provider = AppServerUsageProvider::new();
    if !settings_valid {
        return Ok(diagnose_profile_contexts(
            &provider,
            1,
            &[ProfileExecutionContext::system()],
        ));
    }
    let settings = store.load()?;
    let (service, startup) = ProfileSettingsService::start_with_recovery(
        store.clone(),
        settings,
        NativeProfileFileSystem::default(),
    );
    let run = diagnose_profile_contexts(
        &provider,
        startup.report().configured,
        startup.execution_contexts(),
    );
    service.stop()?;
    Ok(run)
}

fn auth_path() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
        .unwrap_or_else(|| PathBuf::from(".codex"))
        .join("auth.json")
}

fn safe_path_text(path: &std::path::Path) -> String {
    path.to_string_lossy().replace(['\r', '\n', '\0'], "?")
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        sync::Arc,
        time::{Duration, SystemTime},
    };

    use super::{
        append_consumption_pace_tooltip, append_forecast_tooltip, compact_decimal,
        consumption_pace_view, daily_usage_window_kind, data_state_for_snapshot, diagnostic_status,
        forecast_duration_text, forecast_view, is_official_release_marker, last_success_text,
        pass_fail, profile_usage_presentation_for_snapshot, profile_usage_presentation_for_window,
        proxy_presence, relaunch_args_for_mode, row_view, row_view_with_reset_time,
        status_with_update, taskbar_copy, taskbar_risk_text, AppRuntime, DiagnosticSummary,
    };
    use crate::codex::{LoginPageOpener, OperationCancellation, ProfileAccountProvider};
    use crate::windows::{
        ConsumptionPaceState, ConsumptionPaceView, ForecastView, ProfileUsageStatus, UiAction,
        UiBackend, WidgetDataState,
    };
    use crate::{
        domain::ResetDateTime, windows::UsageRowView, AsyncDiagnosticWriter, AvailableUpdate,
        CodexUsage, ConsumptionPaceAssessment, ConsumptionPaceLevel, ConsumptionPaceMetrics,
        CorrelatedProfileSettingsEvent, DiagnosticLogger, Forecast, ForecastQuality,
        ForecastResult, Language, LanguagePreference, NativeProfileFileSystem, PollSnapshot,
        ProfileExecutionContext, ProfilePollingService, ProfileRuntimeState,
        ProfileSettingsOperation, ProfileSettingsRequestId, ProfileSettingsService, ResetCredits,
        Settings, SettingsStore, UpdateCheckNotice, UpdatePresentation, UpdatePresentationStatus,
        UsageError, UsageForecastService, UsageHistoryStore, UsageLevel, UsageProfileId,
        UsageProfileRoot, UsageWindow, WindowKind,
    };

    fn usage_window(used_percent: f64) -> UsageWindow {
        UsageWindow::new(WindowKind::Secondary, used_percent, None, None).unwrap()
    }

    #[test]
    fn daily_usage_prefers_secondary_and_falls_back_to_primary() {
        assert_eq!(
            daily_usage_window_kind(true, true),
            Some(WindowKind::Secondary)
        );
        assert_eq!(
            daily_usage_window_kind(false, true),
            Some(WindowKind::Primary)
        );
        assert_eq!(daily_usage_window_kind(false, false), None);
    }

    #[test]
    fn profile_email_is_visible_only_for_a_current_authenticated_snapshot() {
        let mut snapshot = PollSnapshot {
            usage: Some(CodexUsage {
                account_email: crate::AccountEmail::new("work@example.invalid".to_owned()),
                primary: Some(usage_window(25.0)),
                secondary: None,
                reset_credits: None,
                fetched_at: std::time::UNIX_EPOCH,
                daily_token_usage: Vec::new(),
            }),
            ..PollSnapshot::default()
        };
        let present = |snapshot: &PollSnapshot, login_required| {
            profile_usage_presentation_for_snapshot(
                Some(snapshot),
                login_required,
                Language::English,
            )
            .account_email
        };
        assert_eq!(
            present(&snapshot, false).unwrap().as_str(),
            "work@example.invalid"
        );
        assert!(present(&snapshot, true).is_none());
        snapshot.is_stale = true;
        assert!(present(&snapshot, false).is_none());
        snapshot.is_stale = false;
        snapshot.last_error = Some(UsageError::RpcTimeout);
        assert!(present(&snapshot, false).is_none());
    }

    #[test]
    fn profile_usage_presentation_keeps_summary_and_typed_consumed_usage() {
        let presentation = profile_usage_presentation_for_window(Some(&usage_window(81.4)));
        assert_eq!(presentation.used_percent, Some(81));
        assert_eq!(presentation.usage_status, Some(ProfileUsageStatus::Warning));
    }

    #[test]
    fn profile_usage_presentation_omits_fake_progress_without_valid_usage() {
        let presentation = profile_usage_presentation_for_window(None);
        assert_eq!(presentation.used_percent, None);
        assert_eq!(presentation.usage_status, None);
    }

    #[test]
    fn profile_usage_presentation_keeps_retained_usage_after_a_transient_error() {
        let snapshot = PollSnapshot {
            usage: Some(CodexUsage {
                account_email: None,
                primary: None,
                secondary: Some(usage_window(81.4)),
                reset_credits: None,
                fetched_at: std::time::UNIX_EPOCH,
                daily_token_usage: Vec::new(),
            }),
            last_error: Some(UsageError::RequestFailed),
            ..PollSnapshot::default()
        };

        let presentation =
            profile_usage_presentation_for_snapshot(Some(&snapshot), false, Language::English);

        assert_eq!(presentation.used_percent, Some(81));
        assert_eq!(presentation.usage_status, Some(ProfileUsageStatus::Warning));
    }

    #[test]
    fn profile_usage_presentation_summarizes_reset_credits_and_both_limit_windows() {
        let snapshot = PollSnapshot {
            usage: Some(CodexUsage {
                account_email: None,
                primary: Some(
                    UsageWindow::new(WindowKind::Primary, 28.0, Some(300), None).unwrap(),
                ),
                secondary: Some(
                    UsageWindow::new(WindowKind::Secondary, 81.0, Some(10_080), None).unwrap(),
                ),
                reset_credits: Some(ResetCredits {
                    available_count: 2,
                    nearest_expiry: None,
                }),
                fetched_at: std::time::UNIX_EPOCH,
                daily_token_usage: Vec::new(),
            }),
            ..PollSnapshot::default()
        };

        let presentation =
            profile_usage_presentation_for_snapshot(Some(&snapshot), false, Language::English);

        assert_eq!(presentation.summary, "Reset coupons: 2");
        assert!(presentation.details.contains("28% used"));
        assert!(presentation.details.contains("81% used"));
        assert!(presentation.details.contains(" | "));
    }

    #[test]
    fn profile_success_event_preserves_newer_local_preferences() {
        let mut state = ProfileRuntimeState::new(
            Settings::default(),
            UsageProfileRoot::new(std::path::PathBuf::from("runtime-preference-test")),
        );
        state.settings.show_remaining_percent = true;
        let mut worker_settings = Settings::default();
        let id = worker_settings.usage_profiles.add("Work").unwrap().id();
        state.request_add("Work".to_owned()).unwrap();
        let request_id = ProfileSettingsRequestId::new(1).unwrap();
        state.bind_settings_request(request_id, ProfileSettingsOperation::Add);

        state.apply_settings_event(CorrelatedProfileSettingsEvent::Added {
            request_id,
            settings: worker_settings,
            id,
        });

        assert!(state.settings.show_remaining_percent);
        assert_eq!(
            state.settings.usage_profiles.managed()[0].id(),
            UsageProfileId::Managed(1)
        );
    }

    #[test]
    fn selected_profile_without_cached_usage_renders_loading() {
        assert_eq!(
            data_state_for_snapshot(&PollSnapshot::default(), false),
            WidgetDataState::Loading
        );
    }

    #[test]
    fn custom_system_profile_name_is_used_outside_manager() {
        let mut settings = Settings::default();
        settings
            .usage_profiles
            .rename(UsageProfileId::System, "Main")
            .unwrap();
        settings.language = LanguagePreference::English;

        let mut runtime = test_app_runtime(settings);
        let snapshot = runtime.snapshot();
        let ui_settings = runtime.settings();
        runtime.shutdown();

        assert_eq!(snapshot.usage_profile_label, "Main");
        assert!(snapshot
            .taskbar_tooltip
            .starts_with("Usage profiles: Main\n"));
        assert_eq!(
            snapshot.consumption_pace.state,
            ConsumptionPaceState::Measuring
        );
        assert!(snapshot.taskbar_tooltip.contains("Measuring usage pace"));
        assert_eq!(
            ui_settings
                .usage_profiles
                .iter()
                .find(|profile| profile.id == UsageProfileId::System)
                .map(|profile| profile.label.as_str()),
            Some("Main")
        );
    }

    #[test]
    fn failed_system_rename_save_preserves_local_state_and_records_safe_diagnostic() {
        let root = std::env::temp_dir().join(format!(
            "codex-peek-system-rename-failure-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let blocked_store_root = root.join("blocked-settings-root");
        std::fs::write(&blocked_store_root, b"not a directory").unwrap();
        let store = SettingsStore::for_root(&blocked_store_root);
        let log_path = root.join("diagnostics.log");
        let diagnostics = AsyncDiagnosticWriter::start(DiagnosticLogger::for_path(&log_path), 8);
        let mut runtime =
            test_app_runtime_with_store(Settings::default(), store, Some(diagnostics));

        runtime.dispatch(UiAction::RenameUsageProfile(
            UsageProfileId::System,
            "Main".to_owned(),
        ));
        assert!(runtime
            .profile_state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .mutation_pending());

        assert_eq!(
            runtime.profile_settings().flush().unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        runtime.drain_profile_events();
        let settings = runtime.settings_snapshot();
        assert_eq!(settings.usage_profiles.system_label(), None);
        assert_eq!(settings.usage_profiles.selected(), UsageProfileId::System);
        assert!(!runtime
            .profile_state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .mutation_pending());

        runtime.shutdown();
        let diagnostic = std::fs::read_to_string(&log_path).unwrap();
        assert!(diagnostic.contains("settings_invalid valid=false"));
        assert!(!diagnostic.contains("Main"));
        let _ = std::fs::remove_dir_all(root);
    }

    struct DisplayProfileProvider;

    impl ProfileAccountProvider for DisplayProfileProvider {
        fn fetch_profile(
            &self,
            _profile: &ProfileExecutionContext,
            _allow_auth_refresh: bool,
            _cancellation: OperationCancellation,
        ) -> Result<CodexUsage, UsageError> {
            Err(UsageError::NotLoggedIn)
        }

        fn login_profile(
            &self,
            _profile: &ProfileExecutionContext,
            _open: LoginPageOpener,
            _cancellation: OperationCancellation,
        ) -> Result<bool, UsageError> {
            Ok(false)
        }

        fn logout_profile(
            &self,
            _profile: &ProfileExecutionContext,
            _cancellation: OperationCancellation,
        ) -> Result<(), UsageError> {
            Ok(())
        }
    }

    fn test_app_runtime(settings: Settings) -> AppRuntime {
        let store = SettingsStore::for_root(std::env::temp_dir().join(format!(
            "codex-peek-app-display-test-{}",
            std::process::id()
        )));
        test_app_runtime_with_store(settings, store, None)
    }

    fn test_app_runtime_with_store(
        settings: Settings,
        store: SettingsStore,
        diagnostics: Option<AsyncDiagnosticWriter>,
    ) -> AppRuntime {
        let profile_settings = ProfileSettingsService::start(
            store.clone(),
            settings.clone(),
            NativeProfileFileSystem::default(),
        );
        let profile_poller = ProfilePollingService::start(
            Arc::new(DisplayProfileProvider),
            vec![ProfileExecutionContext::system()],
            UsageProfileId::System,
            settings.refresh_interval_minutes,
            settings.auto_auth_refresh,
        )
        .expect("system-only profile poller starts");
        let usage_forecast = Arc::new(UsageForecastService::start(
            UsageHistoryStore::for_root(store.root().to_path_buf()),
            [UsageProfileId::System],
            crate::ForecastPolicy::default(),
        ));
        usage_forecast.set_enabled(settings.usage_forecast_enabled);
        AppRuntime {
            profile_settings: Some(profile_settings),
            profile_poller: Some(profile_poller),
            usage_forecast: Some(usage_forecast),
            profile_state: std::sync::Mutex::new(ProfileRuntimeState::new(
                settings,
                UsageProfileRoot::new(store.root().to_path_buf()),
            )),
            diagnostics,
            startup_hidden: false,
            update_presentation: UpdatePresentation::default(),
            official_release_build: true,
            update_client: Arc::new(crate::UreqHttpClient),
            relaunch_args: Vec::new(),
            restart_ready: None,
        }
    }

    #[test]
    fn update_status_is_appended_without_hiding_usage_error() {
        assert_eq!(
            status_with_update(
                "Usage request failed".to_owned(),
                UpdatePresentationStatus::Failed,
                Language::English,
            ),
            "Usage request failed · Update check failed"
        );
    }

    struct ScheduledReleaseClient {
        responses: std::sync::Mutex<
            std::collections::VecDeque<Result<crate::HttpResponse, crate::UpdateCheckError>>,
        >,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl crate::ReleaseHttpClient for ScheduledReleaseClient {
        fn get(
            &self,
            url: &str,
            _agent: &str,
            _timeout: Duration,
            _max_bytes: usize,
        ) -> Result<crate::HttpResponse, crate::UpdateCheckError> {
            assert_eq!(url, crate::release_api_url());
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.responses.lock().unwrap().pop_front().unwrap()
        }
    }

    fn release_response(version: &str) -> Result<crate::HttpResponse, crate::UpdateCheckError> {
        Ok(crate::HttpResponse {
            status: 200,
            body: serde_json::to_vec(&serde_json::json!({
                "tag_name": format!("v{version}"),
                "html_url": format!("https://github.com/lastloony/CodexPeek-ru/releases/tag/v{version}")
            }))
            .unwrap(),
        })
    }

    fn wait_for_update_worker(runtime: &AppRuntime) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while runtime.update_presentation.status() == UpdatePresentationStatus::Checking {
            assert!(
                std::time::Instant::now() < deadline,
                "update worker stalled"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn periodic_update_checks_notify_after_release_and_retry_failure() {
        let client = Arc::new(ScheduledReleaseClient {
            responses: std::sync::Mutex::new(std::collections::VecDeque::from([
                release_response(env!("CARGO_PKG_VERSION")),
                Err(crate::UpdateCheckError::Network),
                release_response("99.0.0"),
            ])),
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let mut runtime = test_app_runtime_with_store(
            Settings::default(),
            SettingsStore::for_root(
                std::env::temp_dir()
                    .join(format!("codex-peek-update-schedule-{}", std::process::id())),
            ),
            None,
        );
        runtime.update_client = client.clone();
        runtime.start_automatic_update_check();
        wait_for_update_worker(&runtime);
        assert!(runtime.take_update_notice().is_none());
        let start = std::time::UNIX_EPOCH
            + Duration::from_secs(runtime.settings_snapshot().last_update_check_unix.unwrap());
        let day = Duration::from_secs(24 * 60 * 60);
        runtime.poll_background_tasks(start + day - Duration::from_secs(1));
        assert_eq!(client.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        runtime.poll_background_tasks(start + day);
        wait_for_update_worker(&runtime);
        assert_eq!(
            runtime.update_presentation.status(),
            UpdatePresentationStatus::Failed
        );
        assert!(runtime.take_update_notice().is_none());
        runtime.poll_background_tasks(start + day + Duration::from_secs(899));
        assert_eq!(client.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        runtime.poll_background_tasks(start + day + Duration::from_secs(900));
        wait_for_update_worker(&runtime);
        assert!(
            matches!(runtime.take_update_notice(), Some(UpdateCheckNotice::Available(update)) if update.version.to_string() == "99.0.0")
        );
        assert_eq!(client.calls.load(std::sync::atomic::Ordering::SeqCst), 3);
        runtime.shutdown();
    }

    #[test]
    fn periodic_update_checks_respect_skips_build_channel_and_clock_changes() {
        let client = Arc::new(ScheduledReleaseClient {
            responses: std::sync::Mutex::new(std::collections::VecDeque::from([
                release_response("99.0.0"),
                release_response("100.0.0"),
            ])),
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let mut runtime = test_app_runtime_with_store(
            Settings {
                dismissed_update_version: Some("99.0.0".to_owned()),
                ..Settings::default()
            },
            SettingsStore::for_root(std::env::temp_dir().join(format!(
                "codex-peek-update-skip-schedule-{}",
                std::process::id()
            ))),
            None,
        );
        runtime.update_client = client.clone();
        let now = std::time::UNIX_EPOCH + Duration::from_secs(100_000);
        runtime.official_release_build = false;
        runtime.poll_background_tasks(now);
        assert_eq!(client.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(runtime.take_update_notice().is_none());
        runtime.official_release_build = true;
        runtime.poll_background_tasks(now);
        wait_for_update_worker(&runtime);
        assert_eq!(
            runtime.update_presentation.status(),
            UpdatePresentationStatus::Available
        );
        assert!(runtime.take_update_notice().is_none());
        // Even if the clock moves backward, the next release is checked once instead of on every
        // tick.
        runtime.poll_background_tasks(now - Duration::from_secs(1));
        wait_for_update_worker(&runtime);
        assert!(
            matches!(runtime.take_update_notice(), Some(UpdateCheckNotice::Available(update)) if update.version.to_string() == "100.0.0")
        );
        runtime.poll_background_tasks(now);
        assert_eq!(client.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        runtime.shutdown();
    }

    #[test]
    fn forecast_toggle_updates_ui_preference_and_service_visibility() {
        let mut runtime = test_app_runtime(Settings::default());
        assert!(runtime.settings().usage_forecast_enabled);

        let settings = runtime.dispatch(UiAction::ToggleUsageForecast);

        assert!(!settings.usage_forecast_enabled);
        assert!(!runtime.settings_snapshot().usage_forecast_enabled);
        assert!(runtime
            .usage_forecast()
            .forecast_at(
                UsageProfileId::System,
                WindowKind::Primary,
                std::time::SystemTime::now()
            )
            .is_none());

        let settings = runtime.dispatch(UiAction::ToggleUsageForecast);
        assert!(settings.usage_forecast_enabled);
        runtime.shutdown();
    }

    #[test]
    fn clear_forecast_history_is_an_action_without_changing_preference() {
        let mut runtime = test_app_runtime(Settings::default());
        let before = runtime.settings_snapshot().usage_forecast_enabled;

        let settings = runtime.dispatch(UiAction::ClearUsageHistory);

        assert_eq!(settings.usage_forecast_enabled, before);
        assert_eq!(runtime.settings_snapshot().usage_forecast_enabled, before);
        runtime.shutdown();
    }

    #[test]
    fn update_notice_remains_pending_until_the_ui_boundary_takes_it() {
        let mut runtime = test_app_runtime(Settings::default());
        runtime
            .update_presentation
            .begin_check(crate::UpdateCheckIntent::UserInitiated);
        runtime.update_presentation.record_result(Ok(None));

        let _ = runtime.snapshot();
        assert_eq!(
            runtime.take_update_notice(),
            Some(UpdateCheckNotice::Current)
        );
        assert!(runtime.take_update_notice().is_none());
        runtime.shutdown();
    }

    #[test]
    fn selecting_an_existing_automatic_update_queues_it_for_the_ui_boundary() {
        let mut runtime = test_app_runtime(Settings::default());
        let update = AvailableUpdate {
            version: semver::Version::parse("2.0.0").unwrap(),
            release_url: "https://github.com/owner/repo/releases/tag/v2.0.0".to_owned(),
            release_notes: None,
        };
        runtime
            .update_presentation
            .begin_check(crate::UpdateCheckIntent::Automatic);
        runtime
            .update_presentation
            .record_result(Ok(Some(update.clone())));

        let _ = runtime.dispatch(UiAction::CheckForUpdates);

        assert_eq!(
            runtime.take_update_notice(),
            Some(UpdateCheckNotice::Available(update))
        );
        runtime.shutdown();
    }

    #[test]
    fn update_dismissal_persists_only_the_validated_version() {
        let root = std::env::temp_dir().join(format!(
            "codex-peek-update-decisions-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = SettingsStore::for_root(&root);
        let mut runtime = test_app_runtime_with_store(Settings::default(), store, None);
        let update = AvailableUpdate {
            version: semver::Version::parse("2.0.0").unwrap(),
            release_url: "https://github.com/owner/repo/releases/tag/v2.0.0".to_owned(),
            release_notes: None,
        };
        runtime
            .update_presentation
            .begin_check(crate::UpdateCheckIntent::Automatic);
        runtime
            .update_presentation
            .record_result(Ok(Some(update.clone())));

        runtime.dispatch(UiAction::DismissUpdate("1.9.0".to_owned()));
        assert_eq!(runtime.settings_snapshot().dismissed_update_version, None);

        runtime.dispatch(UiAction::DismissUpdate("2.0.0".to_owned()));
        assert_eq!(
            runtime
                .settings_snapshot()
                .dismissed_update_version
                .as_deref(),
            Some("2.0.0")
        );

        runtime.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unofficial_build_warns_once_per_version_and_never_queues_installation() {
        assert!(is_official_release_marker(Some("1")));
        assert!(!is_official_release_marker(None));
        assert!(!is_official_release_marker(Some("0")));
        let root = std::env::temp_dir().join(format!(
            "codex-peek-unofficial-build-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = SettingsStore::for_root(&root);
        let mut runtime = test_app_runtime_with_store(Settings::default(), store, None);
        runtime.official_release_build = false;

        runtime.start_automatic_update_check();
        assert_eq!(
            runtime.take_update_notice(),
            Some(UpdateCheckNotice::UnofficialBuild)
        );
        assert_eq!(
            runtime
                .settings_snapshot()
                .unofficial_build_warning_version
                .as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );

        runtime.start_automatic_update_check();
        assert!(runtime.take_update_notice().is_none());

        let update = AvailableUpdate {
            version: semver::Version::parse("2.0.0").unwrap(),
            release_url: "https://github.com/owner/repo/releases/tag/v2.0.0".to_owned(),
            release_notes: None,
        };
        runtime
            .update_presentation
            .begin_check(crate::UpdateCheckIntent::Automatic);
        runtime
            .update_presentation
            .record_result(Ok(Some(update.clone())));
        let _ = runtime.take_update_notice();
        runtime.dispatch(UiAction::InstallUpdate(update));

        assert!(runtime.update_presentation.take_install_request().is_none());
        assert_eq!(
            runtime.take_update_notice(),
            Some(UpdateCheckNotice::UnofficialBuild)
        );
        runtime.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn self_update_relaunch_preserves_only_the_validated_startup_mode() {
        assert_eq!(
            relaunch_args_for_mode(crate::windows::LaunchMode::Startup),
            vec![OsString::from("--startup")]
        );
        assert!(relaunch_args_for_mode(crate::windows::LaunchMode::Normal).is_empty());
        assert!(relaunch_args_for_mode(crate::windows::LaunchMode::Diagnose).is_empty());
    }

    #[test]
    fn app_dynamic_copy_is_nonempty_for_every_language() {
        let row = UsageRowView {
            label: "7d".to_owned(),
            used_percent: 73.0,
            display_percent: 73.0,
            percent_text: "73%".to_owned(),
            reset_text: "2026-07-27 03:00".to_owned(),
            reset_countdown: None,
            level: UsageLevel::Caution,
            forecast: ForecastView::Hidden,
        };
        let summary = DiagnosticSummary {
            settings_valid: true,
            proxy_present: true,
            auth_exists: false,
            taskbar_available: true,
            cli: "ok",
            app_server: "started",
            login: "failed",
            response_format: "invalid",
        };

        for &language in Language::ALL {
            assert!(!last_success_text(42, language).trim().is_empty());
            assert!(last_success_text(42, language).contains("42"));
            assert!(!pass_fail(true, language).trim().is_empty());
            assert!(!pass_fail(false, language).trim().is_empty());
            assert!(!proxy_presence(true, language).trim().is_empty());
            assert!(!proxy_presence(false, language).trim().is_empty());
            for status in [
                "ok",
                "started",
                "unavailable",
                "failed",
                "request failed",
                "invalid",
                "not checked",
                "unknown",
            ] {
                assert!(!diagnostic_status(status, language).trim().is_empty());
            }
            assert!(!taskbar_risk_text(40.0, language).trim().is_empty());
            assert!(!taskbar_risk_text(75.0, language).trim().is_empty());
            assert!(!taskbar_risk_text(95.0, language).trim().is_empty());

            let used = taskbar_copy(Some(&row), language, "status", false, None);
            assert!(!used.label.trim().is_empty());
            assert!(used.tooltip.contains("73%"));
            assert!(used.tooltip.contains("27%"));
            assert!(used.tooltip.contains("2026-07-27 03:00"));
            assert!(used.tooltip.contains("status"));

            let remaining = taskbar_copy(Some(&row), language, "status", true, None);
            assert!(!remaining.label.trim().is_empty());
            assert!(remaining.tooltip.contains("73%"));
            assert!(remaining.tooltip.contains("27%"));

            let unavailable = taskbar_copy(None, language, "status", false, None);
            assert!(!unavailable.label.trim().is_empty());
            assert!(unavailable.tooltip.contains("status"));

            let reset_credits = "reset-credit-line";
            let used_with_reset =
                taskbar_copy(Some(&row), language, "status", false, Some(reset_credits));
            assert!(used_with_reset.tooltip.contains(reset_credits));
            let unavailable_with_reset =
                taskbar_copy(None, language, "status", false, Some(reset_credits));
            assert!(unavailable_with_reset.tooltip.contains(reset_credits));

            let (title, body) = summary.localized(language);
            assert!(!title.trim().is_empty());
            assert!(!body.trim().is_empty());
            assert!(body.contains("Codex CLI"));
            assert!(body.lines().count() >= 8);
        }
    }

    #[test]
    fn app_dynamic_copy_has_representative_unicode_translations() {
        assert_eq!(
            last_success_text(5, Language::Spanish),
            "Último éxito hace 5 s"
        );
        assert_eq!(
            taskbar_copy(None, Language::Japanese, "自動更新中", false, None).tooltip,
            "Codex 使用量\n状態: 自動更新中"
        );
        assert_eq!(taskbar_risk_text(95.0, Language::Arabic), "حرج");
        assert_eq!(pass_fail(false, Language::Hindi), "ध्यान चाहिए");
    }

    #[test]
    fn taskbar_copy_is_explicit_and_keeps_reset_details_in_the_tooltip() {
        let korean_row = UsageRowView {
            label: "7일".to_owned(),
            used_percent: 8.0,
            display_percent: 8.0,
            percent_text: "8%".to_owned(),
            reset_text: "2026-07-27 (월) 03:00".to_owned(),
            reset_countdown: None,
            level: UsageLevel::Stable,
            forecast: ForecastView::Hidden,
        };

        let korean = taskbar_copy(
            Some(&korean_row),
            Language::Korean,
            "자동 갱신 중",
            false,
            None,
        );
        assert_eq!(korean.label, "주간 사용량");
        assert!(korean.tooltip.starts_with("Codex 7일 사용량\n"));
        assert!(korean
            .tooltip
            .contains("현재 사용량: 8% · 남은 사용량: 92%"));
        assert!(korean
            .tooltip
            .contains("초기화 시각: 2026-07-27 (월) 03:00"));
        assert!(korean.tooltip.contains("상태: 안정"));

        let english_row = UsageRowView {
            label: "7d".to_owned(),
            reset_text: "2026-07-27 (Mon) 03:00".to_owned(),
            reset_countdown: None,
            ..korean_row.clone()
        };
        let english = taskbar_copy(
            Some(&english_row),
            Language::English,
            "Polling",
            false,
            None,
        );
        assert_eq!(english.label, "Weekly usage");
        assert!(english.tooltip.starts_with("Codex 7d usage\n"));
        assert!(english
            .tooltip
            .contains("Current usage: 8% · Remaining: 92%"));
        assert!(english.tooltip.contains("Reset at: 2026-07-27 (Mon) 03:00"));
        assert!(english.tooltip.contains("Status: Healthy"));

        let remaining = taskbar_copy(
            Some(&korean_row),
            Language::Korean,
            "자동 갱신 중",
            true,
            None,
        );
        assert_eq!(remaining.label, "남은 사용량");
        assert!(remaining.tooltip.contains("현재 사용량: 8%"));
        assert!(remaining.tooltip.contains("남은 사용량: 92%"));

        let unavailable = taskbar_copy(None, Language::Korean, "정보 없음", false, None);
        assert!(unavailable.tooltip.starts_with("Codex 사용량\n"));
        let unavailable = taskbar_copy(None, Language::English, "Unavailable", false, None);
        assert!(unavailable.tooltip.starts_with("Codex usage\n"));
    }

    #[test]
    fn taskbar_copy_appends_reset_credits_line_to_tooltip() {
        let row = UsageRowView {
            label: "7d".to_owned(),
            used_percent: 8.0,
            display_percent: 8.0,
            percent_text: "8%".to_owned(),
            reset_text: "2026-07-27 (Mon) 03:00".to_owned(),
            reset_countdown: None,
            level: UsageLevel::Stable,
            forecast: ForecastView::Hidden,
        };

        let korean = taskbar_copy(
            Some(&row),
            Language::Korean,
            "자동 갱신 중",
            false,
            Some("Full reset 1개 (만료 2026-07-31 (목) 23:59)"),
        );
        assert!(korean
            .tooltip
            .contains("Full reset 1개 (만료 2026-07-31 (목) 23:59)"));
        assert!(korean.tooltip.contains("상태: 안정"));

        let english = taskbar_copy(
            Some(&row),
            Language::English,
            "Polling",
            false,
            Some("Full reset: 1 (expires 2026-07-31 (Thu) 23:59)"),
        );
        assert!(english
            .tooltip
            .contains("Full reset: 1 (expires 2026-07-31 (Thu) 23:59)"));
        assert!(english.tooltip.contains("Status: Healthy"));
    }

    #[test]
    fn taskbar_remaining_percent_never_becomes_negative() {
        let row = UsageRowView {
            label: "7d".to_owned(),
            used_percent: 125.0,
            display_percent: 125.0,
            percent_text: "125%".to_owned(),
            reset_text: "1d".to_owned(),
            reset_countdown: None,
            level: UsageLevel::Limited,
            forecast: ForecastView::Hidden,
        };

        let copy = taskbar_copy(Some(&row), Language::English, "Critical", true, None);

        assert!(copy.tooltip.contains("Remaining: 0%"));
        assert_eq!(row.used_percent, 125.0);
    }

    #[test]
    fn row_view_shows_used_or_remaining_percent() {
        let window = UsageWindow::new(WindowKind::Primary, 8.0, None, None).unwrap();

        let used = row_view(&window, Language::English, false);
        assert_eq!(used.percent_text, "8%");
        assert_eq!(used.used_percent, 8.0);
        assert_eq!(used.display_percent, 8.0);

        let remaining = row_view(&window, Language::English, true);
        assert_eq!(remaining.percent_text, "92%");
        assert_eq!(remaining.used_percent, 8.0);
        assert_eq!(remaining.display_percent, 92.0);

        let over = UsageWindow::new(WindowKind::Primary, 125.0, None, None).unwrap();
        let remaining_clamped = row_view(&over, Language::English, true);
        assert_eq!(remaining_clamped.percent_text, "0%");
        assert_eq!(remaining_clamped.display_percent, 0.0);
    }

    #[test]
    fn usage_row_countdown_reads_the_reset_timestamp_against_the_snapshot_clock() {
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        let reset_at = now + std::time::Duration::from_secs(8_040);
        let mut window =
            crate::UsageWindow::new(crate::WindowKind::Primary, 35.0, Some(300), Some(reset_at))
                .unwrap();
        let row = |window: &crate::UsageWindow, now| {
            super::row_view_with_reset_time_and_forecast(
                window,
                Language::Russian,
                false,
                None,
                now,
                ForecastView::Hidden,
            )
        };
        assert_eq!(
            row(&window, now).reset_countdown.as_deref(),
            Some("2 ч 14 мин")
        );
        assert_eq!(
            row(&window, now + std::time::Duration::from_secs(60))
                .reset_countdown
                .as_deref(),
            Some("2 ч 13 мин")
        );
        window.resets_at = None;
        assert_eq!(row(&window, now).reset_countdown, None);
    }

    #[test]
    fn row_view_uses_absolute_local_reset_time_and_unavailable_fallback() {
        let window = UsageWindow::new(
            WindowKind::Secondary,
            8.0,
            Some(10_080),
            Some(std::time::UNIX_EPOCH),
        )
        .unwrap();
        let local_reset = ResetDateTime::new(2026, 7, 27, 1, 3, 4).unwrap();

        let korean = row_view_with_reset_time(&window, Language::Korean, false, Some(local_reset));
        assert_eq!(korean.reset_text, "2026-07-27 (월) 03:04");

        let english =
            row_view_with_reset_time(&window, Language::English, false, Some(local_reset));
        assert_eq!(english.reset_text, "2026-07-27 (Mon) 03:04");

        let unavailable = row_view_with_reset_time(&window, Language::English, false, None);
        assert_eq!(unavailable.reset_text, "Reset unavailable");
    }

    #[test]
    fn russian_usage_labels_follow_percentage_mode_and_keep_reset_time_absolute() {
        use crate::windows::popup::{tests::ready_view, usage_popup_presentation};

        let language = Language::Russian;
        let window = UsageWindow::new(WindowKind::Primary, 28.0, Some(135), None).unwrap();
        let reset = Some(ResetDateTime::new(2026, 7, 27, 1, 18, 30).unwrap());
        let mut view = ready_view();
        view.secondary = None;
        for (remaining, label, percent) in
            [(false, "Использовано", "28%"), (true, "Осталось", "72%")]
        {
            let row = row_view_with_reset_time(&window, language, remaining, reset);
            assert_eq!(row.label, "135 мин");
            assert_eq!(row.reset_text, "27.07.2026 (пн) 18:30");
            let copy = taskbar_copy(Some(&row), language, "Обновление данных", remaining, None);
            assert_eq!(copy.label, label);
            assert!(copy.tooltip.contains("Использовано: 28% · Осталось: 72%"));
            assert!(copy.tooltip.contains("Сброс: 27.07.2026 (пн) 18:30"));

            view.primary = Some(row);
            view.show_remaining_percent = remaining;
            let popup = usage_popup_presentation(&view, language);
            assert_eq!(popup.lead_label, label);
            assert_eq!(popup.lead_percent, percent);
        }
    }

    #[test]
    fn russian_profile_and_tooltip_explain_missing_usage_and_cli_failure() {
        let language = Language::Russian;
        let profile = profile_usage_presentation_for_snapshot(None, false, language);
        assert_eq!(profile.summary, "Данные об использовании недоступны");
        let status = UsageError::CliNotFound.user_message(language);
        let tooltip = taskbar_copy(None, language, status, false, None).tooltip;
        assert_eq!(
            tooltip,
            "Использование Codex\nСостояние: Codex CLI не найден."
        );
        assert_eq!(
            UsageError::RpcTimeout.user_message(language),
            "Codex не ответил вовремя."
        );
    }

    #[test]
    fn russian_forecast_and_pace_use_declined_durations() {
        let lang = Language::Russian;
        for (hours, expected) in [
            (1, "1 час"),
            (2, "2 часа"),
            (5, "5 часов"),
            (11, "11 часов"),
            (21, "21 час"),
            (22, "22 часа"),
        ] {
            let duration = Duration::from_secs(hours * 3_600);
            assert_eq!(
                forecast_duration_text(duration, lang).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(
            forecast_duration_text(Duration::from_secs(60), lang).as_deref(),
            Some("1 минуту")
        );
        assert_eq!(
            forecast_duration_text(Duration::from_secs(22 * 60), lang).as_deref(),
            Some("22 минуты")
        );
        assert_eq!(
            super::pace_duration_text(Duration::from_secs(22 * 86_400), lang),
            "22 дня"
        );
    }

    fn sample_forecast(
        now: SystemTime,
        seconds_until_exhaustion: u64,
        before_reset: Option<bool>,
        remaining_at_reset: Option<f64>,
    ) -> Forecast {
        Forecast {
            hourly_rate: 4.0,
            exhaustion_at: now + Duration::from_secs(seconds_until_exhaustion),
            exhausts_before_reset: before_reset,
            expected_used_percent_at_reset: remaining_at_reset.map(|value| 100.0 - value),
            expected_remaining_percent_at_reset: remaining_at_reset,
            sample_count: 8,
            observation_span: Duration::from_secs(2 * 60 * 60),
            quality: ForecastQuality::High,
        }
    }

    #[test]
    fn comfortable_pace_copy_explains_recent_activity_without_statistical_terms() {
        let view = consumption_pace_view(
            Some(ConsumptionPaceAssessment::Ready(ConsumptionPaceMetrics {
                level: ConsumptionPaceLevel::Comfortable,
                sample_count: 8,
                observation_span: Duration::from_secs(2 * 60 * 60),
                total_rise: 3.0,
                hourly_rate: 1.5,
                safe_hourly_rate: 4.0,
                expected_remaining_percent_at_reset: 42.0,
            })),
            true,
            Language::Korean,
        );

        assert_eq!(view.state, ConsumptionPaceState::Comfortable);
        assert_eq!(view.summary, "소비 속도: 여유");
        assert_eq!(
            view.detail.as_deref(),
            Some(
                "최근 2시간 동안 3% 사용 · 시간당 약 1.5%\n\
                 현재 속도면 초기화 시 약 42% 남아요"
            )
        );
    }

    #[test]
    fn pace_copy_covers_measuring_unavailable_disabled_and_exhausted() {
        let measuring = consumption_pace_view(
            Some(ConsumptionPaceAssessment::Measuring {
                sample_count: 2,
                observation_span: Duration::from_secs(20 * 60),
            }),
            true,
            Language::Korean,
        );
        assert_eq!(measuring.state, ConsumptionPaceState::Measuring);
        assert_eq!(
            measuring.summary,
            "소비 속도 측정 중 · 데이터 2/3 · 관측 20/30분"
        );

        let unavailable = consumption_pace_view(
            Some(ConsumptionPaceAssessment::Unavailable),
            true,
            Language::Korean,
        );
        assert_eq!(unavailable.state, ConsumptionPaceState::Unavailable);
        assert!(unavailable.summary.contains("초기화 시각"));

        let disabled = consumption_pace_view(None, false, Language::Korean);
        assert_eq!(disabled.state, ConsumptionPaceState::Disabled);
        assert_eq!(disabled.summary, "소비 속도 표시 꺼짐");

        let exhausted = consumption_pace_view(
            Some(ConsumptionPaceAssessment::Exhausted),
            true,
            Language::Korean,
        );
        assert_eq!(exhausted.state, ConsumptionPaceState::Exhausted);
        assert_eq!(exhausted.summary, "한도 소진됨");
    }

    #[test]
    fn pace_copy_explains_insufficient_activity_and_small_rates_without_zeroing_them() {
        let insufficient = consumption_pace_view(
            Some(ConsumptionPaceAssessment::InsufficientActivity),
            true,
            Language::Korean,
        );
        assert_eq!(
            insufficient.state,
            ConsumptionPaceState::InsufficientActivity
        );
        assert_eq!(
            insufficient.summary,
            "사용량 변화가 적어 소진 시점을 예측할 수 없음"
        );
        assert_eq!(compact_decimal(0.04, Language::English), "<0.1");
        assert_eq!(compact_decimal(0.0, Language::English), "0");
        assert_eq!(compact_decimal(0.04, Language::Russian), "<0,1");
        assert_eq!(compact_decimal(1.5, Language::Russian), "1,5");
    }

    #[test]
    fn pace_tooltip_omits_primary_only_forecast() {
        let pace = ConsumptionPaceView {
            state: ConsumptionPaceState::Comfortable,
            summary: "Usage pace: Comfortable".to_owned(),
            detail: Some(
                "Used 3% over the last 2 hours · about 1.5% per hour\n\
                 At this pace, about 42% will remain at reset"
                    .to_owned(),
            ),
        };
        let primary = UsageRowView {
            label: "5h".to_owned(),
            used_percent: 20.0,
            display_percent: 20.0,
            percent_text: "20%".to_owned(),
            reset_text: "tomorrow".to_owned(),
            reset_countdown: None,
            level: UsageLevel::Stable,
            forecast: ForecastView::ForecastAvailable {
                line: "primary estimate".to_owned(),
            },
        };
        let tooltip = append_consumption_pace_tooltip("Codex usage\nStatus: Polling", &pace);
        let tooltip = append_forecast_tooltip(&tooltip, Some(&primary), None, Language::English);

        assert_eq!(
            tooltip,
            "Codex usage\nStatus: Polling\n\nUsage pace: Comfortable\n\
             Used 3% over the last 2 hours · about 1.5% per hour\n\
             At this pace, about 42% will remain at reset"
        );
    }

    #[test]
    fn forecast_view_rounds_duration_and_localizes_state() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let result = forecast_view(
            Some(ForecastResult::ForecastAvailable(sample_forecast(
                now,
                14 * 60 * 60 + 20 * 60,
                None,
                None,
            ))),
            true,
            now,
            Language::English,
        );
        let ForecastView::ForecastAvailable { line } = result else {
            panic!("expected available forecast");
        };
        assert!(line.contains("about 14 hours"), "{line}");

        let long_term = forecast_view(
            Some(ForecastResult::ForecastAvailable(sample_forecast(
                now,
                7 * 24 * 60 * 60,
                None,
                None,
            ))),
            true,
            now,
            Language::English,
        );
        assert_eq!(
            long_term.line(),
            Some("Exhaustion is estimated to be at least 7 days away")
        );
    }

    #[test]
    fn forecast_view_shows_collecting_reset_risk_and_remaining_states() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let collecting = forecast_view(None, true, now, Language::Korean);
        assert_eq!(collecting.line(), Some("예측 데이터 수집 중 · 0/3"));

        let risk = forecast_view(
            Some(ForecastResult::ForecastAvailable(sample_forecast(
                now,
                2 * 60 * 60,
                Some(true),
                Some(0.0),
            ))),
            true,
            now,
            Language::English,
        );
        assert!(risk
            .line()
            .is_some_and(|line| line.contains("Likely exhausted before reset")));

        let remaining = forecast_view(
            Some(ForecastResult::ForecastAvailable(sample_forecast(
                now,
                2 * 24 * 60 * 60,
                Some(false),
                Some(21.4),
            ))),
            true,
            now,
            Language::English,
        );
        assert!(remaining
            .line()
            .is_some_and(|line| line.contains("About 21% remaining at reset")));

        assert!(matches!(
            forecast_view(Some(ForecastResult::Stale), true, now, Language::English),
            ForecastView::Stale { .. }
        ));
        assert_eq!(
            forecast_view(Some(ForecastResult::Invalid), true, now, Language::English).line(),
            Some("Forecast data is unavailable")
        );
        assert_eq!(
            forecast_view(
                Some(ForecastResult::AlreadyExhausted),
                true,
                now,
                Language::English
            )
            .line(),
            Some("Limit exhausted")
        );
    }

    #[test]
    fn forecast_tooltip_includes_only_secondary_window() {
        let primary = UsageRowView {
            label: "5h".to_owned(),
            used_percent: 50.0,
            display_percent: 50.0,
            percent_text: "50%".to_owned(),
            reset_text: "tomorrow".to_owned(),
            reset_countdown: None,
            level: UsageLevel::Normal,
            forecast: ForecastView::ForecastAvailable {
                line: "primary estimate".to_owned(),
            },
        };
        let secondary = UsageRowView {
            forecast: ForecastView::Collecting {
                line: "secondary collecting".to_owned(),
            },
            ..primary.clone()
        };
        let tooltip = append_forecast_tooltip(
            "Codex usage\nStatus: Polling",
            Some(&primary),
            Some(&secondary),
            Language::English,
        );
        assert_eq!(
            tooltip,
            "Codex usage\nStatus: Polling\n\nSecondary window: secondary collecting"
        );
    }

    #[test]
    fn forecast_duration_uses_localized_plural_units() {
        assert_eq!(
            forecast_duration_text(Duration::from_secs(60), Language::Korean).as_deref(),
            Some("1분")
        );
        assert_eq!(
            forecast_duration_text(Duration::from_secs(60), Language::Japanese).as_deref(),
            Some("1分")
        );
        for &language in Language::ALL {
            let singular = forecast_duration_text(Duration::from_secs(60), language).unwrap();
            let plural = forecast_duration_text(Duration::from_secs(2 * 60), language).unwrap();
            assert!(singular.contains('1'), "{language:?}: {singular}");
            assert!(plural.contains('2'), "{language:?}: {plural}");
        }
    }
}
