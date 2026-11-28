use std::{
    sync::mpsc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::{
    CodexUsage, DailyTokenUsage, ProfileExecutionContext, ResetCredits, UsageError, UsageWindow,
    WindowKind,
};

use super::{
    locator::locate_cli,
    process::{ChildTransport, FrameReadError, ProcessGuard},
};

const CLIENT_NAME: &str = "codex_usage_monitor";
const CLIENT_TITLE: &str = "Codex Usage Monitor";
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(30);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_JSONL_FRAME_BYTES: usize = 256 * 1024;
const MAX_DAILY_TOKEN_USAGE_DAYS: usize = 14;
const CANCELLATION_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// This is a callback for safely opening the login page provided by the app-server.
///
/// The implementation must re-validate the URL and return a browser execution error if it fails.
pub type LoginPageOpener = Arc<dyn Fn(&str) -> std::io::Result<()> + Send + Sync>;

/// This is a token that shares the cancel state of profile account operations across clones.
///
/// The token does not store profile identifiers or paths, but only the cancellation request status
/// atomically.
#[derive(Clone, Default)]
pub struct OperationCancellation(Arc<AtomicBool>);

impl OperationCancellation {
    /// Requests cancellation for ongoing operations using this token.
    ///
    /// The call does not block, and the operation side verifies the status, terminating the
    /// app-server process tree.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Returns whether the cancellation request has been observed.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// An object-safe trait for providing profile-specific usage retrieval and login/logout
/// functionality.
pub trait ProfileAccountProvider: Send + Sync {
    /// Retrieves the usage of a specified profile.
    ///
    /// If `allow_auth_refresh` is true, the account information is refreshed only once after a
    /// failed authentication-related query. If `cancellation` is set, the child process tree is
    /// terminated, and a safe error is returned.
    fn fetch_profile(
        &self,
        profile: &ProfileExecutionContext,
        allow_auth_refresh: bool,
        cancellation: OperationCancellation,
    ) -> Result<CodexUsage, UsageError>;

    /// Start ChatGPT sign-in for the given profile and report whether it completed.
    ///
    /// `open` is used to open a verified login URL, and the operation is limited to a maximum of 5
    /// minutes. Cancellation terminates the running app-server process tree.
    fn login_profile(
        &self,
        profile: &ProfileExecutionContext,
        open: LoginPageOpener,
        cancellation: OperationCancellation,
    ) -> Result<bool, UsageError>;

    /// Logs out the Codex account session for a specified profile.
    ///
    /// The operation is limited to 30 seconds, and if canceled or the timeout expires, the child
    /// process tree is terminated.
    fn logout_profile(
        &self,
        profile: &ProfileExecutionContext,
        cancellation: OperationCancellation,
    ) -> Result<(), UsageError>;
}

/// A synchronous provider for retrieving Codex usage.
pub trait UsageProvider: Send + Sync {
    /// Retrieves the current Codex usage, allowing authentication refresh.
    ///
    /// If `allow_auth_refresh` is true, account information can only be refreshed once after a
    /// failed authentication request. On success, the usage, including the collection timestamp, is
    /// returned, and `UsageError` is returned if there are issues with CLI, app-server, or response
    /// formats. The implementation must safely limit concurrent calls.
    fn fetch(&self, allow_auth_refresh: bool) -> Result<CodexUsage, UsageError>;
}

/// A usage provider that utilizes the local Codex app-server RPC.
///
/// The provider uses a short-lived process for each call, and all calls must complete within 30
/// seconds.
#[derive(Clone, Debug)]
pub struct AppServerUsageProvider {
    in_flight: Arc<AtomicBool>,
}

impl AppServerUsageProvider {
    /// Creates a new provider without an authentication policy.
    ///
    /// The authentication refresh status is determined by the `allow_auth_refresh` argument in each
    /// `fetch` call. The returned provider allows only one concurrent RPC via a single-flight rate
    /// limit when cloned.
    pub fn new() -> Self {
        Self {
            in_flight: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Default for AppServerUsageProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageProvider for AppServerUsageProvider {
    fn fetch(&self, allow_auth_refresh: bool) -> Result<CodexUsage, UsageError> {
        self.fetch_profile(
            &ProfileExecutionContext::system(),
            allow_auth_refresh,
            OperationCancellation::default(),
        )
    }
}

impl ProfileAccountProvider for AppServerUsageProvider {
    fn fetch_profile(
        &self,
        profile: &ProfileExecutionContext,
        allow_auth_refresh: bool,
        cancellation: OperationCancellation,
    ) -> Result<CodexUsage, UsageError> {
        self.run_profile_operation(
            profile,
            PROVIDER_TIMEOUT,
            cancellation,
            move |transport, deadline| {
                run_jsonl_session_until(transport, allow_auth_refresh, deadline)
            },
        )
    }

    fn login_profile(
        &self,
        profile: &ProfileExecutionContext,
        open: LoginPageOpener,
        cancellation: OperationCancellation,
    ) -> Result<bool, UsageError> {
        self.run_profile_operation(
            profile,
            LOGIN_TIMEOUT,
            cancellation,
            move |transport, deadline| {
                login_with_chatgpt_until(transport, deadline, move |url| open(url))
            },
        )
    }

    fn logout_profile(
        &self,
        profile: &ProfileExecutionContext,
        cancellation: OperationCancellation,
    ) -> Result<(), UsageError> {
        self.run_profile_operation(profile, PROVIDER_TIMEOUT, cancellation, logout_until)
    }
}

impl AppServerUsageProvider {
    fn run_profile_operation<R, F>(
        &self,
        profile: &ProfileExecutionContext,
        timeout: Duration,
        cancellation: OperationCancellation,
        operation: F,
    ) -> Result<R, UsageError>
    where
        R: Send + 'static,
        F: FnOnce(&mut ProcessJsonlTransport, Instant) -> Result<R, UsageError> + Send + 'static,
    {
        if self.in_flight.swap(true, Ordering::AcqRel) {
            return Err(UsageError::RpcOverloaded);
        }
        let in_flight_reset = InFlightReset::new(Arc::clone(&self.in_flight));
        if cancellation.is_cancelled() {
            return Err(UsageError::RequestFailed);
        }

        let deadline = Instant::now() + timeout;
        let candidate = locate_cli(deadline)?;
        if cancellation.is_cancelled() {
            return Err(UsageError::RequestFailed);
        }
        let mut guard = ProcessGuard::start(candidate, deadline, profile)?;
        let transport = guard.take_transport()?;
        let (sender, receiver) = mpsc::sync_channel(1);
        let worker_reset = in_flight_reset.clone();
        thread::spawn(move || {
            let mut transport = ProcessJsonlTransport { transport };
            let result = operation(&mut transport, deadline);
            drop(transport);
            drop(worker_reset);
            let _ = sender.send(result);
        });

        let result = loop {
            if cancellation.is_cancelled() {
                guard.terminate_tree();
                break Err(UsageError::RequestFailed);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                guard.terminate_tree();
                break Err(UsageError::RpcTimeout);
            }
            match receiver.recv_timeout(remaining.min(CANCELLATION_POLL_INTERVAL)) {
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    guard.terminate_tree();
                    break Err(UsageError::RequestFailed);
                }
            }
        };
        guard.shutdown_until(deadline.min(Instant::now() + Duration::from_millis(250)));
        result
    }
}

#[cfg(test)]
fn run_bounded_operation<F>(deadline: Instant, operation: F) -> Result<CodexUsage, UsageError>
where
    F: FnOnce() -> Result<CodexUsage, UsageError> + Send + 'static,
{
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = sender.send(operation());
    });
    match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(UsageError::RpcTimeout),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(UsageError::RequestFailed),
    }
}

#[cfg(test)]
fn run_serialized_operation<F>(
    in_flight: Arc<AtomicBool>,
    deadline: Instant,
    operation: F,
) -> Result<CodexUsage, UsageError>
where
    F: FnOnce() -> Result<CodexUsage, UsageError> + Send + 'static,
{
    if in_flight.swap(true, Ordering::AcqRel) {
        return Err(UsageError::RpcOverloaded);
    }
    run_bounded_operation(deadline, move || {
        let _reset = InFlightReset::new(in_flight);
        operation()
    })
}

struct InFlightReset(Arc<InFlightResetInner>);

impl InFlightReset {
    fn new(in_flight: Arc<AtomicBool>) -> Self {
        Self(Arc::new(InFlightResetInner(in_flight)))
    }
}

impl Clone for InFlightReset {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

struct InFlightResetInner(Arc<AtomicBool>);

impl Drop for InFlightResetInner {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

trait JsonlTransport {
    fn write_line(&mut self, line: &str) -> Result<(), TransportError>;
    fn read_line(&mut self) -> Result<Option<String>, TransportError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransportError {
    Failed,
    Invalid,
}

struct ProcessJsonlTransport {
    transport: ChildTransport,
}

impl JsonlTransport for ProcessJsonlTransport {
    fn write_line(&mut self, line: &str) -> Result<(), TransportError> {
        self.transport
            .write_line(line)
            .map_err(|_| TransportError::Failed)
    }

    fn read_line(&mut self) -> Result<Option<String>, TransportError> {
        self.transport.read_line().map_err(|error| match error {
            FrameReadError::Io => TransportError::Failed,
            FrameReadError::Invalid => TransportError::Invalid,
        })
    }
}

#[derive(Serialize)]
struct Request<'a, P: Serialize> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    method: &'a str,
    params: P,
}

#[derive(Serialize)]
struct NoParamsRequest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    method: &'a str,
}

#[derive(Deserialize)]
struct ResponseHeader {
    id: Option<u64>,
    error: Option<RpcError>,
}

#[derive(Deserialize)]
struct RpcError {
    code: i64,
}

#[derive(Deserialize)]
struct ResultEnvelope<T> {
    result: T,
}

#[derive(Deserialize)]
struct AccountResult {
    account: Option<AccountDto>,
}

#[derive(Deserialize)]
struct AccountDto {
    #[serde(rename = "type")]
    account_type: String,
    email: Option<String>,
}

#[derive(Deserialize)]
struct RateLimitsResult {
    #[serde(rename = "rateLimits")]
    rate_limits: RateLimitDto,
    /// Reset credit reset information. Older CLI versions may not provide this field.
    #[serde(rename = "rateLimitResetCredits", default)]
    reset_credits: Option<ResetCreditsDto>,
}

#[derive(Deserialize)]
struct RateLimitDto {
    primary: Option<UsageWindowDto>,
    secondary: Option<UsageWindowDto>,
}

/// The top-level structure for a reset credit response.
#[derive(Deserialize)]
struct ResetCreditsDto {
    /// The number of available reset credits.
    #[serde(rename = "availableCount", default)]
    available_count: u32,
    /// A list of individual reset credits. Used only for expiration time verification.
    #[serde(default)]
    credits: Option<Vec<CreditDto>>,
}

/// A single reset credit item. Extracts only the expiration time needed for display.
#[derive(Deserialize)]
struct CreditDto {
    /// The expiration time, passed as a UNIX epoch second or RFC 3339 UTC string.
    #[serde(rename = "expiresAt")]
    expires_at: Option<ResetCreditExpiryDto>,
}

#[derive(Deserialize)]
struct TokenUsageResult {
    #[serde(rename = "dailyUsageBuckets", default)]
    daily_usage_buckets: Option<Vec<TokenUsageBucketDto>>,
}

#[derive(Deserialize)]
struct TokenUsageBucketDto {
    #[serde(rename = "startDate")]
    start_date: String,
    tokens: i64,
}

/// Represents the expiration time visualization for app-server versions.
///
/// Stores only Unix epoch seconds and RFC 3339 UTC strings, rejecting any other JSON format for
/// safety.
#[derive(Deserialize)]
#[serde(untagged)]
enum ResetCreditExpiryDto {
    UnixSeconds(i64),
    Rfc3339Utc(String),
}

#[derive(Deserialize)]
struct UsageWindowDto {
    #[serde(rename = "usedPercent")]
    used_percent: f64,
    #[serde(rename = "windowDurationMins")]
    window_duration_mins: Option<u64>,
    #[serde(rename = "resetsAt")]
    resets_at: Option<i64>,
}

#[cfg(test)]
fn run_jsonl_session<T: JsonlTransport>(
    transport: &mut T,
    allow_auth_refresh: bool,
    timeout: Duration,
) -> Result<CodexUsage, UsageError> {
    run_jsonl_session_until(transport, allow_auth_refresh, Instant::now() + timeout)
}

fn run_jsonl_session_until<T: JsonlTransport>(
    transport: &mut T,
    allow_auth_refresh: bool,
    deadline: Instant,
) -> Result<CodexUsage, UsageError> {
    let mut next_id = 1;
    initialize_session(transport, next_id, deadline)?;
    next_id += 1;
    let mut account =
        read_account(transport, next_id, false, deadline)?.ok_or(UsageError::NotLoggedIn)?;

    next_id += 1;
    let usage = match read_rate_limits(transport, next_id, deadline) {
        Ok(usage) => usage,
        Err(UsageError::RequestFailed) if allow_auth_refresh => {
            next_id += 1;
            account = read_account(transport, next_id, true, deadline)?
                .ok_or(UsageError::AuthenticationExpired)?;
            next_id += 1;
            read_rate_limits(transport, next_id, deadline)?
        }
        Err(error) => return Err(error),
    };
    next_id += 1;
    let daily_token_usage =
        read_daily_token_usage(transport, next_id, deadline).unwrap_or_default();
    Ok(CodexUsage {
        account_email: if account.account_type == "chatgpt" {
            account.email.and_then(crate::AccountEmail::new)
        } else {
            None
        },
        daily_token_usage,
        ..usage
    })
}

fn initialize_session<T: JsonlTransport>(
    transport: &mut T,
    id: u64,
    deadline: Instant,
) -> Result<(), UsageError> {
    let initialize = Request {
        id: Some(id),
        method: "initialize",
        params: InitializeParams {
            client_info: ClientInfo {
                name: CLIENT_NAME,
                title: CLIENT_TITLE,
                version: env!("CARGO_PKG_VERSION"),
            },
        },
    };
    send_request(transport, &initialize, deadline)?;
    receive_result::<_, serde::de::IgnoredAny>(transport, id, deadline)?;
    send_notification(transport, "initialized", EmptyParams {}, deadline)?;
    Ok(())
}

#[derive(Serialize)]
struct ClientInfo<'a> {
    name: &'a str,
    title: &'a str,
    version: &'a str,
}

#[derive(Serialize)]
struct InitializeParams<'a> {
    #[serde(rename = "clientInfo")]
    client_info: ClientInfo<'a>,
}

#[derive(Serialize)]
struct EmptyParams {}

#[derive(Serialize)]
struct AccountParams {
    #[serde(rename = "refreshToken")]
    refresh_token: bool,
}

#[derive(Serialize)]
struct ChatGptLoginParams {
    #[serde(rename = "type")]
    login_type: &'static str,
}

#[derive(Deserialize)]
struct ChatGptLoginResult {
    #[serde(rename = "type")]
    login_type: String,
    #[serde(rename = "loginId")]
    login_id: String,
    #[serde(rename = "authUrl")]
    auth_url: String,
}

#[derive(Deserialize)]
struct LoginCompletedNotification {
    method: String,
    params: LoginCompletedParams,
}

#[derive(Deserialize)]
struct LoginCompletedParams {
    #[serde(rename = "loginId")]
    login_id: String,
    success: bool,
}

fn login_with_chatgpt_until<T: JsonlTransport, F>(
    transport: &mut T,
    deadline: Instant,
    open_browser: F,
) -> Result<bool, UsageError>
where
    F: FnOnce(&str) -> std::io::Result<()>,
{
    let mut next_id = 1;
    initialize_session(transport, next_id, deadline)?;
    next_id += 1;
    send_request(
        transport,
        &Request {
            id: Some(next_id),
            method: "account/login/start",
            params: ChatGptLoginParams {
                login_type: "chatgpt",
            },
        },
        deadline,
    )?;
    let login = receive_result::<_, ChatGptLoginResult>(transport, next_id, deadline)?;
    if login.login_type != "chatgpt" || login.login_id.is_empty() || login.auth_url.is_empty() {
        return Err(UsageError::InvalidResponse);
    }
    open_browser(&login.auth_url).map_err(|_| UsageError::RequestFailed)?;
    wait_for_login_completion(transport, &login.login_id, deadline)
}

fn logout_until<T: JsonlTransport>(transport: &mut T, deadline: Instant) -> Result<(), UsageError> {
    initialize_session(transport, 1, deadline)?;
    send_request(
        transport,
        &Request {
            id: Some(2),
            method: "account/logout",
            params: EmptyParams {},
        },
        deadline,
    )?;
    receive_result::<_, serde::de::IgnoredAny>(transport, 2, deadline).map(|_| ())
}

fn wait_for_login_completion<T: JsonlTransport>(
    transport: &mut T,
    login_id: &str,
    deadline: Instant,
) -> Result<bool, UsageError> {
    loop {
        check_deadline(deadline)?;
        let Some(line) = transport.read_line().map_err(map_transport_error)? else {
            return Err(UsageError::InvalidResponse);
        };
        if line.len() >= MAX_JSONL_FRAME_BYTES {
            return Err(UsageError::InvalidResponse);
        }
        let Ok(notification) = serde_json::from_str::<LoginCompletedNotification>(&line) else {
            continue;
        };
        if notification.method == "account/login/completed"
            && notification.params.login_id == login_id
        {
            return Ok(notification.params.success);
        }
    }
}

fn read_account<T: JsonlTransport>(
    transport: &mut T,
    id: u64,
    refresh_token: bool,
    deadline: Instant,
) -> Result<Option<AccountDto>, UsageError> {
    send_request(
        transport,
        &Request {
            id: Some(id),
            method: "account/read",
            params: AccountParams { refresh_token },
        },
        deadline,
    )?;
    let account = receive_result::<_, AccountResult>(transport, id, deadline)?.account;
    match account {
        None => Ok(None),
        Some(account) if account.account_type.is_empty() => Err(UsageError::InvalidResponse),
        Some(account) => Ok(Some(account)),
    }
}

fn read_rate_limits<T: JsonlTransport>(
    transport: &mut T,
    id: u64,
    deadline: Instant,
) -> Result<CodexUsage, UsageError> {
    send_request(
        transport,
        &NoParamsRequest {
            id: Some(id),
            method: "account/rateLimits/read",
        },
        deadline,
    )?;
    let RateLimitsResult {
        rate_limits: dto,
        reset_credits,
    } = receive_result::<_, RateLimitsResult>(transport, id, deadline)?;
    let primary = dto
        .primary
        .map(|window| into_usage_window(window, WindowKind::Primary))
        .transpose()?;
    let secondary = dto
        .secondary
        .map(|window| into_usage_window(window, WindowKind::Secondary))
        .transpose()?;
    if primary.is_none() && secondary.is_none() {
        return Err(UsageError::RateLimitUnavailable);
    }
    Ok(CodexUsage {
        primary,
        account_email: None,
        secondary,
        reset_credits: reset_credits.and_then(into_reset_credits),
        fetched_at: SystemTime::now(),
        daily_token_usage: Vec::new(),
    })
}

fn read_daily_token_usage<T: JsonlTransport>(
    transport: &mut T,
    id: u64,
    deadline: Instant,
) -> Result<Vec<DailyTokenUsage>, UsageError> {
    send_request(
        transport,
        &NoParamsRequest {
            id: Some(id),
            method: "account/usage/read",
        },
        deadline,
    )?;
    let result = receive_result::<_, TokenUsageResult>(transport, id, deadline)?;
    Ok(normalize_daily_token_usage(
        result.daily_usage_buckets.unwrap_or_default(),
    ))
}

fn normalize_daily_token_usage(buckets: Vec<TokenUsageBucketDto>) -> Vec<DailyTokenUsage> {
    let mut by_date: BTreeMap<String, u64> = BTreeMap::new();
    for bucket in buckets {
        if bucket.start_date.is_empty()
            || bucket.start_date.len() > 64
            || bucket.start_date.chars().any(char::is_control)
            || bucket.tokens < 0
        {
            continue;
        }
        let tokens = u64::try_from(bucket.tokens).unwrap_or_default();
        by_date
            .entry(bucket.start_date)
            .and_modify(|total| *total = total.saturating_add(tokens))
            .or_insert(tokens);
    }
    let mut recent = by_date
        .into_iter()
        .rev()
        .take(MAX_DAILY_TOKEN_USAGE_DAYS)
        .collect::<Vec<_>>();
    recent.reverse();
    recent
        .into_iter()
        .map(|(start_date, tokens)| DailyTokenUsage::new(start_date, tokens))
        .collect()
}

fn into_usage_window(dto: UsageWindowDto, kind: WindowKind) -> Result<UsageWindow, UsageError> {
    let resets_at = dto
        .resets_at
        .filter(|seconds| *seconds >= 0)
        .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64)));
    UsageWindow::new(kind, dto.used_percent, dto.window_duration_mins, resets_at)
}

/// Convert the reset credit DTO into the domain model.
///
/// Preserves the count of reset credits even if it's 0, and retains only the earliest expiration
/// time among the held reset credits. Ignores negative or invalid values.
fn into_reset_credits(dto: ResetCreditsDto) -> Option<ResetCredits> {
    let nearest_expiry = dto
        .credits
        .unwrap_or_default()
        .into_iter()
        .filter_map(|credit| credit.expires_at)
        .filter_map(reset_credit_expiry_time)
        .min();
    Some(ResetCredits {
        available_count: dto.available_count,
        nearest_expiry,
    })
}

/// Converts the reset credit expiry time to a `SystemTime` .
///
/// Only Unix timestamps and `YYYY-MM-DDTHH:MM:SS[.fraction]Z` format are allowed. Invalid dates,
/// non-UTC offsets, and Unix epoch values before the epoch are handled as `None` to prevent
/// display.
fn reset_credit_expiry_time(value: ResetCreditExpiryDto) -> Option<SystemTime> {
    match value {
        ResetCreditExpiryDto::UnixSeconds(seconds) if seconds >= 0 => {
            UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))
        }
        ResetCreditExpiryDto::Rfc3339Utc(value) => parse_rfc3339_utc_seconds(&value)
            .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds))),
        ResetCreditExpiryDto::UnixSeconds(_) => None,
    }
}

/// Converts the RFC 3339 UTC time to Unix epoch seconds.
///
/// Handles only fixed UTC formats for the reset credit expiry time, returning `None` for time zone
/// offsets, leap year errors, or calendar values outside the range.
fn parse_rfc3339_utc_seconds(value: &str) -> Option<u64> {
    let (date, time) = value.strip_suffix('Z')?.split_once('T')?;
    let mut date = date.split('-');
    let year = date.next()?.parse::<i64>().ok()?;
    let month = date.next()?.parse::<u32>().ok()?;
    let day = date.next()?.parse::<u32>().ok()?;
    if date.next().is_some() || !(1970..=9_999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let mut time = time.split(':');
    let hour = time.next()?.parse::<u64>().ok()?;
    let minute = time.next()?.parse::<u64>().ok()?;
    let second = time.next()?.split('.').next()?.parse::<u64>().ok()?;
    if time.next().is_some()
        || hour >= 24
        || minute >= 60
        || second >= 60
        || day == 0
        || day > days_in_month(year, month)
    {
        return None;
    }

    let days = (1970..year)
        .try_fold(0_u64, |total, current| {
            total.checked_add(days_in_year(current))
        })?
        .checked_add((1..month).try_fold(0_u64, |total, current| {
            total.checked_add(u64::from(days_in_month(year, current)))
        })?)?
        .checked_add(u64::from(day - 1))?;
    days.checked_mul(24)?
        .checked_add(hour)?
        .checked_mul(60)?
        .checked_add(minute)?
        .checked_mul(60)?
        .checked_add(second)
}

/// Returns the number of days in a given year.
fn days_in_year(year: i64) -> u64 {
    if is_leap_year(year) {
        366
    } else {
        365
    }
}

/// Returns the number of days in a given year and month.
fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Returns whether a given year is a leap year.
fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn send_request<T: JsonlTransport, P: Serialize>(
    transport: &mut T,
    request: &P,
    deadline: Instant,
) -> Result<(), UsageError> {
    check_deadline(deadline)?;
    let request = serde_json::to_string(request).map_err(|_| UsageError::RequestFailed)?;
    transport.write_line(&request).map_err(map_transport_error)
}

fn send_notification<T: JsonlTransport, P: Serialize>(
    transport: &mut T,
    method: &str,
    params: P,
    deadline: Instant,
) -> Result<(), UsageError> {
    send_request(
        transport,
        &Request {
            id: None,
            method,
            params,
        },
        deadline,
    )
}

fn receive_result<T: JsonlTransport, R: for<'de> Deserialize<'de>>(
    transport: &mut T,
    expected_id: u64,
    deadline: Instant,
) -> Result<R, UsageError> {
    loop {
        check_deadline(deadline)?;
        let Some(line) = transport.read_line().map_err(map_transport_error)? else {
            return Err(UsageError::InvalidResponse);
        };
        if line.len() >= MAX_JSONL_FRAME_BYTES {
            return Err(UsageError::InvalidResponse);
        }
        check_deadline(deadline)?;
        let header: ResponseHeader =
            serde_json::from_str(&line).map_err(|_| UsageError::InvalidResponse)?;
        if header.id != Some(expected_id) {
            continue;
        }
        if let Some(error) = header.error {
            return Err(map_rpc_error(error.code));
        }
        return serde_json::from_str::<ResultEnvelope<R>>(&line)
            .map(|response| response.result)
            .map_err(|_| UsageError::InvalidResponse);
    }
}

fn check_deadline(deadline: Instant) -> Result<(), UsageError> {
    if Instant::now() >= deadline {
        Err(UsageError::RpcTimeout)
    } else {
        Ok(())
    }
}

fn map_transport_error(error: TransportError) -> UsageError {
    match error {
        TransportError::Failed => UsageError::RequestFailed,
        TransportError::Invalid => UsageError::InvalidResponse,
    }
}

fn map_rpc_error(code: i64) -> UsageError {
    match code {
        -32601 => UsageError::UnsupportedCli,
        -32001 => UsageError::RpcOverloaded,
        _ => UsageError::RequestFailed,
    }
}

#[cfg(test)]
struct ScriptedTransport {
    responses: VecDeque<Result<String, TransportError>>,
    requests: Vec<String>,
}

#[cfg(test)]
impl ScriptedTransport {
    fn new<const N: usize>(responses: [&str; N]) -> Self {
        Self {
            responses: responses
                .into_iter()
                .map(|line| Ok(line.to_owned()))
                .collect(),
            requests: Vec::new(),
        }
    }

    fn ready_and_logged_in(rate_limits: &str) -> Self {
        Self::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt"}}}"#,
            &format!(r#"{{"jsonrpc":"2.0","id":3,"result":{{"rateLimits":{rate_limits}}}}}"#),
        ])
    }

    fn requests(&self) -> &[String] {
        &self.requests
    }
}

#[cfg(test)]
impl JsonlTransport for ScriptedTransport {
    fn write_line(&mut self, line: &str) -> Result<(), TransportError> {
        self.requests.push(line.to_owned());
        Ok(())
    }

    fn read_line(&mut self) -> Result<Option<String>, TransportError> {
        self.responses.pop_front().transpose()
    }
}

#[cfg(test)]
struct DelayedRateLimitTransport {
    responses: VecDeque<String>,
    reads: usize,
}

#[cfg(test)]
impl DelayedRateLimitTransport {
    fn new() -> Self {
        Self {
            responses: [
                r#"{"id":1,"result":{}}"#,
                r#"{"id":2,"result":{"account":{"type":"chatgpt"}}}"#,
                r#"{"id":3,"result":{"rateLimits":{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}}}"#,
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            reads: 0,
        }
    }
}

#[cfg(test)]
impl JsonlTransport for DelayedRateLimitTransport {
    fn write_line(&mut self, _line: &str) -> Result<(), TransportError> {
        Ok(())
    }

    fn read_line(&mut self) -> Result<Option<String>, TransportError> {
        self.reads += 1;
        if self.reads == 3 {
            thread::sleep(Duration::from_millis(10));
        }
        Ok(self.responses.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{atomic::AtomicBool, Arc},
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use super::{
        login_with_chatgpt_until, logout_until, run_bounded_operation, run_jsonl_session,
        run_serialized_operation, DelayedRateLimitTransport, ScriptedTransport,
        MAX_JSONL_FRAME_BYTES,
    };
    use crate::{CodexUsage, ResetCredits, UsageError};

    const INITIALIZE_REQUEST: &str = concat!(
        r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"codex_usage_monitor","title":"Codex Usage Monitor","version":""#,
        env!("CARGO_PKG_VERSION"),
        r#""}}}"#
    );

    #[test]
    fn logout_initializes_then_sends_account_logout() {
        let mut transport = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{}}"#,
        ]);

        logout_until(&mut transport, Instant::now() + Duration::from_secs(1)).unwrap();

        assert_eq!(
            transport.requests()[2],
            r#"{"id":2,"method":"account/logout","params":{}}"#
        );
    }

    #[test]
    fn operation_cancellation_is_clone_shared() {
        let cancellation = super::OperationCancellation::default();
        let observer = cancellation.clone();

        cancellation.cancel();

        assert!(observer.is_cancelled());
    }

    #[test]
    fn pre_cancelled_profile_operation_releases_the_single_flight_gate() {
        let provider = super::AppServerUsageProvider::new();
        let provider: &dyn super::ProfileAccountProvider = &provider;
        let profile = crate::ProfileExecutionContext::system();

        for _ in 0..2 {
            let cancellation = super::OperationCancellation::default();
            cancellation.cancel();
            assert_eq!(
                provider.fetch_profile(&profile, false, cancellation),
                Err(UsageError::RequestFailed)
            );
        }
    }

    #[test]
    fn session_keeps_only_a_valid_chatgpt_email_and_redacts_debug_output() {
        for (account, expected) in [
            (
                r#"{"type":"chatgpt","email":"work@example.invalid","id":"never retain","accessToken":"never retain"}"#,
                Some("work@example.invalid"),
            ),
            (r#"{"type":"chatgpt"}"#, None),
            (r#"{"type":"chatgpt","email":null}"#, None),
            (r#"{"type":"chatgpt","email":"not an email"}"#, None),
            (r#"{"type":"chatgpt","email":"a@example.invalid\n"}"#, None),
            (r#"{"type":"apiKey","email":"work@example.invalid"}"#, None),
        ] {
            let response = format!(r#"{{"id":2,"result":{{"account":{account}}}}}"#);
            let mut transport = ScriptedTransport::new([
                r#"{"id":1,"result":{}}"#,
                &response,
                r#"{"id":3,"result":{"rateLimits":{"primary":{"usedPercent":25},"secondary":null}}}"#,
            ]);
            let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();
            assert_eq!(
                usage
                    .account_email
                    .as_ref()
                    .map(crate::AccountEmail::as_str),
                expected
            );
            assert!(!format!("{usage:?}").contains("example.invalid"));
            assert!(!format!("{usage:?}").contains("never retain"));
        }
    }

    #[test]
    fn session_ignores_sensitive_extra_fields_and_interleaved_notifications() {
        let mut transport = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"codex"},"accessToken":"never retain"}}"#,
            r#"{"jsonrpc":"2.0","method":"codex/event","params":{"refreshToken":"never retain"}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt","email":"never retain","id":"never retain"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"result":{"rateLimits":{"primary":{"usedPercent":125.5,"windowDurationMins":300,"resetsAt":1700000000,"accessToken":"never retain"},"secondary":{"usedPercent":25.0,"windowDurationMins":10080,"resetsAt":1700003600,"refreshToken":"never retain"}}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"result":{"summary":{},"dailyUsageBuckets":[{"startDate":"2026-08-18","tokens":12345,"accessToken":"never retain"}]}}"#,
        ]);

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(usage.primary.unwrap().used_percent, 125.5);
        assert_eq!(usage.secondary.unwrap().window_duration_mins, Some(10_080));
        assert!(
            usage
                .fetched_at
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                > 0
        );
        assert_eq!(
            transport.requests(),
            [
                INITIALIZE_REQUEST,
                r#"{"method":"initialized","params":{}}"#,
                r#"{"id":2,"method":"account/read","params":{"refreshToken":false}}"#,
                r#"{"id":3,"method":"account/rateLimits/read"}"#,
                r#"{"id":4,"method":"account/usage/read"}"#,
            ]
        );
    }

    #[test]
    fn session_parses_daily_token_buckets_and_keeps_the_latest_fourteen_days() {
        let mut buckets = String::new();
        for day in 1..=16 {
            if day > 1 {
                buckets.push(',');
            }
            buckets.push_str(&format!(
                r#"{{"startDate":"2026-08-{day:02}","tokens":{day}}}"#
            ));
        }
        let token_response = format!(
            r#"{{"id":4,"result":{{"summary":{{}},"dailyUsageBuckets":[{}]}}}}"#,
            buckets
        );
        let mut transport = ScriptedTransport::new([
            r#"{"id":1,"result":{}}"#,
            r#"{"id":2,"result":{"account":{"type":"chatgpt"}}}"#,
            r#"{"id":3,"result":{"rateLimits":{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}}}"#,
            token_response.as_str(),
        ]);

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(usage.daily_token_usage.len(), 14);
        assert_eq!(usage.daily_token_usage[0].start_date, "2026-08-03");
        assert_eq!(usage.daily_token_usage[0].tokens, 3);
        assert_eq!(usage.daily_token_usage[13].start_date, "2026-08-16");
        assert_eq!(usage.daily_token_usage[13].tokens, 16);
    }

    #[test]
    fn daily_token_normalization_merges_duplicates_and_discards_invalid_buckets() {
        let daily = super::normalize_daily_token_usage(vec![
            super::TokenUsageBucketDto {
                start_date: "2026-08-18".to_owned(),
                tokens: 10,
            },
            super::TokenUsageBucketDto {
                start_date: "2026-08-18".to_owned(),
                tokens: 5,
            },
            super::TokenUsageBucketDto {
                start_date: "2026-08-17".to_owned(),
                tokens: -1,
            },
            super::TokenUsageBucketDto {
                start_date: "2026-08-16\n".to_owned(),
                tokens: 99,
            },
        ]);

        assert_eq!(daily.len(), 1);
        assert_eq!(daily[0].start_date, "2026-08-18");
        assert_eq!(daily[0].tokens, 15);
    }

    #[test]
    fn session_accepts_primary_or_secondary_alone_and_rejects_both_null() {
        let mut primary_only = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}"#,
        );
        let usage = run_jsonl_session(&mut primary_only, false, Duration::from_secs(1)).unwrap();
        assert!(usage.primary.is_some());
        assert!(usage.secondary.is_none());

        let mut secondary_only = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":null,"secondary":{"usedPercent":2.0,"windowDurationMins":120,"resetsAt":2}}"#,
        );
        let usage = run_jsonl_session(&mut secondary_only, false, Duration::from_secs(1)).unwrap();
        assert!(usage.primary.is_none());
        assert!(usage.secondary.is_some());

        let mut neither =
            ScriptedTransport::ready_and_logged_in(r#"{"primary":null,"secondary":null}"#);
        assert_eq!(
            run_jsonl_session(&mut neither, false, Duration::from_secs(1)),
            Err(UsageError::RateLimitUnavailable)
        );
    }

    #[test]
    fn session_rejects_invalid_percent_but_preserves_window_on_invalid_timestamp() {
        let mut invalid_percent = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":-1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}"#,
        );
        assert_eq!(
            run_jsonl_session(&mut invalid_percent, false, Duration::from_secs(1)),
            Err(UsageError::InvalidResponse)
        );

        let mut invalid_timestamp = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":-1},"secondary":null}"#,
        );
        let usage =
            run_jsonl_session(&mut invalid_timestamp, false, Duration::from_secs(1)).unwrap();
        assert_eq!(usage.primary.unwrap().resets_at, None);
    }

    #[test]
    fn session_maps_malformed_json_eof_login_and_rpc_errors() {
        let mut malformed = ScriptedTransport::new(["not json"]);
        assert_eq!(
            run_jsonl_session(&mut malformed, false, Duration::from_secs(1)),
            Err(UsageError::InvalidResponse)
        );

        let mut eof = ScriptedTransport::new([] as [&str; 0]);
        assert_eq!(
            run_jsonl_session(&mut eof, false, Duration::from_secs(1)),
            Err(UsageError::InvalidResponse)
        );

        let mut missing_login = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"account":null}}"#,
        ]);
        assert_eq!(
            run_jsonl_session(&mut missing_login, false, Duration::from_secs(1)),
            Err(UsageError::NotLoggedIn)
        );

        let mut method_missing =
            ScriptedTransport::new([r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601}}"#]);
        assert_eq!(
            run_jsonl_session(&mut method_missing, false, Duration::from_secs(1)),
            Err(UsageError::UnsupportedCli)
        );

        let mut overloaded =
            ScriptedTransport::new([r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32001}}"#]);
        assert_eq!(
            run_jsonl_session(&mut overloaded, false, Duration::from_secs(1)),
            Err(UsageError::RpcOverloaded)
        );
    }

    #[test]
    fn session_rejects_an_account_without_a_string_type_before_rate_limit_call() {
        let mut transport = ScriptedTransport::new([
            r#"{"id":1,"result":{}}"#,
            r#"{"id":2,"result":{"account":{"type":42}}}"#,
        ]);

        assert_eq!(
            run_jsonl_session(&mut transport, false, Duration::from_secs(1)),
            Err(UsageError::InvalidResponse)
        );
        assert_eq!(
            transport.requests(),
            [
                INITIALIZE_REQUEST,
                r#"{"method":"initialized","params":{}}"#,
                r#"{"id":2,"method":"account/read","params":{"refreshToken":false}}"#,
            ]
        );
    }

    #[test]
    fn chatgpt_login_opens_the_returned_url_and_waits_for_completion() {
        let mut transport = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"type":"chatgpt","loginId":"login-1","authUrl":"https://chatgpt.com/auth/login?state=opaque"}}"#,
            r#"{"jsonrpc":"2.0","method":"account/login/completed","params":{"loginId":"login-1","success":true,"error":null}}"#,
        ]);
        let mut opened_url = None;

        let completed = login_with_chatgpt_until(
            &mut transport,
            Instant::now() + Duration::from_secs(1),
            |url| {
                opened_url = Some(url.to_owned());
                Ok(())
            },
        )
        .unwrap();

        assert!(completed);
        assert_eq!(
            opened_url.as_deref(),
            Some("https://chatgpt.com/auth/login?state=opaque")
        );
        assert_eq!(
            transport.requests(),
            [
                INITIALIZE_REQUEST,
                r#"{"method":"initialized","params":{}}"#,
                r#"{"id":2,"method":"account/login/start","params":{"type":"chatgpt"}}"#,
            ]
        );
    }

    #[test]
    fn session_rejects_an_account_with_an_empty_or_missing_type() {
        for response in [
            r#"{"id":2,"result":{"account":{"type":""}}}"#,
            r#"{"id":2,"result":{"account":{}}}"#,
        ] {
            let mut transport = ScriptedTransport::new([r#"{"id":1,"result":{}}"#, response]);
            assert_eq!(
                run_jsonl_session(&mut transport, false, Duration::from_secs(1)),
                Err(UsageError::InvalidResponse)
            );
        }
    }

    #[test]
    fn session_times_out_when_a_real_transport_read_crosses_the_deadline() {
        let mut transport = DelayedRateLimitTransport::new();

        assert_eq!(
            run_jsonl_session(&mut transport, false, Duration::from_millis(1)),
            Err(UsageError::RpcTimeout)
        );
    }

    #[test]
    fn bounded_operation_returns_before_a_blocking_pre_rpc_step_finishes() {
        let started = Instant::now();
        let result = run_bounded_operation(Instant::now() + Duration::from_millis(10), || {
            thread::sleep(Duration::from_millis(100));
            Err(UsageError::RequestFailed)
        });

        assert_eq!(result, Err(UsageError::RpcTimeout));
        assert!(started.elapsed() < Duration::from_millis(60));
    }

    #[test]
    fn serialized_bounded_operation_rejects_in_flight_work_and_resets_after_completion() {
        let in_flight = Arc::new(AtomicBool::new(false));
        let first = run_serialized_operation(
            in_flight.clone(),
            Instant::now() + Duration::from_millis(10),
            || {
                thread::sleep(Duration::from_millis(30));
                Err(UsageError::RequestFailed)
            },
        );
        assert_eq!(first, Err(UsageError::RpcTimeout));
        assert_eq!(
            run_serialized_operation(
                in_flight.clone(),
                Instant::now() + Duration::from_millis(10),
                || unreachable!()
            ),
            Err(UsageError::RpcOverloaded)
        );
        thread::sleep(Duration::from_millis(40));
        assert_eq!(
            run_serialized_operation(in_flight, Instant::now() + Duration::from_secs(1), || {
                Ok(CodexUsage {
                    account_email: None,
                    primary: None,
                    secondary: None,
                    reset_credits: None,
                    fetched_at: SystemTime::now(),
                    daily_token_usage: Vec::new(),
                })
            })
            .map(|_| ()),
            Ok(())
        );
    }

    #[test]
    fn session_rejects_oversized_and_unterminated_jsonl_frames() {
        for line in [
            "x".repeat(MAX_JSONL_FRAME_BYTES + 1),
            "x".repeat(MAX_JSONL_FRAME_BYTES),
        ] {
            let mut transport = ScriptedTransport::new([line.as_str()]);
            assert_eq!(
                run_jsonl_session(&mut transport, false, Duration::from_secs(1)),
                Err(UsageError::InvalidResponse)
            );
        }
    }

    #[test]
    fn rate_limit_method_errors_and_malformed_results_do_not_trigger_refresh() {
        let cases = [
            (
                r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32601}}"#,
                UsageError::UnsupportedCli,
            ),
            (
                r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32001}}"#,
                UsageError::RpcOverloaded,
            ),
            ("not json", UsageError::InvalidResponse),
        ];
        for (rate_limit_response, expected) in cases {
            let mut transport = ScriptedTransport::new([
                r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
                r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt"}}}"#,
                rate_limit_response,
            ]);

            assert_eq!(
                run_jsonl_session(&mut transport, true, Duration::from_secs(1)),
                Err(expected)
            );
            assert_eq!(
                transport.requests(),
                [
                    INITIALIZE_REQUEST,
                    r#"{"method":"initialized","params":{}}"#,
                    r#"{"id":2,"method":"account/read","params":{"refreshToken":false}}"#,
                    r#"{"id":3,"method":"account/rateLimits/read"}"#,
                ]
            );
        }
    }

    #[test]
    fn session_forces_one_refresh_then_retries_rate_limits_once() {
        let mut transport = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt","email":"old@example.invalid"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32099}}"#,
            r#"{"jsonrpc":"2.0","id":4,"result":{"account":{"type":"chatgpt","email":"new@example.invalid"}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"result":{"rateLimits":{"primary":{"usedPercent":9.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}}}"#,
        ]);

        let usage = run_jsonl_session(&mut transport, true, Duration::from_secs(1)).unwrap();

        assert_eq!(usage.primary.unwrap().used_percent, 9.0);
        assert_eq!(usage.account_email.unwrap().as_str(), "new@example.invalid");
        assert_eq!(
            transport.requests(),
            [
                INITIALIZE_REQUEST,
                r#"{"method":"initialized","params":{}}"#,
                r#"{"id":2,"method":"account/read","params":{"refreshToken":false}}"#,
                r#"{"id":3,"method":"account/rateLimits/read"}"#,
                r#"{"id":4,"method":"account/read","params":{"refreshToken":true}}"#,
                r#"{"id":5,"method":"account/rateLimits/read"}"#,
                r#"{"id":6,"method":"account/usage/read"}"#,
            ]
        );
    }

    #[test]
    fn session_parses_reset_credits_from_rate_limits_response() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":2,"credits":[{"expiresAt":100},{"expiresAt":50}]}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        let credits = usage.reset_credits.expect("reset credits parsed");
        assert_eq!(credits.available_count, 2);
        assert_eq!(
            credits.nearest_expiry,
            Some(UNIX_EPOCH + Duration::from_secs(50))
        );
    }

    #[test]
    fn session_parses_rfc3339_reset_credit_expiry_without_rejecting_rate_limits() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":1,"credits":[{"expiresAt":"1970-01-01T00:00:01Z"}]}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(
            usage.reset_credits,
            Some(ResetCredits {
                available_count: 1,
                nearest_expiry: Some(UNIX_EPOCH + Duration::from_secs(1)),
            })
        );
    }

    #[test]
    fn session_ignores_malformed_rfc3339_reset_credit_expiry() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":1,"credits":[{"expiresAt":"invalid"}]}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(
            usage.reset_credits,
            Some(ResetCredits {
                available_count: 1,
                nearest_expiry: None,
            })
        );
    }

    #[test]
    fn session_treats_missing_reset_credits_as_none() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(usage.primary.unwrap().used_percent, 1.0);
        assert_eq!(usage.reset_credits, None);
    }

    #[test]
    fn session_preserves_zero_available_reset_credit_count() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":0,"credits":[]}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(
            usage.reset_credits,
            Some(ResetCredits {
                available_count: 0,
                nearest_expiry: None,
            })
        );
    }

    #[test]
    fn session_keeps_reset_credit_count_when_expiry_details_are_null() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":1,"credits":null}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(
            usage.reset_credits,
            Some(ResetCredits {
                available_count: 1,
                nearest_expiry: None,
            })
        );
    }

    #[test]
    fn session_ignores_negative_and_missing_expiry_in_reset_credits() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":1,"credits":[{"expiresAt":-5},{},{"expiresAt":200}]}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        let credits = usage.reset_credits.expect("reset credits parsed");
        assert_eq!(credits.available_count, 1);
        assert_eq!(
            credits.nearest_expiry,
            Some(UNIX_EPOCH + Duration::from_secs(200))
        );
    }

    #[test]
    fn session_ignores_a_response_with_an_unexpected_numeric_id() {
        let mut transport = ScriptedTransport::new([
            r#"{"id":99,"result":{"account":{"type":"other"}}}"#,
            r#"{"id":1,"result":{}}"#,
            r#"{"id":2,"result":{"account":{"type":"chatgpt"}}}"#,
            r#"{"id":3,"result":{"rateLimits":{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}}}"#,
        ]);

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(usage.primary.unwrap().used_percent, 1.0);
    }

    #[test]
    fn missing_account_after_forced_refresh_is_authentication_expired() {
        let mut transport = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32099}}"#,
            r#"{"jsonrpc":"2.0","id":4,"result":{"account":null}}"#,
        ]);

        assert_eq!(
            run_jsonl_session(&mut transport, true, Duration::from_secs(1)),
            Err(UsageError::AuthenticationExpired)
        );
    }
}
