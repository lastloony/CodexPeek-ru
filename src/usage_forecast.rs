use std::{
    collections::{HashMap, VecDeque},
    sync::{mpsc, Arc, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime},
};

use crate::{
    CodexUsage, ConsumptionPaceAssessment, DailyUsage, ForecastAnalysis, ForecastEngine,
    ForecastPolicy, ForecastResult, SafeDiagnostic, UsageHistory, UsageHistoryOperation,
    UsageHistoryStore, UsageProfileId, UsageSample, UsageSampleSink, WindowKind,
};

const COMMAND_CAPACITY: usize = 64;
const SAVE_DEBOUNCE: Duration = Duration::from_secs(10);
const CONTROL_WAKE_INTERVAL: Duration = Duration::from_millis(50);

/// A service that stores successful lookup samples asynchronously and caches usage forecasts per
/// window.
///
/// Lookup and UI queries do not perform file I/O. History reading and writing are performed in a
/// dedicated worker, and failures to save do not affect polling or the last normal appearance if
/// they are retained until the next dirty save attempt. To ensure completion and worker join when
/// stopping, you must always call `Self::stop` , and `Drop` should only pass through termination
/// requests, not prevent UI termination.
pub struct UsageForecastService {
    samples: mpsc::SyncSender<ForecastSample>,
    controls: mpsc::Sender<ForecastControl>,
    lifecycle_lock: Mutex<()>,
    shared: Arc<Mutex<ForecastShared>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

struct ForecastShared {
    enabled: bool,
    policy: ForecastPolicy,
    active: HashMap<UsageProfileId, u64>,
    generations: HashMap<UsageProfileId, u64>,
    cache: HashMap<(UsageProfileId, WindowKind), CachedAnalysis>,
    diagnostics: Vec<SafeDiagnostic>,
}

#[derive(Clone)]
struct CachedAnalysis {
    observed_at: SystemTime,
    analysis: ForecastAnalysis,
    daily_usage: Vec<DailyUsage>,
}

struct ForecastSample {
    profile_id: UsageProfileId,
    generation: u64,
    usage: CodexUsage,
    observed_at: SystemTime,
}

enum ForecastControl {
    Add {
        active: HashMap<UsageProfileId, u64>,
    },
    Remove {
        profile_id: UsageProfileId,
        active: HashMap<UsageProfileId, u64>,
    },
    Clear {
        active: HashMap<UsageProfileId, u64>,
    },
    SetEnabled {
        active: HashMap<UsageProfileId, u64>,
    },
    Stop,
}

/// Uses `UsageForecastService` as a polling success sample sink.
impl UsageSampleSink for UsageForecastService {
    fn record_success(&self, id: UsageProfileId, usage: &CodexUsage, observed_at: SystemTime) {
        let generation = {
            let shared = lock(&self.shared);
            shared
                .enabled
                .then(|| shared.active.get(&id).copied())
                .flatten()
        };
        if let Some(generation) = generation {
            let mut usage = usage.clone();
            usage.account_email = None;
            let _ = self.samples.try_send(ForecastSample {
                profile_id: id,
                generation,
                usage,
                observed_at,
            });
        }
    }
}

impl UsageForecastService {
    /// Starts the usage forecast worker with the specified repository and active profile.
    ///
    /// Reads existing history when the worker starts. Failure to load history is logged as a safe
    /// diagnostic and continues with an empty history. The `policy` is used for cache freshness and
    /// pure forecast calculations.
    pub fn start(
        store: UsageHistoryStore,
        active_profiles: impl IntoIterator<Item = UsageProfileId>,
        policy: ForecastPolicy,
    ) -> Self {
        let active = active_profiles
            .into_iter()
            .map(|id| (id, 0_u64))
            .collect::<HashMap<_, _>>();
        let shared = Arc::new(Mutex::new(ForecastShared {
            enabled: true,
            policy,
            generations: active.clone(),
            active,
            cache: HashMap::new(),
            diagnostics: Vec::new(),
        }));
        let (samples, sample_receiver) = mpsc::sync_channel(COMMAND_CAPACITY);
        let (controls, control_receiver) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let worker = thread::spawn(move || {
            worker_loop(
                store,
                policy,
                worker_shared,
                sample_receiver,
                control_receiver,
            )
        });
        Self {
            samples,
            controls,
            lifecycle_lock: Mutex::new(()),
            shared,
            worker: Mutex::new(Some(worker)),
        }
    }

    /// Registers a new profile as an history collection and forecast target.
    pub fn add_profile(&self, profile_id: UsageProfileId) {
        let _lifecycle = lock(&self.lifecycle_lock);
        let active = {
            let mut shared = lock(&self.shared);
            let generation = *shared.generations.entry(profile_id).or_insert(0);
            shared.active.insert(profile_id, generation);
            shared.active.clone()
        };
        let _ = self.controls.send(ForecastControl::Add { active });
    }

    /// Removes the sample and cache associated with the specified profile and invalidates
    /// late-arriving samples.
    pub fn remove_profile(&self, profile_id: UsageProfileId) {
        let _lifecycle = lock(&self.lifecycle_lock);
        let active = {
            let mut shared = lock(&self.shared);
            let _generation = *shared
                .generations
                .entry(profile_id)
                .and_modify(|generation| *generation = generation.saturating_add(1))
                .or_insert(1);
            shared.active.remove(&profile_id);
            shared.cache.retain(|(id, _), _| *id != profile_id);
            shared.active.clone()
        };
        let _ = self
            .controls
            .send(ForecastControl::Remove { profile_id, active });
    }

    /// Removes all samples and cache, and invalidates samples already present in the queue.
    pub fn clear_all(&self) {
        let _lifecycle = lock(&self.lifecycle_lock);
        let active = {
            let mut shared = lock(&self.shared);
            for generation in shared.active.values_mut() {
                *generation = generation.saturating_add(1);
            }
            for (profile_id, generation) in shared.active.clone() {
                shared.generations.insert(profile_id, generation);
            }
            shared.cache.clear();
            shared.active.clone()
        };
        let _ = self.controls.send(ForecastControl::Clear { active });
    }

    /// Enables or disables the prediction collection and display together.
    ///
    /// When disabled, immediately clears the existing cache and does not reuse stale samples until
    /// the new successful sample arrives; it does not use the old cache.
    pub fn set_enabled(&self, enabled: bool) {
        let _lifecycle = lock(&self.lifecycle_lock);
        let active = {
            let mut shared = lock(&self.shared);
            if shared.enabled == enabled {
                return;
            }
            shared.enabled = enabled;
            for generation in shared.active.values_mut() {
                *generation = generation.saturating_add(1);
            }
            for (profile_id, generation) in shared.active.clone() {
                shared.generations.insert(profile_id, generation);
            }
            shared.cache.clear();
            shared.active.clone()
        };
        let _ = self.controls.send(ForecastControl::SetEnabled { active });
    }

    /// Copies the fresh profile and window prediction from the specified timestamp.
    ///
    /// The cache read does not perform file I/O. If the freshness limit of the policy is exceeded
    /// by the last successful observation, it returns `ForecastResult::Stale` instead of the old
    /// calculation result.
    pub fn forecast_at(
        &self,
        profile_id: UsageProfileId,
        window_kind: WindowKind,
        now: SystemTime,
    ) -> Option<ForecastResult> {
        let shared = lock(&self.shared);
        if !shared.enabled || !shared.active.contains_key(&profile_id) {
            return None;
        }
        shared.cache.get(&(profile_id, window_kind)).map(|cached| {
            if now
                .duration_since(cached.observed_at)
                .map_or(true, |age| age > shared.policy.stale_after())
            {
                ForecastResult::Stale
            } else {
                cached.analysis.forecast.clone()
            }
        })
    }

    /// Copies the recent consumption rate assessment of the specified usage window.
    ///
    /// If `profile_id` and `window_kind` are not present in the active cache, it returns `None` .
    /// If the cache is stale according to `now` , it returns `Unavailable` to indicate that the old
    /// measurement values are not represented by a faded color. It does not perform file I/O.
    pub fn pace_at(
        &self,
        profile_id: UsageProfileId,
        window_kind: WindowKind,
        now: SystemTime,
    ) -> Option<ConsumptionPaceAssessment> {
        let shared = lock(&self.shared);
        if !shared.enabled || !shared.active.contains_key(&profile_id) {
            return None;
        }
        shared.cache.get(&(profile_id, window_kind)).map(|cached| {
            if now
                .duration_since(cached.observed_at)
                .map_or(true, |age| age > shared.policy.stale_after())
            {
                ConsumptionPaceAssessment::Unavailable
            } else {
                cached.analysis.pace.clone()
            }
        })
    }

    /// Returns the cached recent daily increase for the specified profile and usage window.
    ///
    /// Does not read the file directly; it uses only the cache updated by the last successful
    /// observation. It returns `None` if the service is disabled or if there are no successful
    /// observations for the given window.
    pub fn daily_usage_at(
        &self,
        profile_id: UsageProfileId,
        window_kind: WindowKind,
    ) -> Option<Vec<DailyUsage>> {
        let shared = lock(&self.shared);
        if !shared.enabled || !shared.active.contains_key(&profile_id) {
            return None;
        }
        shared
            .cache
            .get(&(profile_id, window_kind))
            .map(|cached| cached.daily_usage.clone())
    }

    /// Retrieves anonymous diagnostic records originating from the worker.
    pub fn take_diagnostics(&self) -> Vec<SafeDiagnostic> {
        std::mem::take(&mut lock(&self.shared).diagnostics)
    }

    /// Completes pending saves and waits for worker shutdown.
    pub fn stop(&self) {
        let _lifecycle = lock(&self.lifecycle_lock);
        let _ = self.controls.send(ForecastControl::Stop);
        drop(_lifecycle);
        if let Some(worker) = lock(&self.worker).take() {
            let _ = worker.join();
        }
    }
}

impl Drop for UsageForecastService {
    fn drop(&mut self) {
        let _lifecycle = lock(&self.lifecycle_lock);
        let _ = self.controls.send(ForecastControl::Stop);
        drop(lock(&self.worker).take());
    }
}

fn worker_loop(
    store: UsageHistoryStore,
    policy: ForecastPolicy,
    shared: Arc<Mutex<ForecastShared>>,
    sample_receiver: mpsc::Receiver<ForecastSample>,
    control_receiver: mpsc::Receiver<ForecastControl>,
) {
    let now = SystemTime::now();
    let mut history = match store.load(now) {
        Ok(history) => history,
        Err(_) => {
            diagnostic(&shared, UsageHistoryOperation::Load);
            UsageHistory::default()
        }
    };
    let mut active = lock(&shared).active.clone();
    let mut pending = VecDeque::with_capacity(COMMAND_CAPACITY);
    let mut dirty = false;
    let mut save_due: Option<SystemTime> = None;

    loop {
        let mut stop = false;
        while let Ok(control) = control_receiver.try_recv() {
            match control {
                ForecastControl::Add {
                    active: next_active,
                } => active = next_active,
                ForecastControl::Remove {
                    profile_id,
                    active: next_active,
                } => {
                    active = next_active;
                    history.remove_profile(profile_id);
                    dirty = true;
                    save_due = Some(SystemTime::now());
                    remove_cache(&shared, profile_id);
                }
                ForecastControl::Clear {
                    active: next_active,
                } => {
                    active = next_active;
                    history.clear();
                    dirty = true;
                    save_due = Some(SystemTime::now());
                    lock(&shared).cache.clear();
                }
                ForecastControl::SetEnabled {
                    active: next_active,
                } => active = next_active,
                ForecastControl::Stop => stop = true,
            }
        }
        drain_pending_samples(
            &mut pending,
            &active,
            &mut history,
            &mut dirty,
            &mut save_due,
            policy,
            &shared,
        );
        if stop {
            while let Ok(sample) = sample_receiver.try_recv() {
                defer_or_process_sample(
                    sample,
                    &active,
                    &mut pending,
                    &mut history,
                    &mut dirty,
                    &mut save_due,
                    policy,
                    &shared,
                );
            }
            drain_pending_samples(
                &mut pending,
                &active,
                &mut history,
                &mut dirty,
                &mut save_due,
                policy,
                &shared,
            );
            save_on_shutdown(&store, &history, dirty, &shared);
            break;
        }

        let timeout = save_due
            .and_then(|due| due.duration_since(SystemTime::now()).ok())
            .unwrap_or(CONTROL_WAKE_INTERVAL)
            .min(CONTROL_WAKE_INTERVAL);
        match sample_receiver.recv_timeout(timeout) {
            Ok(sample) => defer_or_process_sample(
                sample,
                &active,
                &mut pending,
                &mut history,
                &mut dirty,
                &mut save_due,
                policy,
                &shared,
            ),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if dirty && save_due.is_some_and(|due| due <= SystemTime::now()) {
                    if store.save(&history, SystemTime::now()).is_ok() {
                        dirty = false;
                        save_due = None;
                    } else {
                        diagnostic(&shared, UsageHistoryOperation::Save);
                        save_due = SystemTime::now().checked_add(SAVE_DEBOUNCE);
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                save_on_shutdown(&store, &history, dirty, &shared);
                break;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn defer_or_process_sample(
    sample: ForecastSample,
    active: &HashMap<UsageProfileId, u64>,
    pending: &mut VecDeque<ForecastSample>,
    history: &mut UsageHistory,
    dirty: &mut bool,
    save_due: &mut Option<SystemTime>,
    policy: ForecastPolicy,
    shared: &Arc<Mutex<ForecastShared>>,
) {
    if !sample_is_current(shared, sample.profile_id, sample.generation) {
        return;
    }
    if active.get(&sample.profile_id) != Some(&sample.generation) {
        if pending.len() < COMMAND_CAPACITY {
            pending.push_back(sample);
        }
        return;
    }
    process_current_sample(sample, history, dirty, save_due, policy, shared);
}

#[allow(clippy::too_many_arguments)]
fn drain_pending_samples(
    pending: &mut VecDeque<ForecastSample>,
    active: &HashMap<UsageProfileId, u64>,
    history: &mut UsageHistory,
    dirty: &mut bool,
    save_due: &mut Option<SystemTime>,
    policy: ForecastPolicy,
    shared: &Arc<Mutex<ForecastShared>>,
) {
    let mut deferred = VecDeque::with_capacity(pending.len());
    while let Some(sample) = pending.pop_front() {
        if !sample_is_current(shared, sample.profile_id, sample.generation) {
            continue;
        }
        if active.get(&sample.profile_id) == Some(&sample.generation) {
            process_current_sample(sample, history, dirty, save_due, policy, shared);
        } else {
            deferred.push_back(sample);
        }
    }
    *pending = deferred;
}

fn process_current_sample(
    sample: ForecastSample,
    history: &mut UsageHistory,
    dirty: &mut bool,
    save_due: &mut Option<SystemTime>,
    policy: ForecastPolicy,
    shared: &Arc<Mutex<ForecastShared>>,
) {
    if record_usage(
        history,
        sample.profile_id,
        &sample.usage,
        sample.observed_at,
        shared,
    ) {
        *dirty = true;
        *save_due = SystemTime::now().checked_add(SAVE_DEBOUNCE);
    }
    cache_usage(
        history,
        sample.profile_id,
        sample.generation,
        &sample.usage,
        sample.observed_at,
        policy,
        shared,
    );
}

fn sample_is_current(
    shared: &Arc<Mutex<ForecastShared>>,
    profile_id: UsageProfileId,
    generation: u64,
) -> bool {
    let state = lock(shared);
    state.enabled && state.active.get(&profile_id) == Some(&generation)
}

fn save_on_shutdown(
    store: &UsageHistoryStore,
    history: &UsageHistory,
    dirty: bool,
    shared: &Arc<Mutex<ForecastShared>>,
) {
    if dirty && store.save(history, SystemTime::now()).is_err() {
        diagnostic(shared, UsageHistoryOperation::Save);
    }
}

fn record_usage(
    history: &mut UsageHistory,
    profile_id: UsageProfileId,
    usage: &CodexUsage,
    observed_at: SystemTime,
    shared: &Arc<Mutex<ForecastShared>>,
) -> bool {
    let mut added = false;
    for window in [usage.primary.as_ref(), usage.secondary.as_ref()]
        .into_iter()
        .flatten()
    {
        let Ok(sample) = UsageSample::new(
            profile_id,
            window.kind,
            window.used_percent,
            window.resets_at,
            observed_at,
            observed_at,
        ) else {
            diagnostic(shared, UsageHistoryOperation::Record);
            continue;
        };
        match history.record(sample, observed_at) {
            Ok(record) => added |= record.is_added(),
            Err(_) => diagnostic(shared, UsageHistoryOperation::Record),
        }
    }
    added
}

fn cache_usage(
    history: &UsageHistory,
    profile_id: UsageProfileId,
    generation: u64,
    usage: &CodexUsage,
    observed_at: SystemTime,
    policy: ForecastPolicy,
    shared: &Arc<Mutex<ForecastShared>>,
) {
    for window in [usage.primary.as_ref(), usage.secondary.as_ref()]
        .into_iter()
        .flatten()
    {
        let samples = history
            .samples_for(profile_id, window.kind)
            .cloned()
            .collect::<Vec<_>>();
        let analysis =
            ForecastEngine::analyze(&samples, window, observed_at, observed_at, false, &policy);
        let mut state = lock(shared);
        if state.enabled && state.active.get(&profile_id) == Some(&generation) {
            state.cache.insert(
                (profile_id, window.kind),
                CachedAnalysis {
                    observed_at,
                    analysis,
                    daily_usage: history.daily_usage_for(profile_id, window.kind),
                },
            );
        }
    }
}

fn remove_cache(shared: &Arc<Mutex<ForecastShared>>, profile_id: UsageProfileId) {
    lock(shared).cache.retain(|(id, _), _| *id != profile_id);
}

fn diagnostic(shared: &Arc<Mutex<ForecastShared>>, operation: UsageHistoryOperation) {
    lock(shared)
        .diagnostics
        .push(SafeDiagnostic::UsageHistory { operation });
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}
