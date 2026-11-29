use std::{
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use semver::Version;
use serde::Deserialize;
use ureq::tls::{TlsConfig, TlsProvider};

/// Delay before automatically checking again after a successful check.
pub(crate) const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const USER_AGENT: &str = "CodexUsageMonitor/0.1 update-check";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RELEASE_NOTE_LINES: usize = 10;
const MAX_RELEASE_NOTE_LINE_CHARS: usize = 100;

/// This is the limited HTTP response information.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    /// The HTTP status code.
    pub status: u16,
    /// The body of the response read with a limited length.
    pub body: Vec<u8>,
}

/// A safe error indicating update check communication or response validation failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateCheckError {
    /// Network request failure or an unsafe release response format.
    Network,
}

/// The minimum HTTP interface required for update checking.
pub trait ReleaseHttpClient: Send + Sync {
    /// Send a GET request with a response size limit and a timeout.
    ///
    /// Use `url` , `user_agent` , `timeout` , and `max_bytes` as supplied. A successful response
    /// has a body no larger than `max_bytes` . Return `UpdateCheckError` on a transport error or a
    /// limit violation.
    fn get(
        &self,
        url: &str,
        user_agent: &str,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<HttpResponse, UpdateCheckError>;
}

/// A ureq-based HTTPS-only release HTTP client.
#[derive(Clone, Copy, Debug, Default)]
pub struct UreqHttpClient;

impl ReleaseHttpClient for UreqHttpClient {
    fn get(
        &self,
        url: &str,
        user_agent: &str,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<HttpResponse, UpdateCheckError> {
        if !url.starts_with("https://") || max_bytes == 0 {
            return Err(UpdateCheckError::Network);
        }
        let max_bytes = u64::try_from(max_bytes).map_err(|_| UpdateCheckError::Network)?;
        let config = release_agent_config(user_agent, timeout);
        let agent = ureq::Agent::new_with_config(config);
        let mut response = agent
            .get(url)
            .call()
            .map_err(|_| UpdateCheckError::Network)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(max_bytes)
            .read_to_vec()
            .map_err(|_| UpdateCheckError::Network)?;
        if u64::try_from(body.len()).map_err(|_| UpdateCheckError::Network)? > max_bytes {
            return Err(UpdateCheckError::Network);
        }
        Ok(HttpResponse { status, body })
    }
}

fn release_agent_config(user_agent: &str, timeout: Duration) -> ureq::config::Config {
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(timeout))
        .user_agent(user_agent)
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .build(),
        )
        .build()
}

/// The new version information to be safely displayed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableUpdate {
    /// The new version that passes the comparison.
    pub version: Version,
    /// The HTTPS release page on GitHub.
    pub release_url: String,
    /// A bounded plain-text preview of the release notes for the update dialog.
    pub release_notes: Option<String>,
}

/// The result to be displayed to the user once manual update checking is complete.
///
/// `Available` contains the verified GitHub tag URL and an optional release notes preview.
/// Automatic checks suppress the prompt when the user has skipped that exact version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckNotice {
    /// The currently running version is the latest.
    Current,
    /// A verified newer version is available.
    Available(AvailableUpdate),
    /// Failed network request or release response validation.
    Failed,
    /// The verified updater helper is waiting for this process to exit.
    InstallReady,
    /// Downloading the release assets failed before the executable was changed.
    DownloadFailed,
    /// Release metadata, asset identity, or checksum verification failed.
    VerificationFailed,
    /// Preparing or starting the updater helper failed.
    InstallFailed,
    /// The executable was not produced by the official release workflow.
    UnofficialBuild,
}

/// Distinguishes the intent behind an update check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateCheckIntent {
    /// Automatic checks based on start or daily schedule.
    Automatic,
    /// A check requested directly by the user from the menu.
    UserInitiated,
}

/// Defines whether the update check should actually be started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateCheckStart {
    /// The caller must initiate a new check task.
    Started,
    /// No new check task is created because the check or installation is already running.
    AlreadyRunning,
}

/// Represents the update check status to be displayed to the user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpdatePresentationStatus {
    /// The check result is not yet available.
    #[default]
    Idle,
    /// An update check is in progress.
    Checking,
    /// A new version is available for use.
    Available,
    /// The current version is the latest.
    Current,
    /// The update check has failed.
    Failed,
    /// The selected release assets are being downloaded and verified.
    Downloading,
    /// The verified helper is ready to replace the executable and restart the app.
    Installing,
}

/// The action to take for the update menu, based on the stored state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateUserAction {
    /// Offer the update that the checker verified and stored.
    Open(AvailableUpdate),
    /// The caller must initiate a new check task.
    StartCheck,
    /// Wait for the running check after adding the user's request to it.
    WaitForRunning,
}

#[derive(Default)]
struct UpdatePresentationInner {
    status: UpdatePresentationStatus,
    available: Option<AvailableUpdate>,
    open_requested: bool,
    pending_user_notice: Option<UpdateCheckNotice>,
    running_intent: Option<UpdateCheckIntent>,
    pending_user_intent: bool,
    pending_install_request: Option<AvailableUpdate>,
    install_in_progress: bool,
}

/// State shared between the update checker and the UI thread that consumes one-time user notices.
///
/// Clones share the same internal state. The check worker only records results. The UI thread must
/// consume the results with `take_user_notice` and handle interactions such as showing dialogs or
/// opening a browser.
#[derive(Clone, Default)]
pub struct UpdatePresentation {
    inner: Arc<Mutex<UpdatePresentationInner>>,
}

impl UpdatePresentation {
    /// Atomically claim permission to start a check or add the user's request to one already in
    /// progress.
    ///
    /// If `UserInitiated` arrives during an automatic check, promote the running check so its
    /// result is handled as a user request, without starting a new worker. Reject new checks during
    /// installation to preserve download state and restart notices.
    pub fn begin_check(&self, intent: UpdateCheckIntent) -> UpdateCheckStart {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        begin_check_locked(&mut inner, intent)
    }

    /// Completes the running check and atomically records the state and one-off user notification.
    ///
    /// For a valid user request, record one notice indicating a newer version, that the app is
    /// current, or that the check failed. Automatic checks also produce a notice when they find a
    /// newer version, unless it exactly matches the dismissed version.
    pub fn record_result(&self, result: Result<Option<AvailableUpdate>, UpdateCheckError>) {
        self.record_result_with_dismissed_version(result, None);
    }

    /// Completes the running check and applies the saved dismissed version to record the display
    /// result.
    ///
    /// `dismissed_version` applies only to automatic checks. A manual check or a user request that
    /// joins an automatic check always produces a notice, even if the same version was dismissed
    /// earlier.
    pub fn record_result_with_dismissed_version(
        &self,
        result: Result<Option<AvailableUpdate>, UpdateCheckError>,
        dismissed_version: Option<&str>,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.running_intent.is_none() {
            return;
        }
        let user_initiated = inner.running_intent == Some(UpdateCheckIntent::UserInitiated)
            || inner.pending_user_intent;
        inner.running_intent = None;
        inner.pending_user_intent = false;
        inner.open_requested = false;
        let notice = match result {
            Ok(Some(update)) => {
                inner.status = UpdatePresentationStatus::Available;
                inner.available = Some(update.clone());
                inner.open_requested = user_initiated;
                Some(UpdateCheckNotice::Available(update))
            }
            Ok(None) => {
                inner.status = UpdatePresentationStatus::Current;
                inner.available = None;
                Some(UpdateCheckNotice::Current)
            }
            Err(_) => {
                inner.status = UpdatePresentationStatus::Failed;
                inner.available = None;
                Some(UpdateCheckNotice::Failed)
            }
        };
        let automatic_update_was_dismissed = !user_initiated
            && inner.available.as_ref().is_some_and(|update| {
                dismissed_version == Some(update.version.to_string().as_str())
            });
        if user_initiated || (inner.available.is_some() && !automatic_update_was_dismissed) {
            inner.pending_user_notice = notice;
        }
    }

    /// Returns the current update check status to be displayed to the user.
    pub fn status(&self) -> UpdatePresentationStatus {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .status
    }

    /// Returns a copy of the validated update to be displayed.
    pub fn available_update(&self) -> Option<AvailableUpdate> {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .available
            .clone()
    }

    /// Transforms user menu actions into stored results or atomic check start decisions.
    ///
    /// Read the existing result and decide whether to start a check under the same lock so the
    /// user's request cannot be lost if an automatic check finishes concurrently. The caller starts
    /// a new worker only on `StartCheck` .
    pub fn begin_user_action(&self) -> UpdateUserAction {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.install_in_progress {
            return UpdateUserAction::WaitForRunning;
        }
        if let Some(update) = inner.available.clone() {
            return UpdateUserAction::Open(update);
        }
        match begin_check_locked(&mut inner, UpdateCheckIntent::UserInitiated) {
            UpdateCheckStart::Started => UpdateUserAction::StartCheck,
            UpdateCheckStart::AlreadyRunning => UpdateUserAction::WaitForRunning,
        }
    }

    /// Consumes existing, one-time browser open requests handled by the UI thread.
    ///
    /// This API is retained for compatibility. The new UI must consume all results with
    /// `take_user_notice` , present an available update in a dialog, and open the verified URL only
    /// if the user agrees.
    pub fn take_open_request(&self) -> Option<AvailableUpdate> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if !inner.open_requested {
            return None;
        }
        inner.open_requested = false;
        inner.available.clone()
    }

    /// Return the result of a manual update check exactly once.
    ///
    /// The background worker only records results. Call this method from the UI thread to handle
    /// interactions such as showing a dialog. Returning a notice consumes it immediately.
    pub fn take_user_notice(&self) -> Option<UpdateCheckNotice> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let notice = inner.pending_user_notice.take();
        if notice.is_some() {
            inner.open_requested = false;
        }
        notice
    }

    /// Stores the user update result that will be displayed on the UI thread.
    ///
    /// Use this to display an update already found by an automatic check when the user requests it
    /// from the menu, without starting a new request. This method performs no network I/O.
    pub fn queue_user_notice(&self, notice: UpdateCheckNotice) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.open_requested = false;
        inner.pending_user_notice = Some(notice);
    }

    /// Dismiss automatic notices for the currently verified update version.
    ///
    /// Return `true` only if the version exactly matches the update on display. The caller should
    /// persist the version only after a successful dismissal. This method performs no file I/O.
    pub fn dismiss_available_version(&self, version: &str) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner
            .available
            .as_ref()
            .is_none_or(|update| update.version.to_string() != version)
        {
            return false;
        }
        inner.open_requested = false;
        if inner.pending_user_notice.as_ref().is_some_and(|notice| {
            matches!(notice, UpdateCheckNotice::Available(update) if update.version.to_string() == version)
        }) {
            inner.pending_user_notice = None;
        }
        true
    }

    /// Queue the verified update approved by the user once for the install worker.
    ///
    /// To prevent arbitrary URL injection, the whole update value must exactly match the one stored
    /// by the checker. A separate worker consumes the queue and downloads and applies the update.
    pub fn queue_install_request(&self, update: AvailableUpdate) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.available.as_ref() != Some(&update) || inner.install_in_progress {
            return false;
        }
        inner.open_requested = false;
        if inner.pending_user_notice.as_ref() == Some(&UpdateCheckNotice::Available(update.clone()))
        {
            inner.pending_user_notice = None;
        }
        inner.pending_install_request = Some(update);
        inner.install_in_progress = true;
        inner.status = UpdatePresentationStatus::Downloading;
        true
    }

    /// Return the verified update for the install worker exactly once.
    pub fn take_install_request(&self) -> Option<AvailableUpdate> {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending_install_request
            .take()
    }

    /// Records the terminal result of the background self-update preparation once.
    pub fn record_install_notice(&self, notice: UpdateCheckNotice) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if !inner.install_in_progress {
            return;
        }
        match notice {
            UpdateCheckNotice::InstallReady => {
                inner.status = UpdatePresentationStatus::Installing;
                inner.pending_user_notice = Some(notice);
                inner.pending_install_request = None;
                // Keep the latch set until process exit. InstallReady only means the helper is
                // ready; the UI has not consumed the notice or begun shutdown yet.
            }
            UpdateCheckNotice::DownloadFailed
            | UpdateCheckNotice::VerificationFailed
            | UpdateCheckNotice::InstallFailed => {
                inner.status = UpdatePresentationStatus::Failed;
                inner.pending_install_request = None;
                inner.install_in_progress = false;
                inner.pending_user_notice = Some(notice);
            }
            _ => {}
        }
    }
}

fn begin_check_locked(
    inner: &mut UpdatePresentationInner,
    intent: UpdateCheckIntent,
) -> UpdateCheckStart {
    if inner.install_in_progress {
        return UpdateCheckStart::AlreadyRunning;
    }
    if inner.running_intent.is_some() {
        if intent == UpdateCheckIntent::UserInitiated {
            inner.pending_user_intent = true;
        }
        return UpdateCheckStart::AlreadyRunning;
    }
    inner.status = UpdatePresentationStatus::Checking;
    inner.available = None;
    inner.open_requested = false;
    inner.running_intent = Some(intent);
    inner.pending_user_intent = false;
    UpdateCheckStart::Started
}

/// An update checker that only queries GitHub releases.
#[derive(Clone, Debug)]
pub struct UpdateChecker {
    current_version: Version,
    owner: String,
    repository: String,
    max_bytes: usize,
}

impl UpdateChecker {
    /// Creates the checker only when valid GitHub repository metadata is available.
    ///
    /// `current_version` must be a SemVer version, and `repository_url` must have the form
    /// `https://github.com/<owner>/<repo>` with an optional `.git` suffix. `max_bytes` must be
    /// greater than zero. If any requirement is unmet, return `None` without making a network
    /// request.
    pub fn new(
        current_version: &str,
        repository_url: Option<&str>,
        max_bytes: usize,
    ) -> Option<Self> {
        let current_version = Version::parse(current_version).ok()?;
        let (owner, repository) = parse_repository(repository_url?)?;
        (max_bytes > 0).then_some(Self {
            current_version,
            owner,
            repository,
            max_bytes,
        })
    }

    /// Check the latest release only if the interval since the last check has elapsed.
    ///
    /// If less than 24 hours have passed since `last_check` , return `Ok(None)` without a request.
    /// Otherwise, use `client` to fetch the latest release and return `Ok(Some(...))` only for a
    /// newer release with an exact GitHub tag page. Return `Err` for network failures and
    /// malformed, oversized, or unsafe responses so they are not mistaken for an up-to-date result.
    pub fn check_if_due(
        &self,
        client: &dyn ReleaseHttpClient,
        last_check: Option<SystemTime>,
        now: SystemTime,
    ) -> Result<Option<AvailableUpdate>, UpdateCheckError> {
        if last_check.is_some_and(|at| {
            now.duration_since(at)
                .is_ok_and(|elapsed| elapsed < CHECK_INTERVAL)
        }) {
            return Ok(None);
        }
        let url = format!(
            "https://api.github.com/repos/{}/{}/releases/latest",
            self.owner, self.repository
        );
        let response = client.get(&url, USER_AGENT, REQUEST_TIMEOUT, self.max_bytes)?;
        if response.status / 100 != 2 || response.body.len() > self.max_bytes {
            return Err(UpdateCheckError::Network);
        }
        let release: ReleaseDto = match serde_json::from_slice(&response.body) {
            Ok(release) => release,
            Err(_) => return Err(UpdateCheckError::Network),
        };
        let version_text = release
            .tag_name
            .strip_prefix('v')
            .unwrap_or(&release.tag_name);
        if version_text.starts_with('v') {
            return Err(UpdateCheckError::Network);
        }
        let version = match Version::parse(version_text) {
            Ok(version) => version,
            Err(_) => return Err(UpdateCheckError::Network),
        };
        if !self.is_safe_release_url(&release.html_url, &release.tag_name) {
            return Err(UpdateCheckError::Network);
        }
        if version <= self.current_version {
            return Ok(None);
        }
        Ok(Some(AvailableUpdate {
            version,
            release_url: release.html_url,
            release_notes: release.body.as_deref().and_then(release_notes_preview),
        }))
    }

    fn is_safe_release_url(&self, value: &str, tag_name: &str) -> bool {
        valid_segment(tag_name)
            && value
                == format!(
                    "https://github.com/{}/{}/releases/tag/{tag_name}",
                    self.owner, self.repository
                )
    }
}

#[derive(Deserialize)]
struct ReleaseDto {
    tag_name: String,
    html_url: String,
    body: Option<String>,
}

fn release_notes_preview(body: &str) -> Option<String> {
    let mut lines = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("```"))
        .filter_map(|line| {
            let line = line.trim_start_matches('#').trim_start();
            let line =
                if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
                    format!("• {item}")
                } else {
                    line.to_owned()
                };
            let plain_text = markdown_link_labels(&line);
            let mut chars = plain_text.chars().filter(|ch| {
                !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            });
            let mut preview: String = chars.by_ref().take(MAX_RELEASE_NOTE_LINE_CHARS).collect();
            if chars.next().is_some() {
                preview.push('…');
            }
            (!preview.trim().is_empty()).then_some(preview)
        });
    let mut preview = lines
        .by_ref()
        .take(MAX_RELEASE_NOTE_LINES)
        .collect::<Vec<_>>();
    if lines.next().is_some() {
        preview.push("…".to_owned());
    }
    (!preview.is_empty()).then(|| preview.join("\r\n"))
}

fn markdown_link_labels(mut line: &str) -> String {
    let mut text = String::new();
    while let Some(start) = line.find('[') {
        let Some((label, target)) = line[start + 1..].split_once("](") else {
            break;
        };
        let Some((_, rest)) = target.split_once(')') else {
            break;
        };
        text.push_str(&line[..start]);
        text.push_str(label);
        line = rest;
    }
    text.push_str(line);
    text
}

fn parse_repository(value: &str) -> Option<(String, String)> {
    if !value.starts_with("https://github.com/") || value.contains(['?', '#', '@']) {
        return None;
    }
    let path = value.strip_prefix("https://github.com/")?;
    let mut parts = path.split('/');
    let owner = parts.next()?;
    let repository_part = parts.next()?;
    let repository = repository_part
        .strip_suffix(".git")
        .unwrap_or(repository_part);
    if owner.is_empty()
        || repository.is_empty()
        || parts.next().is_some()
        || !valid_segment(owner)
        || !valid_segment(repository)
    {
        return None;
    }
    Some((owner.to_owned(), repository.to_owned()))
}

fn valid_segment(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' || byte == b'.')
        && value != "."
        && value != ".."
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ureq::tls::TlsProvider;

    use super::release_agent_config;

    #[test]
    fn release_agent_uses_the_compiled_native_tls_provider() {
        let config = release_agent_config("CodexUsageMonitor/test", Duration::from_secs(1));

        assert_eq!(config.tls_config().provider(), TlsProvider::NativeTls);
    }
}
