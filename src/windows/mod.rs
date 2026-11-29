//! Defines the formatted UI boundary and platform implementation for Windows applications.

pub mod autostart;
pub mod design;
pub mod lifecycle;
pub mod native;
pub(crate) mod popup;
pub mod profile_dialog;
pub mod taskbar;
pub mod taskbar_widget;
pub(crate) mod theme;
pub(crate) mod time;
pub mod tray;
pub mod widget;

#[cfg(all(test, windows))]
pub(crate) mod test_render;

use crate::{
    AvailableUpdate, DailyTokenUsage, DailyUsage, Language, LanguagePreference, StartupView,
    TaskbarDisplayMode, UsageProfileId,
};

/// Identifies the immediate refresh menu.
pub const MENU_REFRESH: u16 = 100;
/// Identifies the menu with a 1-minute refresh interval.
pub const MENU_INTERVAL_1: u16 = 121;
/// Identifies the menu with a 5-minute refresh interval.
pub const MENU_INTERVAL_5: u16 = 125;
/// Identifies the menu with a 10-minute refresh interval.
pub const MENU_INTERVAL_10: u16 = 130;
/// Identifies the menu with a 15-minute refresh interval.
pub const MENU_INTERVAL_15: u16 = 135;
/// Identifies the menu with a 30-minute refresh interval.
pub const MENU_INTERVAL_30: u16 = 150;
/// Identifies the auto-start menu.
pub const MENU_AUTOSTART: u16 = 160;
/// Identifies the startup widget menu.
pub const MENU_STARTUP_WIDGET: u16 = 170;
/// Identifies the tray-exclusive startup menu.
pub const MENU_STARTUP_TRAY: u16 = 171;
/// Identifies the forced authentication refresh menu.
pub const MENU_AUTH_REFRESH: u16 = 180;
/// Identifies the ChatGPT login start menu.
pub const MENU_LOGIN: u16 = 182;
/// Identifies the automatic authentication refresh menu.
pub const MENU_AUTO_AUTH_REFRESH: u16 = 181;
/// Identifies the automatic language menu.
pub const MENU_LANGUAGE_AUTO: u16 = 200;
/// Identifies the Korean menu.
pub const MENU_LANGUAGE_KOREAN: u16 = 201;
/// Identifies the English menu.
pub const MENU_LANGUAGE_ENGLISH: u16 = 202;
/// Identifies the Spanish menu.
pub const MENU_LANGUAGE_SPANISH: u16 = 203;
/// Identifies the Brazilian Portuguese menu.
pub const MENU_LANGUAGE_PORTUGUESE_BRAZIL: u16 = 204;
/// Identifies the Indonesian menu.
pub const MENU_LANGUAGE_INDONESIAN: u16 = 205;
/// Identifies the Japanese menu.
pub const MENU_LANGUAGE_JAPANESE: u16 = 206;
/// Hindi menu identifier.
pub const MENU_LANGUAGE_HINDI: u16 = 207;
/// German menu identifier.
pub const MENU_LANGUAGE_GERMAN: u16 = 208;
/// French menu identifier.
pub const MENU_LANGUAGE_FRENCH: u16 = 209;
/// Vietnamese menu identifier.
pub const MENU_LANGUAGE_VIETNAMESE: u16 = 210;
/// Turkish menu identifier.
pub const MENU_LANGUAGE_TURKISH: u16 = 211;
/// Arabic menu identifier.
pub const MENU_LANGUAGE_ARABIC: u16 = 212;
/// Russian menu identifier.
pub const MENU_LANGUAGE_RUSSIAN: u16 = 213;
/// Diagnostics menu identifier.
pub const MENU_DIAGNOSTICS: u16 = 220;
/// Update check menu identifier.
pub const MENU_UPDATE_CHECK: u16 = 230;
/// Widget visibility toggle menu identifier.
pub const MENU_WIDGET_VISIBLE: u16 = 240;
/// Add usage profile menu identifier.
pub const MENU_ADD_USAGE_PROFILE: u16 = 260;
/// Manage usage profiles menu identifier.
pub const MENU_MANAGE_USAGE_PROFILES: u16 = 261;
/// Usage forecast toggle menu identifier.
pub const MENU_USAGE_FORECAST_TOGGLE: u16 = 270;
/// Usage forecast history clear menu identifier.
pub const MENU_USAGE_FORECAST_CLEAR_HISTORY: u16 = 271;
/// Usage forecast submenu identifier.
pub const MENU_USAGE_FORECAST: u16 = 272;
/// Show remaining limit toggle menu identifier.
pub const MENU_SHOW_REMAINING: u16 = 241;
/// Display all monitors taskbar menu identifier.
pub const MENU_TASKBAR_ALL: u16 = 242;
/// Display primary monitor taskbar menu identifier.
pub const MENU_TASKBAR_PRIMARY: u16 = 243;
/// Exit menu identifier.
pub const MENU_EXIT: u16 = 250;

/// LaunchMode enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchMode {
    /// Normal enum variant.
    Normal,
    /// Startup enum variant.
    Startup,
    /// Diagnose enum variant.
    Diagnose,
}

/// StartupStep enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupStep {
    /// Acquire a single instance ownership first.
    AcquireSingleInstance,
    /// Load the settings.
    LoadSettings,
    /// Start the polling worker.
    StartPoller,
    /// Schedule background update checks.
    StartUpdateCheck,
    /// Run the native UI.
    RunUi,
    /// Run the diagnostic mode without side effects.
    RunDiagnostics,
}

const NORMAL_STARTUP: &[StartupStep] = &[
    StartupStep::AcquireSingleInstance,
    StartupStep::LoadSettings,
    StartupStep::StartPoller,
    StartupStep::StartUpdateCheck,
    StartupStep::RunUi,
];
const DIAGNOSTIC_STARTUP: &[StartupStep] = &[StartupStep::RunDiagnostics];

/// Returns the startup plan, consisting of `StartupStep` variants, based on the launch mode.
pub const fn startup_plan(mode: LaunchMode) -> &'static [StartupStep] {
    match mode {
        LaunchMode::Diagnose => DIAGNOSTIC_STARTUP,
        LaunchMode::Normal | LaunchMode::Startup => NORMAL_STARTUP,
    }
}

/// Resolves the Windows UI language based on saved selections and Windows UI language information.
pub fn resolve_windows_language(
    preference: LanguagePreference,
    ui_language: Option<u16>,
    locale_name: Option<&str>,
) -> Language {
    match preference {
        LanguagePreference::Korean => Language::Korean,
        LanguagePreference::English => Language::English,
        LanguagePreference::Spanish => Language::Spanish,
        LanguagePreference::PortugueseBrazil => Language::PortugueseBrazil,
        LanguagePreference::Indonesian => Language::Indonesian,
        LanguagePreference::Japanese => Language::Japanese,
        LanguagePreference::Hindi => Language::Hindi,
        LanguagePreference::German => Language::German,
        LanguagePreference::French => Language::French,
        LanguagePreference::Vietnamese => Language::Vietnamese,
        LanguagePreference::Turkish => Language::Turkish,
        LanguagePreference::Arabic => Language::Arabic,
        LanguagePreference::Russian => Language::Russian,
        LanguagePreference::Auto => ui_language
            .and_then(language_from_langid)
            .or_else(|| locale_name.and_then(language_from_locale_name))
            .unwrap_or(Language::English),
    }
}

fn language_from_langid(language: u16) -> Option<Language> {
    let primary_language = language & 0x03ff;
    match primary_language {
        0x01 => Some(Language::Arabic),
        0x07 => Some(Language::German),
        0x09 => Some(Language::English),
        0x0a => Some(Language::Spanish),
        0x0c => Some(Language::French),
        0x11 => Some(Language::Japanese),
        0x12 => Some(Language::Korean),
        0x16 if language == 0x0416 => Some(Language::PortugueseBrazil),
        0x19 => Some(Language::Russian),
        0x1f => Some(Language::Turkish),
        0x21 => Some(Language::Indonesian),
        0x2a => Some(Language::Vietnamese),
        0x39 => Some(Language::Hindi),
        _ => None,
    }
}

fn language_from_locale_name(locale: &str) -> Option<Language> {
    let locale = locale.to_ascii_lowercase().replace('_', "-");
    let primary = locale.split('-').next().unwrap_or_default();
    match primary {
        "ar" => Some(Language::Arabic),
        "de" => Some(Language::German),
        "en" => Some(Language::English),
        "es" => Some(Language::Spanish),
        "fr" => Some(Language::French),
        "hi" => Some(Language::Hindi),
        "id" => Some(Language::Indonesian),
        "ja" => Some(Language::Japanese),
        "ko" => Some(Language::Korean),
        "pt" if locale == "pt-br" || locale.starts_with("pt-br-") => {
            Some(Language::PortugueseBrazil)
        }
        "ru" => Some(Language::Russian),
        "tr" => Some(Language::Turkish),
        "vi" => Some(Language::Vietnamese),
        _ => None,
    }
}

/// Verifies that the provided URL points to an exact GitHub release tag page without any additional
/// path segments.
pub fn is_exact_github_tag_page(url: &str) -> bool {
    let Some(path) = url.strip_prefix("https://github.com/") else {
        return false;
    };
    if url.contains(['?', '#', '@', '\r', '\n', '\0']) {
        return false;
    }
    let parts = path.split('/').collect::<Vec<_>>();
    parts.len() == 5
        && valid_github_segment(parts[0])
        && valid_github_segment(parts[1])
        && parts[2] == "releases"
        && parts[3] == "tag"
        && valid_github_segment(parts[4])
}

fn valid_github_segment(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

impl LaunchMode {
    /// Strictly parses command-line arguments, excluding the program name, returning a `Result`
    /// with either the `Self` or a static error string.
    ///
    /// Returns an error if an unknown argument or multiple modes are provided.
    pub fn parse<I, S>(arguments: I) -> Result<Self, &'static str>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut mode = Self::Normal;
        for argument in arguments {
            let next = match argument.as_ref() {
                "--startup" => Self::Startup,
                "--diagnose" => Self::Diagnose,
                _ => return Err("unsupported argument"),
            };
            if mode != Self::Normal {
                return Err("multiple launch modes");
            }
            mode = next;
        }
        Ok(mode)
    }
}

/// Calculates whether the initial widget is visible based on the launch mode and saved settings.
///
/// For tray-exclusive auto-start selections, the current instance is hidden, and the saved display
/// preferences are not modified.
pub const fn initial_widget_visible(
    mode: LaunchMode,
    startup_view: StartupView,
    saved_visible: bool,
) -> bool {
    saved_visible
        && !(matches!(mode, LaunchMode::Startup) && matches!(startup_view, StartupView::TrayOnly))
}

/// A formatted action that the Win32 UI passes to the application layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiAction {
    /// Immediately updates usage statistics.
    Refresh,
    /// Modifies the refresh interval in minutes.
    SetRefreshInterval(u32),
    /// Toggles Windows auto-start.
    ToggleAutostart,
    /// Sets the startup view.
    SetStartupView(StartupView),
    /// Refreshes usage statistics after forcing authentication refresh.
    RefreshWithAuth,
    /// Initiates a ChatGPT browser login.
    Login,
    /// Toggles the auto-auth refresh policy.
    ToggleAutoAuthRefresh,
    /// Sets the display language using the `LanguagePreference` .
    SetLanguage(LanguagePreference),
    /// Runs a safety diagnostic.
    RunDiagnostics,
    /// Checks for updates.
    CheckForUpdates,
    /// Hides automatic guidance for the displayed update version until the next release.
    DismissUpdate(String),
    /// Passes validated update installations to the installer worker.
    InstallUpdate(AvailableUpdate),
    /// Toggles the display status of the widget.
    ToggleWidget,
    /// Toggles the display status of the remaining limit.
    ToggleShowRemaining,
    /// Toggles usage consumption forecast recording and calculation.
    ToggleUsageForecast,
    /// Deletes saved usage consumption forecast records.
    ClearUsageHistory,
    /// Changes the monitor area to display the taskbar widget.
    SetTaskbarDisplayMode(TaskbarDisplayMode),
    /// Requests the opening of the new usage profile input UI.
    OpenAddUsageProfile,
    /// Requests the opening of the usage profile management UI.
    OpenManageUsageProfiles,
    /// Selects the usage profile to display.
    SelectUsageProfile(UsageProfileId),
    /// Adds a usage profile with the specified validated display name.
    AddUsageProfile(String),
    /// Renames the display name of the specified usage profile.
    RenameUsageProfile(UsageProfileId, String),
    /// Initiates browser login for the specified usage profile.
    LoginUsageProfile(UsageProfileId),
    /// Logs out of the specified usage profile.
    LogoutUsageProfile(UsageProfileId),
    /// Deletes the specified managed usage profile.
    DeleteUsageProfile(UsageProfileId),
    /// Exits the program.
    Exit,
}

/// Convert a Win32 menu ID to a typed UI action.
pub fn menu_action(menu_id: u16) -> Option<UiAction> {
    Some(match menu_id {
        MENU_REFRESH => UiAction::Refresh,
        MENU_INTERVAL_1 => UiAction::SetRefreshInterval(1),
        MENU_INTERVAL_5 => UiAction::SetRefreshInterval(5),
        MENU_INTERVAL_10 => UiAction::SetRefreshInterval(10),
        MENU_INTERVAL_15 => UiAction::SetRefreshInterval(15),
        MENU_INTERVAL_30 => UiAction::SetRefreshInterval(30),
        MENU_AUTOSTART => UiAction::ToggleAutostart,
        MENU_STARTUP_WIDGET => UiAction::SetStartupView(StartupView::Widget),
        MENU_STARTUP_TRAY => UiAction::SetStartupView(StartupView::TrayOnly),
        MENU_AUTH_REFRESH => UiAction::RefreshWithAuth,
        MENU_LOGIN => UiAction::Login,
        MENU_AUTO_AUTH_REFRESH => UiAction::ToggleAutoAuthRefresh,
        MENU_LANGUAGE_AUTO => UiAction::SetLanguage(LanguagePreference::Auto),
        MENU_LANGUAGE_KOREAN => UiAction::SetLanguage(LanguagePreference::Korean),
        MENU_LANGUAGE_ENGLISH => UiAction::SetLanguage(LanguagePreference::English),
        MENU_LANGUAGE_SPANISH => UiAction::SetLanguage(LanguagePreference::Spanish),
        MENU_LANGUAGE_PORTUGUESE_BRAZIL => {
            UiAction::SetLanguage(LanguagePreference::PortugueseBrazil)
        }
        MENU_LANGUAGE_INDONESIAN => UiAction::SetLanguage(LanguagePreference::Indonesian),
        MENU_LANGUAGE_JAPANESE => UiAction::SetLanguage(LanguagePreference::Japanese),
        MENU_LANGUAGE_HINDI => UiAction::SetLanguage(LanguagePreference::Hindi),
        MENU_LANGUAGE_GERMAN => UiAction::SetLanguage(LanguagePreference::German),
        MENU_LANGUAGE_FRENCH => UiAction::SetLanguage(LanguagePreference::French),
        MENU_LANGUAGE_VIETNAMESE => UiAction::SetLanguage(LanguagePreference::Vietnamese),
        MENU_LANGUAGE_TURKISH => UiAction::SetLanguage(LanguagePreference::Turkish),
        MENU_LANGUAGE_ARABIC => UiAction::SetLanguage(LanguagePreference::Arabic),
        MENU_LANGUAGE_RUSSIAN => UiAction::SetLanguage(LanguagePreference::Russian),
        MENU_DIAGNOSTICS => UiAction::RunDiagnostics,
        MENU_UPDATE_CHECK => UiAction::CheckForUpdates,
        MENU_WIDGET_VISIBLE => UiAction::ToggleWidget,
        MENU_SHOW_REMAINING => UiAction::ToggleShowRemaining,
        MENU_USAGE_FORECAST_TOGGLE => UiAction::ToggleUsageForecast,
        MENU_USAGE_FORECAST_CLEAR_HISTORY => UiAction::ClearUsageHistory,
        MENU_TASKBAR_ALL => UiAction::SetTaskbarDisplayMode(TaskbarDisplayMode::All),
        MENU_TASKBAR_PRIMARY => UiAction::SetTaskbarDisplayMode(TaskbarDisplayMode::Primary),
        MENU_ADD_USAGE_PROFILE => UiAction::OpenAddUsageProfile,
        MENU_MANAGE_USAGE_PROFILES => UiAction::OpenManageUsageProfiles,
        MENU_EXIT => UiAction::Exit,
        _ => return None,
    })
}

/// A single non-sensitive usage row for the renderer.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageRowView {
    /// Label for the usage period.
    pub label: String,
    /// Raw usage percentage for risk classification and tooltips.
    pub used_percent: f64,
    /// Percentage used by the progress bar in the current display mode.
    pub display_percent: f64,
    /// Percentage text shown to the user.
    pub percent_text: String,
    /// Reset message with the date, weekday, and time in the Windows local time zone.
    pub reset_text: String,
    /// Countdown to the reset, omitted when the service provides no reset timestamp.
    pub reset_countdown: Option<String>,
    /// Level used to choose a shape independently of color.
    pub level: crate::UsageLevel,
    /// Indicates a depletion forecast state where details are not interpreted and are displayed in
    /// a single line.
    pub forecast: ForecastView,
}

/// Represents the localized state of the depletion forecast to be displayed in a usage row.
///
/// Exposes the result of the calculation engine to the UI renderer, transmitting only the safe
/// single-line text and state created by the application layer. The `line` is used when adding to
/// the detailed tooltip in the taskbar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForecastView {
    /// Indicates a state where the depletion forecast is not displayed.
    Hidden,
    /// Represents the state where samples are still being collected.
    Collecting { line: String },
    /// Indicates a state where the depletion visualization cannot be calculated due to insufficient
    /// observation activity.
    InsufficientActivity { line: String },
    /// Represents a state where the depletion forecast can be displayed.
    ForecastAvailable { line: String },
    /// Indicates a state where the current usage has reached the limit.
    AlreadyExhausted { line: String },
    /// Represents a state where the last sample is outdated, hiding the forecast or only displaying
    /// the state.
    Stale { line: String },
    /// Indicates a state where sample validation has failed, making it impossible to predict.
    Invalid { line: String },
}

impl ForecastView {
    /// Returns the localized text string to be added to the tooltip.
    pub fn line(&self) -> Option<&str> {
        match self {
            Self::Hidden => None,
            Self::Collecting { line }
            | Self::InsufficientActivity { line }
            | Self::ForecastAvailable { line }
            | Self::AlreadyExhausted { line }
            | Self::Stale { line }
            | Self::Invalid { line } => Some(line),
        }
    }
}

/// Defines the criteria for selecting the display color of the usage progress status from the
/// profile list.
///
/// The input usage value is the value of the original usage window, and it transitions to warning
/// and danger states respectively at boundaries of 70% and 90%. This criterion does not change the
/// global `UsageLevel` threshold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileUsageStatus {
    /// Represents a healthy usage state where the usage rate is below 70%.
    Healthy,
    /// Represents a warning state where the usage rate is above 70% and below 90%.
    Warning,
    /// Represents a critical state where the usage rate is above 90%.
    Critical,
}

impl ProfileUsageStatus {
    /// Converts the original usage rate into the display status of the profile row.
    ///
    /// The `used_percent` value must come from a validated usage window, and the return value is
    /// used only for selecting the color of the profile manager's progress display.
    pub fn from_used_percent(used_percent: f64) -> Self {
        if used_percent >= 90.0 {
            Self::Critical
        } else if used_percent >= 70.0 {
            Self::Warning
        } else {
            Self::Healthy
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ProfileUsageStatus;

    #[test]
    fn profile_usage_status_uses_the_design_system_thresholds() {
        assert_eq!(
            ProfileUsageStatus::from_used_percent(0.0),
            ProfileUsageStatus::Healthy
        );
        assert_eq!(
            ProfileUsageStatus::from_used_percent(69.99),
            ProfileUsageStatus::Healthy
        );
        assert_eq!(
            ProfileUsageStatus::from_used_percent(70.0),
            ProfileUsageStatus::Warning
        );
        assert_eq!(
            ProfileUsageStatus::from_used_percent(89.99),
            ProfileUsageStatus::Warning
        );
        assert_eq!(
            ProfileUsageStatus::from_used_percent(90.0),
            ProfileUsageStatus::Critical
        );
        assert_eq!(
            ProfileUsageStatus::from_used_percent(125.0),
            ProfileUsageStatus::Critical
        );
    }
}

/// The email for usage and memory-only login is passed to the UsageProfileView struct.
///
/// The `account_email` is displayed only on the admin screen and is not written to files or logs.
/// It does not include internal paths or authentication tokens, and the `id` is used only to
/// connect the runtime profile to the UI action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageProfileView {
    /// The email verified in the last valid query. It is not present in login required or stale
    /// query states.
    pub account_email: Option<crate::AccountEmail>,
    /// A stable profile identifier that connects settings and polling status.
    pub id: UsageProfileId,
    /// The localized or validated profile name to be displayed to the user.
    pub label: String,
    /// A localized phrase summarizing usage or login status.
    pub summary: String,
    /// Summarizes reset limits, short-term, and weekly limits in localized text.
    ///
    /// An empty string when usage cannot be checked or when login is required; does not include
    /// account identifiers or authentication information.
    pub details: String,
    /// Indicates whether this profile is displaying the current usage of this profile.
    pub selected: bool,
    /// Indicates whether Codex login is required for this profile.
    pub login_required: bool,
    /// Rounded usage for the progress indicator of the profile row.
    ///
    /// `used_percent` is `None` when login is required, during initial loading, or when there is no
    /// usage.
    pub used_percent: Option<u8>,
    /// The usage status used for the progress indicator color of the profile row.
    ///
    /// `used_percent` accompanies this, and is `None` when there is no progress indicator.
    pub usage_status: Option<ProfileUsageStatus>,
    /// Indicates whether the app manages a profile using an isolated storage.
    pub managed: bool,
}

/// The query state represented by the taskbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetDataState {
    /// Loading initial usage.
    Loading,
    /// Available latest or preserved data is present.
    Ready,
    /// Recent usage retrieval failed.
    Error,
}

/// The consumption pace state used for the widget state point and hover description.
///
/// Limits the renderer to selecting only the shape and color of the point, without exposing
/// numerical values from the compute engine to Win32.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsumptionPaceState {
    /// Slower than the speed available for initialization.
    Comfortable,
    /// Halfway between the speed available for initialization and the speed used for
    /// initialization.
    Normal,
    /// The current speed is above the speed available for initialization.
    Fast,
    /// Insufficient sample size or observation time.
    Measuring,
    /// Usage change is too small to calculate the consumption pace.
    InsufficientActivity,
    /// Lack of latest usage or initialization timestamp, making judgment impossible.
    Unavailable,
    /// The usage depletion prediction feature is disabled.
    Disabled,
    /// The limit of the current usage window has already been exhausted.
    Exhausted,
}

/// The localized display model that the widget uses to describe the consumption pace.
///
/// The `summary` and optional `detail` fields are displayed in the hover tooltip, and the `state`
/// field is used only for state point rendering. The original sample or account information is not
/// included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsumptionPaceView {
    /// Consumption pace state used for state point rendering.
    pub state: ConsumptionPaceState,
    /// A short description displayed on the first line of the hover tooltip.
    pub summary: String,
    /// The observed measurement of the prepared metric and the expected result at initialization.
    pub detail: Option<String>,
}

/// An immutable copy of the state rendered by the Windows UI.
#[derive(Clone, Debug, PartialEq)]
pub struct WidgetViewModel {
    /// The selected usage profile name always displayed on the floating widget.
    pub usage_profile_label: String,
    /// The primary usage row.
    pub primary: Option<UsageRowView>,
    /// The secondary usage row.
    pub secondary: Option<UsageRowView>,
    /// The status string for refresh or error states.
    pub status: String,
    /// The last successful timestamp string.
    pub last_success: String,
    /// Indicates whether the information is stale.
    pub is_stale: bool,
    /// Indicates whether the widget displays remaining usage instead of usage.
    pub show_remaining_percent: bool,
    /// The fixed weekly label in the taskbar.
    pub taskbar_label: String,
    /// The detailed tooltip text to associate with the taskbar.
    pub taskbar_tooltip: String,
    /// The reset credit summary text displayed in the tray menu and tooltip.
    pub reset_credits_text: Option<String>,
    /// The data state for the taskbar, representing loading, normal, or error states.
    pub data_state: WidgetDataState,
    /// Consumption pace view displayed in the state point and hover tooltip.
    pub consumption_pace: ConsumptionPaceView,
    /// The daily usage increase over the last 14 days, visible in the usage chart.
    pub daily_usage: Vec<DailyUsage>,
    /// The actual token usage for the last 14 days returned by the app-server.
    pub daily_token_usage: Vec<DailyTokenUsage>,
}

/// The function `is_valid_chatgpt_login_url` checks if the URL is provided by the Codex app-server
/// for ChatGPT browser login.
///
/// The function `is_valid_chatgpt_login_url` allows only HTTPS and permitted OpenAI domains, and
/// preserves the query string to contain local callback information. The authentication URL must
/// not be displayed to the user or logged.
pub fn is_valid_chatgpt_login_url(url: &str) -> bool {
    if url.len() > 8 * 1024 || url.contains(['\r', '\n', '\0']) {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains(['@', ':']) {
        return false;
    }
    matches!(
        authority.to_ascii_lowercase().as_str(),
        "chatgpt.com" | "auth.openai.com"
    )
}

/// The UI settings struct, containing the state of menu checks and non-sensitive settings required
/// by the window policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiSettings {
    /// Indicates whether the widget is visible.
    pub widget_visible: bool,
    /// The automatic refresh interval in minutes.
    pub refresh_interval_minutes: u32,
    /// Indicates whether Windows starts automatically.
    pub start_with_windows: bool,
    /// Specifies the startup view method.
    pub startup_view: StartupView,
    /// Indicates whether automatic authentication refresh is enabled.
    pub auto_auth_refresh: bool,
    /// Selects the language preference.
    pub language: LanguagePreference,
    /// Represents the actual language displayed based on the resolved selection.
    pub resolved_language: Language,
    /// Specifies the taskbar pixel offset.
    pub taskbar_offset: i32,
    /// Defines the display mode for taskbar widgets on multi-monitor setups.
    pub taskbar_display_mode: TaskbarDisplayMode,
    /// Indicates the update status to display to the user.
    pub update_status: crate::UpdatePresentationStatus,
    /// Determines whether to display the remaining percentage of usage limits.
    pub show_remaining_percent: bool,
    /// Enables the tracking and display of usage forecast predictions.
    pub usage_forecast_enabled: bool,
    /// Determines whether to display a login action in the tray menu if Codex login is required.
    pub login_required: bool,
    /// Lists the non-sensitive usage profiles to display in the tray and profile management UI.
    pub usage_profiles: Vec<UsageProfileView>,
    /// Indicates whether the usage profile mutation is pending from the saved worker.
    pub usage_profile_mutation_pending: bool,
}

/// Adds the selected profile name to the front of the taskbar tooltip.
///
/// The `usage_profile_label` is a validated or localized display name, and `details` is the
/// existing usage tooltip. The returned string does not include login scope, profile path, or
/// account identifier information.
pub fn profile_taskbar_tooltip(
    usage_profile_label: &str,
    details: &str,
    language: Language,
) -> String {
    format!(
        "{}: {usage_profile_label}\n\n{details}",
        crate::localized_text(crate::LocalizationKey::MenuUsageProfiles, language),
    )
}

/// Represents the minimum boundary for the platform message loop to communicate with the
/// application state.
pub trait UiBackend {
    /// Reserves expired background tasks based on the `now` of the UI timer. Network I/O is
    /// performed on the worker and must be called from hidden widgets.
    fn poll_background_tasks(&mut self, _now: std::time::SystemTime) {}

    /// Signals a self-update helper only after the tray and initial windows are ready.
    fn signal_restart_ready(&mut self) -> std::io::Result<()> {
        Ok(())
    }
    /// Returns the latest rendering copy.
    fn snapshot(&self) -> WidgetViewModel;
    /// Returns a copy of the current menu and window settings.
    fn settings(&self) -> UiSettings;
    /// Retrieves a manual update result that the UI thread can display to the user.
    ///
    /// The backend does not perform network operations, and the returned notification must be
    /// displayed in a native owner window dialog after being returned.
    fn take_update_notice(&self) -> Option<crate::UpdateCheckNotice> {
        None
    }
    /// Handles UI actions and returns the updated settings.
    fn dispatch(&mut self, action: UiAction) -> UiSettings;
    /// Handles the login action when the user confirms the selected profile and returns the updated
    /// settings.
    ///
    /// Native UI should only call after displaying the name and CLI/IDE non-mutable guidance. The
    /// default implementation delegates to `dispatch` for existing backend compatibility.
    fn dispatch_confirmed_profile_login(&mut self, action: UiAction) -> UiSettings {
        self.dispatch(action)
    }
}
