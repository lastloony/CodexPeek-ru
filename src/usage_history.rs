use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    config::{shared_gate, write_json_atomically},
    SettingsStore, UsageProfileId, WindowKind,
};

const SCHEMA_VERSION: u32 = 1;
const HISTORY_FILE: &str = "usage-history.json";
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SAMPLES_PER_STREAM: usize = 1_000;
const RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MINIMUM_INTERVAL: Duration = Duration::from_secs(5 * 60);
const DAILY_SECONDS: u64 = 24 * 60 * 60;
const MAX_DAILY_USAGE_DAYS: usize = 14;

/// Represents the cause of being unable to save a usage history sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageHistoryError {
    /// A non-system profile with a number 0.
    InvalidProfile,
    /// The usage ratio is negative or not a finite value.
    InvalidUsage,
    /// The sample or initialization timestamp is before the UNIX epoch.
    PreEpochTimestamp,
    /// The observation timestamp is in the future relative to the timestamp provided by the caller.
    FutureObservation,
    /// The initialization timestamp or observation timestamp is reversed in the same stream.
    ReversedTimestamps,
}

/// Represents the result of the usage history record request processing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageHistoryRecord {
    /// Added the sample to the history.
    Added,
    /// The same sample already exists and was not added.
    SkippedDuplicate,
    /// Did not add a sample earlier than the minimum observation interval in the same
    /// initialization interval.
    SkippedMinimumInterval,
    /// Did not add a sample that has expired beyond the 30-day retention period.
    SkippedExpired,
}

impl UsageHistoryRecord {
    /// Returns whether the sample was actually added to the history.
    pub fn is_added(self) -> bool {
        self == Self::Added
    }
}

/// A sampled usage record observed from a profile and usage window.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageSample {
    profile_id: UsageProfileId,
    window_kind: WindowKind,
    used_percent: f64,
    resets_at: Option<SystemTime>,
    observed_at: SystemTime,
}

impl UsageSample {
    /// Generates a usage sample that can be safely stored.
    ///
    /// The `used_percent` value must be a finite positive value. All visualizations must be after
    /// the UNIX epoch, and `observed_at` cannot be before `now` . If an initialization time is
    /// provided, it must not be later than the observed time.
    pub fn new(
        profile_id: UsageProfileId,
        window_kind: WindowKind,
        used_percent: f64,
        resets_at: Option<SystemTime>,
        observed_at: SystemTime,
        now: SystemTime,
    ) -> Result<Self, UsageHistoryError> {
        let sample = Self {
            profile_id,
            window_kind,
            used_percent,
            resets_at,
            observed_at,
        };
        sample.validate(now)?;
        Ok(sample)
    }

    /// Returns the internal usage profile identifier for the sample.
    pub fn profile_id(&self) -> UsageProfileId {
        self.profile_id
    }

    /// Returns the kind of usage window (base or auxiliary) to which the sample belongs.
    pub fn window_kind(&self) -> WindowKind {
        self.window_kind
    }

    /// Returns the server-reported original usage percentage.
    pub fn used_percent(&self) -> f64 {
        self.used_percent
    }

    /// Returns the server-reported initial timestamp.
    pub fn resets_at(&self) -> Option<SystemTime> {
        self.resets_at
    }

    /// Returns the timestamp at which the sample was observed.
    pub fn observed_at(&self) -> SystemTime {
        self.observed_at
    }

    fn validate(&self, now: SystemTime) -> Result<(), UsageHistoryError> {
        if self.profile_id == UsageProfileId::Managed(0) {
            return Err(UsageHistoryError::InvalidProfile);
        }
        if !self.used_percent.is_finite()
            || self.used_percent < 0.0
            || self.used_percent.is_sign_negative()
        {
            return Err(UsageHistoryError::InvalidUsage);
        }
        if unix_seconds(self.observed_at).is_none()
            || self
                .resets_at
                .is_some_and(|reset| unix_seconds(reset).is_none())
        {
            return Err(UsageHistoryError::PreEpochTimestamp);
        }
        if self.observed_at > now {
            return Err(UsageHistoryError::FutureObservation);
        }
        if self.resets_at.is_some_and(|reset| reset < self.observed_at) {
            return Err(UsageHistoryError::ReversedTimestamps);
        }
        Ok(())
    }
}

/// A struct representing a daily usage sample.
///
/// The `day` is a UTC date number calculated from the UNIX epoch, and `increase_percent` is the
/// difference between the maximum and minimum values for that day. This value is used only as input
/// to the UI graph and does not modify the original sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DailyUsage {
    day: u64,
    increase_percent: f64,
}

impl DailyUsage {
    /// Creates a `DailyUsage` struct for internal UI delivery.
    pub(crate) const fn from_parts(day: u64, increase_percent: f64) -> Self {
        Self {
            day,
            increase_percent,
        }
    }

    /// Returns the aggregated UTC date number.
    pub fn day(&self) -> u64 {
        self.day
    }

    /// Returns the usage rate increase percentage for the given day.
    pub fn increase_percent(&self) -> f64 {
        self.increase_percent
    }
}

/// A memory history that stores limited samples for each profile and usage window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageHistory {
    samples: Vec<UsageSample>,
}

impl UsageHistory {
    /// Returns all samples in the history, ordered by observed time.
    pub fn samples(&self) -> &[UsageSample] {
        &self.samples
    }

    /// Returns samples for a specified profile and usage window.
    pub fn samples_for(
        &self,
        profile_id: UsageProfileId,
        window_kind: WindowKind,
    ) -> impl Iterator<Item = &UsageSample> {
        self.samples.iter().filter(move |sample| {
            sample.profile_id == profile_id && sample.window_kind == window_kind
        })
    }

    /// Returns the recent 14-day daily usage increase for a specified profile and usage window.
    ///
    /// If multiple samples exist for a day, the difference between the maximum and minimum values
    /// is used; if only one sample exists for a day, the increase percentage is 0%. Days with no
    /// records are omitted, and the return order is from oldest to newest.
    pub fn daily_usage_for(
        &self,
        profile_id: UsageProfileId,
        window_kind: WindowKind,
    ) -> Vec<DailyUsage> {
        let mut days: Vec<(u64, f64, f64)> = Vec::new();
        for sample in self.samples_for(profile_id, window_kind) {
            let Some(seconds) = unix_seconds(sample.observed_at) else {
                continue;
            };
            let day = seconds / DAILY_SECONDS;
            if let Some((last_day, minimum, maximum)) = days.last_mut() {
                if *last_day == day {
                    *minimum = minimum.min(sample.used_percent);
                    *maximum = maximum.max(sample.used_percent);
                    continue;
                }
            }
            days.push((day, sample.used_percent, sample.used_percent));
        }

        let first = days.len().saturating_sub(MAX_DAILY_USAGE_DAYS);
        days.into_iter()
            .skip(first)
            .map(|(day, minimum, maximum)| {
                DailyUsage::from_parts(day, (maximum - minimum).max(0.0))
            })
            .collect()
    }

    /// Records a verified sample and applies duplicate, minimum interval, and retention limits.
    ///
    /// `now` determines the retention period and future timestamp. If a sample with the same
    /// profile and window has an observed time earlier than the current sample, the order is
    /// reversed.
    pub fn record(
        &mut self,
        sample: UsageSample,
        now: SystemTime,
    ) -> Result<UsageHistoryRecord, UsageHistoryError> {
        sample.validate(now)?;
        self.prune(now);
        let cutoff = now.checked_sub(RETENTION).unwrap_or(UNIX_EPOCH);
        if sample.observed_at < cutoff {
            return Ok(UsageHistoryRecord::SkippedExpired);
        }
        let stream: Vec<&UsageSample> = self
            .samples_for(sample.profile_id, sample.window_kind)
            .collect();
        if stream.iter().any(|existing| **existing == sample) {
            return Ok(UsageHistoryRecord::SkippedDuplicate);
        }
        if let Some(last) = stream.last() {
            if sample.observed_at < last.observed_at {
                return Err(UsageHistoryError::ReversedTimestamps);
            }
            if sample.resets_at == last.resets_at
                && sample
                    .observed_at
                    .duration_since(last.observed_at)
                    .unwrap_or_default()
                    < MINIMUM_INTERVAL
            {
                return Ok(UsageHistoryRecord::SkippedMinimumInterval);
            }
        }
        self.samples.push(sample);
        self.prune(now);
        Ok(UsageHistoryRecord::Added)
    }

    /// Removes all samples belonging to a specified profile and returns the number of samples
    /// removed.
    pub fn remove_profile(&mut self, profile_id: UsageProfileId) -> usize {
        let before = self.samples.len();
        self.samples
            .retain(|sample| sample.profile_id != profile_id);
        before - self.samples.len()
    }

    /// Removes all samples.
    pub fn clear(&mut self) {
        self.samples.clear();
    }

    fn prune(&mut self, now: SystemTime) {
        let cutoff = now.checked_sub(RETENTION).unwrap_or(UNIX_EPOCH);
        self.samples.retain(|sample| sample.observed_at >= cutoff);
        self.samples.sort_by_key(|sample| sample.observed_at);
        let mut retained = Vec::with_capacity(self.samples.len());
        let mut stream_counts = HashMap::new();
        for sample in self.samples.drain(..).rev() {
            let window_key = match sample.window_kind {
                WindowKind::Primary => 0_u8,
                WindowKind::Secondary => 1_u8,
            };
            let count = stream_counts
                .entry((sample.profile_id, window_key))
                .or_insert(0);
            if *count < MAX_SAMPLES_PER_STREAM {
                retained.push(sample);
                *count += 1;
            }
        }
        retained.reverse();
        self.samples = retained;
    }
}

/// A storage component for safely reading and writing UsageHistory JSON files.
#[derive(Clone, Debug)]
pub struct UsageHistoryStore {
    root: PathBuf,
    gate: Arc<Mutex<()>>,
}

impl UsageHistoryStore {
    /// Creates a storage component using the default CodexPeek app data path.
    pub fn new() -> Self {
        Self::for_root(SettingsStore::new().root().to_path_buf())
    }

    /// Create a storage directory under the specified path for testing or portability.
    ///
    /// When creating, it does not create directories or files; the saved file is
    /// `root/usage-history.json`
    pub fn for_root(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            gate: shared_gate(&root),
            root,
        }
    }

    /// Returns the root path for storing usage history files.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the full path to the usage history JSON file.
    pub fn path(&self) -> PathBuf {
        self.root.join(HISTORY_FILE)
    }

    /// Loads usage history, isolating damaged or unsupported files and returns an empty history if
    /// loading fails.
    ///
    /// If the file does not exist, it does not modify the file system and returns an empty history.
    /// Failure in read or isolated I/O is propagated to the caller. `now` is used for validating
    /// and preserving the future timestamp of the file sample.
    pub fn load(&self, now: SystemTime) -> io::Result<UsageHistory> {
        let _gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        let path = self.path();
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(UsageHistory::default())
            }
            Err(error) => return Err(error),
        };
        if metadata.len() > MAX_FILE_BYTES {
            self.quarantine(&path, now)?;
            return Ok(UsageHistory::default());
        }
        let bytes = fs::read(&path)?;
        let Some(mut history) = decode_history(&bytes, now) else {
            self.quarantine(&path, now)?;
            return Ok(UsageHistory::default());
        };
        history.prune(now);
        Ok(history)
    }

    /// Atomically saves the usage history.
    ///
    /// Before saving, removes expired samples and stream-specific overage samples based on `now` .
    /// File I/O failures are propagated to the caller, and the existing target file is maintained
    /// until the atomic replacement succeeds.
    pub fn save(&self, history: &UsageHistory, now: SystemTime) -> io::Result<()> {
        let _gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        let mut bounded = history.clone();
        bounded.prune(now);
        let bytes = encode_history(&bounded)?;
        write_json_atomically(&self.path(), ".usage-history.tmp", &bytes)
    }

    fn quarantine(&self, path: &Path, now: SystemTime) -> io::Result<()> {
        let stamp = unix_seconds(now).unwrap_or_default();
        let backup = self.root.join(format!(
            "usage-history.corrupt-{stamp}-{}-{}.json",
            std::process::id(),
            next_nonce()
        ));
        fs::rename(path, backup)
    }
}

impl Default for UsageHistoryStore {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Deserialize, Serialize)]
struct HistoryEnvelope {
    schema_version: u32,
    samples: Vec<StoredSample>,
}

#[derive(Deserialize, Serialize)]
struct StoredSample {
    profile_id: String,
    window_kind: String,
    used_percent: f64,
    resets_at: Option<u64>,
    observed_at: u64,
}

fn decode_history(bytes: &[u8], now: SystemTime) -> Option<UsageHistory> {
    if bytes.is_empty() {
        return None;
    }
    let envelope: HistoryEnvelope = serde_json::from_slice(bytes).ok()?;
    if envelope.schema_version != SCHEMA_VERSION {
        return None;
    }
    let mut history = UsageHistory::default();
    for stored in envelope.samples {
        let sample = UsageSample::new(
            parse_profile_id(&stored.profile_id)?,
            parse_window_kind(&stored.window_kind)?,
            stored.used_percent,
            stored.resets_at.map(unix_time)?,
            unix_time(stored.observed_at)?,
            now,
        )
        .ok()?;
        history.record(sample, now).ok()?;
    }
    Some(history)
}

fn encode_history(history: &UsageHistory) -> io::Result<Vec<u8>> {
    let samples: Option<Vec<StoredSample>> = history
        .samples
        .iter()
        .map(|sample| {
            Some(StoredSample {
                profile_id: format_profile_id(sample.profile_id),
                window_kind: format_window_kind(sample.window_kind).to_owned(),
                used_percent: sample.used_percent,
                resets_at: sample.resets_at.and_then(unix_seconds),
                observed_at: unix_seconds(sample.observed_at)?,
            })
        })
        .collect();
    serde_json::to_vec_pretty(&HistoryEnvelope {
        schema_version: SCHEMA_VERSION,
        samples: samples.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid history timestamp")
        })?,
    })
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn format_profile_id(profile_id: UsageProfileId) -> String {
    match profile_id {
        UsageProfileId::System => "system".to_owned(),
        UsageProfileId::Managed(sequence) => format!("managed:{sequence}"),
    }
}

fn parse_profile_id(value: &str) -> Option<UsageProfileId> {
    if value == "system" {
        return Some(UsageProfileId::System);
    }
    value
        .strip_prefix("managed:")?
        .parse::<u32>()
        .ok()
        .filter(|sequence| *sequence != 0)
        .map(UsageProfileId::Managed)
}

fn format_window_kind(window_kind: WindowKind) -> &'static str {
    match window_kind {
        WindowKind::Primary => "primary",
        WindowKind::Secondary => "secondary",
    }
}

fn parse_window_kind(value: &str) -> Option<WindowKind> {
    match value {
        "primary" => Some(WindowKind::Primary),
        "secondary" => Some(WindowKind::Secondary),
        _ => None,
    }
}

fn unix_seconds(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
}

fn unix_time(seconds: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

fn next_nonce() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NONCE: AtomicU64 = AtomicU64::new(0);
    NONCE.fetch_add(1, Ordering::Relaxed)
}
