use std::{
    collections::{HashMap, HashSet},
    sync::{mpsc, Arc, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime},
};

use crate::{
    codex::{LoginPageOpener, OperationCancellation, ProfileAccountProvider},
    CodexUsage, PollSnapshot, PollState, PollTrigger, ProfileExecutionContext, UsageError,
    UsageProfileId,
};

const MANUAL_REFRESH_COOLDOWN: Duration = Duration::from_secs(10);

/// This is the target for receiving asynchronous samples of a successfully completed profile query.
///
/// Calls are made without holding the profile polling state lock, and the `usage` contains only the
/// successful provider response. Implementations should not block the caller and should isolate
/// themselves to prevent sample storage or storage failure from affecting the polling result or the
/// last normal display.
pub trait UsageSampleSink: Send + Sync {
    /// Requests that the successful usage response be recorded with the observed view.
    fn record_success(&self, id: UsageProfileId, usage: &CodexUsage, observed_at: SystemTime);
}

struct DiscardingSampleSink;

impl UsageSampleSink for DiscardingSampleSink {
    fn record_success(&self, _id: UsageProfileId, _usage: &CodexUsage, _observed_at: SystemTime) {}
}

/// This is an event indicating that a profile account task has been completed by a serial worker.
///
/// Login and logout results contain only safely classified errors. A profile stop event occurs
/// after the task in that profile has been returned and excluded from the automatic schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfilePollEvent {
    /// The browser login for the specified profile has completed.
    LoginFinished {
        /// This is the stable identifier for the target profile.
        id: UsageProfileId,
        /// This is the result of login completion or safe failure classification.
        result: Result<bool, UsageError>,
    },
    /// The logout for the specified profile has completed.
    LogoutFinished {
        /// A stable identifier for the target profile.
        id: UsageProfileId,
        /// Indicates success or safe failure classification.
        result: Result<(), UsageError>,
    },
    /// The profile can be removed from the automatic polling target to proceed with storage
    /// deletion.
    ProfileQuiesced(UsageProfileId),
}

enum ProfilePollCommand {
    Select(UsageProfileId),
    RefreshSelected(PollTrigger),
    Add(ProfileExecutionContext),
    Quiesce(UsageProfileId),
    Resume(UsageProfileId),
    Remove(UsageProfileId),
    Login(UsageProfileId, LoginPageOpener),
    Logout(UsageProfileId),
    SetRefreshInterval(u32),
    SetAutoAuthRefresh(bool),
    Stop,
}

struct SharedProfileState {
    contexts: Vec<ProfileExecutionContext>,
    states: HashMap<UsageProfileId, PollState>,
    quiesced: HashSet<UsageProfileId>,
    selected: UsageProfileId,
    events: Vec<ProfilePollEvent>,
}

struct WorkerLifecycle {
    stopping: bool,
    current: OperationCancellation,
}

/// Serial polling worker serializes the polling and account operations of multiple usage profiles.
///
/// The command method does not wait for external I/O and only forwards requests to the worker
/// channel. State polling uses a short memory lock and does not block even during the actual
/// provider call. All profiles maintain an independent `PollState` , but the 10-second limit for
/// manual refresh is shared across the entire service.
pub struct ProfilePollingService {
    sender: mpsc::Sender<ProfilePollCommand>,
    shared: Arc<Mutex<SharedProfileState>>,
    lifecycle: Arc<Mutex<WorkerLifecycle>>,
    worker: Option<JoinHandle<()>>,
}

impl ProfilePollingService {
    /// Starts a serial polling worker with an initial profile list and selection state.
    ///
    /// The order of `contexts` is used as a stable priority for profiles with the same timestamp,
    /// and `selected` is always prioritized when the same timestamp exists. Refresh intervals are
    /// limited to 1, 5, 10, 15, and 30 minutes. An empty list, duplicate identifiers, or selections
    /// not found in the list result in the creation of no worker and a return of an error.
    pub fn start(
        provider: Arc<dyn ProfileAccountProvider>,
        contexts: Vec<ProfileExecutionContext>,
        selected: UsageProfileId,
        refresh_interval_minutes: u32,
        auto_auth_refresh: bool,
    ) -> Result<Self, &'static str> {
        Self::start_with_sample_sink(
            provider,
            Arc::new(DiscardingSampleSink),
            contexts,
            selected,
            refresh_interval_minutes,
            auto_auth_refresh,
        )
    }

    /// Starts a serial polling worker that forwards the successful sample retrieval to the sink.
    ///
    /// The `sink` receives only successful provider results outside the profile state lock. The
    /// remaining profile validation and scheduling constraints are the same as
    /// [`Self::start`].
    pub fn start_with_sample_sink(
        provider: Arc<dyn ProfileAccountProvider>,
        sample_sink: Arc<dyn UsageSampleSink>,
        contexts: Vec<ProfileExecutionContext>,
        selected: UsageProfileId,
        refresh_interval_minutes: u32,
        auto_auth_refresh: bool,
    ) -> Result<Self, &'static str> {
        if contexts.is_empty() {
            return Err("at least one profile is required");
        }

        let initial = SystemTime::now();
        let mut states = HashMap::with_capacity(contexts.len());
        for context in &contexts {
            if states
                .insert(
                    context.id(),
                    PollState::new(refresh_interval_minutes, initial)?,
                )
                .is_some()
            {
                return Err("duplicate profile id");
            }
        }
        if !states.contains_key(&selected) {
            return Err("selected profile is missing");
        }

        let shared = Arc::new(Mutex::new(SharedProfileState {
            contexts,
            states,
            quiesced: HashSet::new(),
            selected,
            events: Vec::new(),
        }));
        let lifecycle = Arc::new(Mutex::new(WorkerLifecycle {
            stopping: false,
            current: OperationCancellation::default(),
        }));
        let (sender, receiver) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let worker_lifecycle = Arc::clone(&lifecycle);
        let worker = thread::spawn(move || {
            worker_loop(
                provider,
                sample_sink,
                worker_shared,
                worker_lifecycle,
                refresh_interval_minutes,
                auto_auth_refresh,
                receiver,
            )
        });

        Ok(Self {
            sender,
            shared,
            lifecycle,
            worker: Some(worker),
        })
    }

    /// Selects the currently selected profile and forwards the retrieval trigger to the worker.
    pub fn select(&self, id: UsageProfileId) -> Result<(), &'static str> {
        self.send(ProfilePollCommand::Select(id))
    }

    /// Forwards the retrieval trigger for the currently selected profile to the worker.
    ///
    /// The manual trigger applies the 10-second limit across the entire service before reaching the
    /// `PollState` for the profile-specific. This method does not wait for retrieval results.
    pub fn refresh_selected(&self, trigger: PollTrigger) -> Result<(), &'static str> {
        self.send(ProfilePollCommand::RefreshSelected(trigger))
    }

    /// Adds a new execution context to the end of the stable profile order.
    ///
    /// When the worker processes a command, the new profile is immediately made the first automatic
    /// polling target. Duplicate identifiers are ignored to preserve the existing state.
    pub fn add(&self, context: ProfileExecutionContext) -> Result<(), &'static str> {
        self.send(ProfilePollCommand::Add(context))
    }

    /// Requests that a profile be excluded from the automatic polling schedule.
    ///
    /// If the same profile operation is in progress, the provider's return is waited for, and the
    /// state is quiesced, exporting `ProfilePollEvent::ProfileQuiesced` .
    pub fn quiesce(&self, id: UsageProfileId) -> Result<(), &'static str> {
        self.send(ProfilePollCommand::Quiesce(id))
    }

    /// Resumes a quiesced profile, restoring its original polling state.
    ///
    /// Removes only the quiesced indicator, leaving the `PollState` , last usage amount, error
    /// backoff, and next scheduled time for `id` unchanged. A safe no-op is performed for
    /// non-existent or non-quiesced profiles.
    pub fn resume(&self, id: UsageProfileId) -> Result<(), &'static str> {
        self.send(ProfilePollCommand::Resume(id))
    }

    /// Removes the execution context and polling state of the quiesced profile from the worker.
    pub fn remove(&self, id: UsageProfileId) -> Result<(), &'static str> {
        self.send(ProfilePollCommand::Remove(id))
    }

    /// Books the browser login for the specified profile into the serial worker.
    ///
    /// The `open` callback is used to open the validated login URL by the provider, and the result
    /// is logged to the event queue. The calling thread does not wait for login completion.
    pub fn login(&self, id: UsageProfileId, open: LoginPageOpener) -> Result<(), &'static str> {
        self.send(ProfilePollCommand::Login(id, open))
    }

    /// Books the logout for the specified profile into the serial worker and immediately returns.
    pub fn logout(&self, id: UsageProfileId) -> Result<(), &'static str> {
        self.send(ProfilePollCommand::Logout(id))
    }

    /// Requests that the refresh interval for all active profiles be changed.
    ///
    /// The value must be 1, 5, 10, 15, or 30 minutes; otherwise, a command is not sent and an error
    /// is returned.
    pub fn set_refresh_interval(&self, minutes: u32) -> Result<(), &'static str> {
        if !matches!(minutes, 1 | 5 | 10 | 15 | 30) {
            return Err("invalid refresh interval");
        }
        self.send(ProfilePollCommand::SetRefreshInterval(minutes))
    }

    /// When auto-refresh is enabled, the worker forwards the authorization refresh and immediately
    /// returns.
    pub fn set_auto_auth_refresh(&self, enabled: bool) -> Result<(), &'static str> {
        self.send(ProfilePollCommand::SetAutoAuthRefresh(enabled))
    }

    /// This function creates a snapshot of the current polling state of the specified profile based
    /// on the current timestamp.
    ///
    /// If the profile does not exist or has already been deleted, `None` is returned. Short state
    /// locks are used during provider I/O.
    pub fn snapshot(&self, id: UsageProfileId) -> Option<PollSnapshot> {
        self.snapshot_at(id, SystemTime::now())
    }

    /// This function creates a snapshot of the current polling state of the specified profile based
    /// on the given timestamp.
    pub fn snapshot_at(&self, id: UsageProfileId, now: SystemTime) -> Option<PollSnapshot> {
        lock(&self.shared)
            .states
            .get(&id)
            .map(|state| state.snapshot(now))
    }

    /// This function creates a snapshot of the current polling state of the currently selected
    /// profile based on the current timestamp.
    pub fn selected_snapshot(&self) -> Option<PollSnapshot> {
        self.selected_snapshot_at(SystemTime::now())
    }

    /// This function creates a snapshot of the current polling state of the currently selected
    /// profile based on the given timestamp.
    pub fn selected_snapshot_at(&self, now: SystemTime) -> Option<PollSnapshot> {
        let shared = lock(&self.shared);
        shared
            .states
            .get(&shared.selected)
            .map(|state| state.snapshot(now))
    }

    /// This function returns the identifier of the selected profile last applied by the worker.
    pub fn selected_id(&self) -> UsageProfileId {
        lock(&self.shared).selected
    }

    /// This function retrieves all completed account work events and clears the internal queue.
    pub fn take_events(&self) -> Vec<ProfilePollEvent> {
        std::mem::take(&mut lock(&self.shared).events)
    }

    /// This function stops the current provider operation and waits for the shutdown of the serial
    /// worker.
    ///
    /// The provider contract respects the timeout or cancellation handling, and the child process
    /// cleanup is owned by the provider. UI termination does not wait for the worker join, and when
    /// a canceled task is returned, the Stop waiting is handled to terminate itself.
    pub fn stop(mut self) {
        self.request_stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    fn send(&self, command: ProfilePollCommand) -> Result<(), &'static str> {
        self.sender
            .send(command)
            .map_err(|_| "profile polling worker stopped")
    }

    fn request_stop(&self) {
        let mut lifecycle = lock(&self.lifecycle);
        lifecycle.stopping = true;
        lifecycle.current.cancel();
        drop(lifecycle);
        let _ = self.sender.send(ProfilePollCommand::Stop);
    }
}

impl Drop for ProfilePollingService {
    fn drop(&mut self) {
        self.request_stop();
        // The provider task guarantees a self-defined timeout and child process cleanup upon
        // cancellation. UI shutdown does not wait for the worker join, and when a canceled task is
        // returned, the Stop waiting is handled to terminate itself.
        drop(self.worker.take());
    }
}

fn worker_loop(
    provider: Arc<dyn ProfileAccountProvider>,
    sample_sink: Arc<dyn UsageSampleSink>,
    shared: Arc<Mutex<SharedProfileState>>,
    lifecycle: Arc<Mutex<WorkerLifecycle>>,
    mut refresh_interval_minutes: u32,
    mut auto_auth_refresh: bool,
    receiver: mpsc::Receiver<ProfilePollCommand>,
) {
    let mut last_manual_at = None;
    loop {
        match receiver.try_recv() {
            Ok(command) => {
                if !handle_command(
                    command,
                    provider.as_ref(),
                    sample_sink.as_ref(),
                    &shared,
                    &lifecycle,
                    &mut refresh_interval_minutes,
                    &mut auto_auth_refresh,
                    &mut last_manual_at,
                ) {
                    break;
                }
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => {}
        }

        let Some((id, due_at)) = next_scheduled_profile(&shared) else {
            match receiver.recv() {
                Ok(command) => {
                    if !handle_command(
                        command,
                        provider.as_ref(),
                        sample_sink.as_ref(),
                        &shared,
                        &lifecycle,
                        &mut refresh_interval_minutes,
                        &mut auto_auth_refresh,
                        &mut last_manual_at,
                    ) {
                        break;
                    }
                }
                Err(_) => break,
            }
            continue;
        };

        let now = SystemTime::now();
        if due_at <= now {
            execute_fetch(
                id,
                PollTrigger::Automatic,
                provider.as_ref(),
                sample_sink.as_ref(),
                &shared,
                &lifecycle,
                auto_auth_refresh,
                &mut last_manual_at,
            );
            continue;
        }

        match receiver.recv_timeout(due_at.duration_since(now).unwrap_or_default()) {
            Ok(command) => {
                if !handle_command(
                    command,
                    provider.as_ref(),
                    sample_sink.as_ref(),
                    &shared,
                    &lifecycle,
                    &mut refresh_interval_minutes,
                    &mut auto_auth_refresh,
                    &mut last_manual_at,
                ) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_command(
    command: ProfilePollCommand,
    provider: &dyn ProfileAccountProvider,
    sample_sink: &dyn UsageSampleSink,
    shared: &Arc<Mutex<SharedProfileState>>,
    lifecycle: &Arc<Mutex<WorkerLifecycle>>,
    refresh_interval_minutes: &mut u32,
    auto_auth_refresh: &mut bool,
    last_manual_at: &mut Option<SystemTime>,
) -> bool {
    match command {
        ProfilePollCommand::Select(id) => {
            let mut state = lock(shared);
            if state.states.contains_key(&id) && !state.quiesced.contains(&id) {
                state.selected = id;
            }
        }
        ProfilePollCommand::RefreshSelected(trigger) => {
            let id = lock(shared).selected;
            execute_fetch(
                id,
                trigger,
                provider,
                sample_sink,
                shared,
                lifecycle,
                *auto_auth_refresh,
                last_manual_at,
            );
        }
        ProfilePollCommand::Add(context) => {
            let mut state = lock(shared);
            let inserted = match state.states.entry(context.id()) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    if let Ok(poll_state) =
                        PollState::new(*refresh_interval_minutes, SystemTime::now())
                    {
                        entry.insert(poll_state);
                        true
                    } else {
                        false
                    }
                }
                std::collections::hash_map::Entry::Occupied(_) => false,
            };
            if inserted {
                state.contexts.push(context);
            }
        }
        ProfilePollCommand::Quiesce(id) => {
            let mut state = lock(shared);
            if state.states.contains_key(&id) {
                state.quiesced.insert(id);
                state.events.push(ProfilePollEvent::ProfileQuiesced(id));
            }
        }
        ProfilePollCommand::Resume(id) => {
            lock(shared).quiesced.remove(&id);
        }
        ProfilePollCommand::Remove(id) => {
            let mut state = lock(shared);
            state.contexts.retain(|context| context.id() != id);
            state.states.remove(&id);
            state.quiesced.remove(&id);
            if state.selected == id {
                if let Some(next) = state
                    .contexts
                    .iter()
                    .map(ProfileExecutionContext::id)
                    .find(|candidate| !state.quiesced.contains(candidate))
                {
                    state.selected = next;
                }
            }
        }
        ProfilePollCommand::Login(id, open) => {
            if let Some(poll) = lock(shared).states.get_mut(&id) {
                poll.clear_account_email();
            }
            let result = match context_for_operation(shared, id) {
                Some(context) => match begin_operation(lifecycle) {
                    Some(cancellation) => provider.login_profile(&context, open, cancellation),
                    None => Err(UsageError::RequestFailed),
                },
                None => Err(UsageError::RequestFailed),
            };
            lock(shared)
                .events
                .push(ProfilePollEvent::LoginFinished { id, result });
        }
        ProfilePollCommand::Logout(id) => {
            if let Some(poll) = lock(shared).states.get_mut(&id) {
                poll.clear_account_email();
            }
            let result = match context_for_operation(shared, id) {
                Some(context) => match begin_operation(lifecycle) {
                    Some(cancellation) => provider.logout_profile(&context, cancellation),
                    None => Err(UsageError::RequestFailed),
                },
                None => Err(UsageError::RequestFailed),
            };
            lock(shared)
                .events
                .push(ProfilePollEvent::LogoutFinished { id, result });
        }
        ProfilePollCommand::SetRefreshInterval(minutes) => {
            let now = SystemTime::now();
            let mut state = lock(shared);
            for poll_state in state.states.values_mut() {
                let _ = poll_state.set_refresh_interval(minutes, now);
            }
            *refresh_interval_minutes = minutes;
        }
        ProfilePollCommand::SetAutoAuthRefresh(enabled) => *auto_auth_refresh = enabled,
        ProfilePollCommand::Stop => return false,
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn execute_fetch(
    id: UsageProfileId,
    trigger: PollTrigger,
    provider: &dyn ProfileAccountProvider,
    sample_sink: &dyn UsageSampleSink,
    shared: &Arc<Mutex<SharedProfileState>>,
    lifecycle: &Arc<Mutex<WorkerLifecycle>>,
    auto_auth_refresh: bool,
    last_manual_at: &mut Option<SystemTime>,
) {
    let now = SystemTime::now();
    let operation = {
        let mut state = lock(shared);
        if state.quiesced.contains(&id) {
            return;
        }
        let Some(context) = state
            .contexts
            .iter()
            .find(|context| context.id() == id)
            .cloned()
        else {
            return;
        };
        if matches!(trigger, PollTrigger::Manual) {
            if last_manual_at
                .is_some_and(|previous| !elapsed_at_least(now, previous, MANUAL_REFRESH_COOLDOWN))
            {
                return;
            }
            *last_manual_at = Some(now);
        }
        let Some(forced_auth) = state
            .states
            .get_mut(&id)
            .and_then(|poll| poll.begin(trigger, now))
        else {
            return;
        };
        (context, forced_auth)
    };

    let Some(cancellation) = begin_operation(lifecycle) else {
        return;
    };
    let result =
        provider.fetch_profile(&operation.0, auto_auth_refresh || operation.1, cancellation);
    let completed_at = SystemTime::now();
    if let Ok(usage) = &result {
        sample_sink.record_success(id, usage, completed_at);
    }
    if let Some(poll_state) = lock(shared).states.get_mut(&id) {
        poll_state.finish(result, completed_at);
    }
}

fn context_for_operation(
    shared: &Arc<Mutex<SharedProfileState>>,
    id: UsageProfileId,
) -> Option<ProfileExecutionContext> {
    let state = lock(shared);
    if state.quiesced.contains(&id) {
        return None;
    }
    state
        .contexts
        .iter()
        .find(|context| context.id() == id)
        .cloned()
}

fn begin_operation(lifecycle: &Arc<Mutex<WorkerLifecycle>>) -> Option<OperationCancellation> {
    let mut lifecycle = lock(lifecycle);
    if lifecycle.stopping {
        return None;
    }
    let cancellation = OperationCancellation::default();
    lifecycle.current = cancellation.clone();
    Some(cancellation)
}

fn next_scheduled_profile(
    shared: &Arc<Mutex<SharedProfileState>>,
) -> Option<(UsageProfileId, SystemTime)> {
    let state = lock(shared);
    state
        .contexts
        .iter()
        .enumerate()
        .filter_map(|(index, context)| {
            let id = context.id();
            if state.quiesced.contains(&id) {
                return None;
            }
            state.states.get(&id).map(|poll_state| {
                (
                    id,
                    poll_state.next_poll_at(),
                    usize::from(id != state.selected),
                    index,
                )
            })
        })
        .min_by_key(|(_, due_at, selected_priority, index)| (*due_at, *selected_priority, *index))
        .map(|(id, due_at, _, _)| (id, due_at))
}

fn elapsed_at_least(now: SystemTime, previous: SystemTime, duration: Duration) -> bool {
    now.duration_since(previous)
        .is_ok_and(|elapsed| elapsed >= duration)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}
