use std::{
    sync::{mpsc, Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime},
};

use crate::{codex::UsageProvider, CodexUsage, UsageError};

/// Represents the request type to initiate polling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollTrigger {
    /// Represents an automatic request according to a defined periodic schedule.
    Automatic,
    /// Represents a manual refresh request initiated by the user.
    Manual,
    /// Represents a visual change at the reset of the usage window.
    Reset(SystemTime),
    /// Represents a request that explicitly allows authentication refresh.
    ForcedAuth,
}

/// Represents a safe poll state copy that the UI can read.
#[derive(Clone, Debug, Default)]
pub struct PollSnapshot {
    /// Represents the last normal usage.
    pub usage: Option<CodexUsage>,
    /// Represents the last successful timestamp.
    pub last_success_at: Option<SystemTime>,
    /// Represents a stable classification of the last error.
    pub last_error: Option<UsageError>,
    /// Indicates whether the displayed usage is stale.
    pub is_stale: bool,
    /// Indicates whether the current request is in progress.
    pub is_fetching: bool,
}

/// Represents a state machine that calculates polling rules without locks or I/O.
#[derive(Clone, Debug)]
pub struct PollState {
    interval: Duration,
    next_poll_at: SystemTime,
    last_manual_at: Option<SystemTime>,
    last_success_at: Option<SystemTime>,
    last_good: Option<CodexUsage>,
    last_error: Option<UsageError>,
    failure_count: usize,
    in_flight: bool,
    pending_resets: Vec<SystemTime>,
    handled_resets: Vec<SystemTime>,
}

impl PollState {
    /// Creates a valid state machine with minute-based intervals.
    ///
    /// `refresh_interval_minutes` must be one of 1, 5, 10, 15, or 30, and `now` is used as the
    /// initial timestamp for the first automatic request. Other values result in an error.
    pub fn new(refresh_interval_minutes: u32, now: SystemTime) -> Result<Self, &'static str> {
        if !matches!(refresh_interval_minutes, 1 | 5 | 10 | 15 | 30) {
            return Err("invalid refresh interval");
        }
        Ok(Self {
            interval: Duration::from_secs(u64::from(refresh_interval_minutes) * 60),
            next_poll_at: now,
            last_manual_at: None,
            last_success_at: None,
            last_good: None,
            last_error: None,
            failure_count: 0,
            in_flight: false,
            pending_resets: Vec::new(),
            handled_resets: Vec::new(),
        })
    }

    /// Returns whether a forced authentication refresh should be initiated if a request can be
    /// started.
    ///
    /// If `trigger` and `now` result in duplicate execution or a manual request within 10 seconds,
    /// `None` is returned. `Some(true)` indicates that the caller must allow authentication refresh
    /// independently of the auto policy.
    pub fn begin(&mut self, trigger: PollTrigger, now: SystemTime) -> Option<bool> {
        if self.in_flight {
            return None;
        }
        let should_start = match trigger {
            PollTrigger::Automatic => {
                let due = now >= self.next_poll_at;
                if due {
                    self.mark_due_resets_handled(now);
                }
                due
            }
            PollTrigger::Manual => {
                let permitted = self.last_manual_at.is_none_or(|previous| {
                    elapsed_at_least(now, previous, Duration::from_secs(10))
                });
                if permitted {
                    self.last_manual_at = Some(now);
                }
                permitted
            }
            PollTrigger::ForcedAuth => true,
            PollTrigger::Reset(reset_at) => {
                self.register_reset(reset_at, now);
                false
            }
        };
        if !should_start {
            return None;
        }
        self.in_flight = true;
        Some(matches!(trigger, PollTrigger::ForcedAuth))
    }

    /// Reflects the completion result and calculates the next automatic request timestamp.
    ///
    /// Updates the last normal usage and successful timestamp only with the successful `result` .
    /// If there is a failure, the last normal value is preserved, and a 1/2/4/8/15-minute backoff
    /// is applied. On authentication expiration or logout errors, only the email is immediately
    /// cleared.
    pub fn finish(&mut self, result: Result<CodexUsage, UsageError>, now: SystemTime) {
        self.in_flight = false;
        match result {
            Ok(usage) => {
                let reported_resets = [
                    usage.primary.as_ref().and_then(|window| window.resets_at),
                    usage.secondary.as_ref().and_then(|window| window.resets_at),
                ];
                self.last_success_at = Some(now);
                self.last_good = Some(usage);
                self.failure_count = 0;
                self.last_error = None;
                self.next_poll_at = now + self.interval;
                self.pending_resets.clear();
                for reset_at in reported_resets.into_iter().flatten() {
                    self.register_reset(reset_at, now);
                }
            }
            Err(error) => {
                if matches!(
                    error,
                    UsageError::NotLoggedIn | UsageError::AuthenticationExpired
                ) {
                    self.clear_account_email();
                }
                self.failure_count = self.failure_count.saturating_add(1);
                self.last_error = Some(error);
                let minutes = [1_u64, 2, 4, 8, 15][self.failure_count.saturating_sub(1).min(4)];
                self.next_poll_at = now + Duration::from_secs(minutes * 60);
                self.schedule_pending_reset(now);
            }
        }
    }

    /// Clears only the previous email account and preserves the last normal usage when an account
    /// operation starts or an authentication expiration occurs.
    pub(crate) fn clear_account_email(&mut self) {
        if let Some(usage) = self.last_good.as_mut() {
            usage.account_email = None;
        }
    }

    fn register_reset(&mut self, reset_at: SystemTime, now: SystemTime) {
        if self.handled_resets.contains(&reset_at) || self.pending_resets.contains(&reset_at) {
            return;
        }
        self.pending_resets.push(reset_at);
        self.schedule_pending_reset(now);
    }

    fn schedule_pending_reset(&mut self, now: SystemTime) {
        let Some(earliest) = self.pending_resets.iter().copied().min() else {
            return;
        };
        let reset_due = if earliest <= now { now } else { earliest };
        if reset_due < self.next_poll_at {
            self.next_poll_at = reset_due;
        }
    }

    fn mark_due_resets_handled(&mut self, now: SystemTime) {
        let mut still_pending = Vec::with_capacity(self.pending_resets.len());
        for reset_at in self.pending_resets.drain(..) {
            if reset_at <= now {
                if !self.handled_resets.contains(&reset_at) {
                    self.handled_resets.push(reset_at);
                }
            } else {
                still_pending.push(reset_at);
            }
        }
        self.pending_resets = still_pending;
    }

    /// Returns the time of the next scheduled polling request.
    pub fn next_poll_at(&self) -> SystemTime {
        self.next_poll_at
    }

    /// Changes the refresh interval and recalculates the next scheduled polling time based on the
    /// new interval.
    ///
    /// If `refresh_interval_minutes` is not 1, 5, 10, 15, or 30, the state is not modified and an
    /// error is returned.
    pub fn set_refresh_interval(
        &mut self,
        refresh_interval_minutes: u32,
        now: SystemTime,
    ) -> Result<(), &'static str> {
        if !matches!(refresh_interval_minutes, 1 | 5 | 10 | 15 | 30) {
            return Err("invalid refresh interval");
        }
        self.interval = Duration::from_secs(u64::from(refresh_interval_minutes) * 60);
        self.next_poll_at = now + self.interval;
        self.schedule_pending_reset(now);
        Ok(())
    }

    /// Returns the current state as a snapshot, based on the current time.
    pub fn snapshot(&self, now: SystemTime) -> PollSnapshot {
        let stale_after = self
            .interval
            .saturating_mul(2)
            .max(Duration::from_secs(600));
        PollSnapshot {
            usage: self.last_good.clone(),
            last_success_at: self.last_success_at,
            last_error: self.last_error,
            is_stale: self
                .last_success_at
                .is_some_and(|at| elapsed_at_least(now, at, stale_after)),
            is_fetching: self.in_flight,
        }
    }
}

fn elapsed_at_least(now: SystemTime, previous: SystemTime, duration: Duration) -> bool {
    now.duration_since(previous)
        .is_ok_and(|elapsed| elapsed >= duration)
}

enum PollCommand {
    Trigger(PollTrigger),
    SetRefreshInterval(u32),
    SetAutoAuthRefresh(bool),
    Stop,
}

/// A polling service that calls the provider in a separate thread.
pub struct PollingService {
    sender: mpsc::Sender<PollCommand>,
    state: Arc<Mutex<PollState>>,
    worker: Option<JoinHandle<()>>,
}

impl PollingService {
    /// Starts the polling service with the provider and settings.
    ///
    /// The `provider` call is executed outside the state lock, and `auto_auth_refresh` is the
    /// automatic refresh authentication policy. If an invalid refresh interval is provided, the
    /// worker is not started and an error is returned.
    pub fn start(
        provider: Arc<dyn UsageProvider>,
        refresh_interval_minutes: u32,
        auto_auth_refresh: bool,
    ) -> Result<Self, &'static str> {
        let initial = SystemTime::now();
        let state = Arc::new(Mutex::new(PollState::new(
            refresh_interval_minutes,
            initial,
        )?));
        let worker_state = Arc::clone(&state);
        let (sender, receiver) = mpsc::channel();
        let worker =
            thread::spawn(move || worker_loop(provider, worker_state, auto_auth_refresh, receiver));
        Ok(Self {
            sender,
            state,
            worker: Some(worker),
        })
    }

    /// Requests a manual refresh.
    pub fn refresh(&self) {
        let _ = self.sender.send(PollCommand::Trigger(PollTrigger::Manual));
    }

    /// Requests a refresh with authentication support.
    pub fn refresh_with_auth(&self) {
        let _ = self
            .sender
            .send(PollCommand::Trigger(PollTrigger::ForcedAuth));
    }

    /// Sets the refresh interval and the new interval without blocking or waiting for the worker,
    /// returning a `Result` .
    pub fn set_refresh_interval(&self, minutes: u32) -> Result<(), &'static str> {
        if !matches!(minutes, 1 | 5 | 10 | 15 | 30) {
            return Err("invalid refresh interval");
        }
        self.sender
            .send(PollCommand::SetRefreshInterval(minutes))
            .map_err(|_| "polling worker stopped")
    }

    /// Sets the auto-authentication refresh policy without blocking or waiting for the worker,
    /// returning a `Result` .
    pub fn set_auto_auth_refresh(&self, enabled: bool) -> Result<(), &'static str> {
        self.sender
            .send(PollCommand::SetAutoAuthRefresh(enabled))
            .map_err(|_| "polling worker stopped")
    }

    /// Returns the latest poll state in a format readable by the UI.
    pub fn snapshot(&self) -> PollSnapshot {
        self.snapshot_at(SystemTime::now())
    }

    /// Calculates the latest polling state based on the specified current time.
    pub fn snapshot_at(&self, now: SystemTime) -> PollSnapshot {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .snapshot(now)
    }

    /// Stops the worker and cleans up resources.
    ///
    /// If a provider call is in progress, it can wait until the provider's limited call time
    /// expires.
    pub fn stop(mut self) {
        let _ = self.sender.send(PollCommand::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for PollingService {
    fn drop(&mut self) {
        let _ = self.sender.send(PollCommand::Stop);
        // The provider call has a self-limited time and child process cleanup. When the UI is
        // terminated, the worker is separated and immediately returned, and the worker handles the
        // waiting Stop after the completed call finishes.
        drop(self.worker.take());
    }
}

fn worker_loop(
    provider: Arc<dyn UsageProvider>,
    state: Arc<Mutex<PollState>>,
    mut auto_auth_refresh: bool,
    receiver: mpsc::Receiver<PollCommand>,
) {
    loop {
        let now = SystemTime::now();
        let timeout = state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .next_poll_at()
            .duration_since(now)
            .unwrap_or_default();
        let trigger = match receiver.recv_timeout(timeout) {
            Ok(PollCommand::Trigger(trigger)) => trigger,
            Ok(PollCommand::SetRefreshInterval(minutes)) => {
                let _ = state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .set_refresh_interval(minutes, SystemTime::now());
                continue;
            }
            Ok(PollCommand::SetAutoAuthRefresh(enabled)) => {
                auto_auth_refresh = enabled;
                continue;
            }
            Ok(PollCommand::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => PollTrigger::Automatic,
        };
        let now = SystemTime::now();
        let forced_auth = state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .begin(trigger, now);
        let Some(forced_auth) = forced_auth else {
            continue;
        };
        let allow_auth_refresh = auto_auth_refresh || forced_auth;
        let result = provider.fetch(allow_auth_refresh);
        let now = SystemTime::now();
        state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .finish(result, now);
    }
}
