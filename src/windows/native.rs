//! The entry point for the Win32 message loop.

use std::io;

use super::{profile_dialog::ProfileDialogAction, UiAction, UiBackend, UiSettings};

#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod usage_popup;
#[cfg(windows)]
pub(crate) use platform::localized_message_box;

/// A single-instance guard that holds a named mutex while the process is alive.
pub struct SingleInstanceGuard {
    _inner: platform::SingleInstanceGuard,
}

/// Acquires the single-instance ownership before starting the settings or worker.
pub fn acquire_single_instance() -> io::Result<SingleInstanceGuard> {
    #[cfg(windows)]
    {
        platform::acquire_single_instance().map(|inner| SingleInstanceGuard { _inner: inner })
    }
    #[cfg(not(windows))]
    {
        Ok(SingleInstanceGuard(platform::SingleInstanceGuard))
    }
}

/// Runs the native single-instance UI message loop.
pub fn run(backend: &mut dyn UiBackend) -> io::Result<()> {
    #[cfg(windows)]
    {
        platform::run(backend)
    }
    #[cfg(not(windows))]
    {
        let _ = backend;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native Windows UI is unavailable",
        ))
    }
}

/// Transforms validated profile dialog results into type-specific UI actions.
///
/// Preserves the original profile identifier and normalized display name I/O or process changes do
/// not occur; the actual work must be scheduled by the `UiBackend` outside the UI thread.
pub fn profile_dialog_ui_action(action: ProfileDialogAction) -> UiAction {
    match action {
        ProfileDialogAction::Add(label) => UiAction::AddUsageProfile(label),
        ProfileDialogAction::Rename(id, label) => UiAction::RenameUsageProfile(id, label),
        ProfileDialogAction::Login(id) => UiAction::LoginUsageProfile(id),
        ProfileDialogAction::Logout(id) => UiAction::LogoutUsageProfile(id),
        ProfileDialogAction::Delete(id) => UiAction::DeleteUsageProfile(id),
    }
}

/// A safe UI dispatch enum for distinguishing between backend calls with login confirmation results
/// or completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileLoginDispatch {
    /// A normal UI action without browser login scheduling.
    Normal(UiAction),
    /// A UI action to call only after user confirmation.
    Confirmed(UiAction),
}

/// A struct containing the type-specific UI action request for confirming browser login.
///
/// The display name is used only in the confirmation window and is not passed to logs, paths, or
/// environment variables. Additional cancellation maintains the profile creation action, but
/// existing profile login cancellation does not create any action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileLoginConfirmationRequest {
    label: String,
    confirmed_action: UiAction,
    cancelled_action: Option<UiAction>,
}

/// A type-specific UI action request for confirming the deletion of usage forecast records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageForecastClearConfirmationRequest {
    confirmed_action: UiAction,
}

impl UsageForecastClearConfirmationRequest {
    /// A function that converts the user confirmation result into a backend dispatch action.
    ///
    /// If not confirmed, no action is created, and this function does not perform I/O.
    pub fn resolve(self, confirmed: bool) -> Option<UiAction> {
        confirmed.then_some(self.confirmed_action)
    }
}

/// Converts the usage forecast clear action into a owner confirmation request.
///
/// The actual display and owner connection of the confirmation window are handled by the Windows
/// platform boundary, and this function provides a pure contract for interpreting the UI action.
pub fn usage_forecast_clear_confirmation_request(
    action: &UiAction,
) -> Option<UsageForecastClearConfirmationRequest> {
    matches!(action, UiAction::ClearUsageHistory).then_some(UsageForecastClearConfirmationRequest {
        confirmed_action: UiAction::ClearUsageHistory,
    })
}

impl ProfileLoginConfirmationRequest {
    /// Returns the selected profile display name that can be identified in the confirmation window.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Transforms the user confirmation result into a backend dispatch action.
    ///
    /// Returns `Confirmed` if confirmed, `Normal` if additional cancellation, and `None` if
    /// existing profile login cancellation. This function does not perform I/O or execute the
    /// browser.
    pub fn resolve(self, confirmed: bool) -> Option<ProfileLoginDispatch> {
        if confirmed {
            Some(ProfileLoginDispatch::Confirmed(self.confirmed_action))
        } else {
            self.cancelled_action.map(ProfileLoginDispatch::Normal)
        }
    }
}

/// Converts the UI action to schedule browser login with the included profile display name.
///
/// Gathers accounts, top logins, and administrator relogs. Top logins are fixed at the point of
/// confirmation with the selected profile ID, and if an ID is not found or the login is unrelated,
/// `None` is returned.
pub fn profile_login_confirmation_request(
    action: &UiAction,
    settings: &UiSettings,
) -> Option<ProfileLoginConfirmationRequest> {
    match action {
        UiAction::AddUsageProfile(label) => Some(ProfileLoginConfirmationRequest {
            label: label.clone(),
            confirmed_action: action.clone(),
            cancelled_action: Some(action.clone()),
        }),
        UiAction::Login => {
            let profile = settings
                .usage_profiles
                .iter()
                .find(|profile| profile.selected)?;
            Some(ProfileLoginConfirmationRequest {
                label: profile.label.clone(),
                confirmed_action: UiAction::LoginUsageProfile(profile.id),
                cancelled_action: None,
            })
        }
        UiAction::LoginUsageProfile(id) => {
            let profile = settings
                .usage_profiles
                .iter()
                .find(|profile| profile.id == *id)?;
            Some(ProfileLoginConfirmationRequest {
                label: profile.label.clone(),
                confirmed_action: action.clone(),
                cancelled_action: None,
            })
        }
        _ => None,
    }
}

/// Attaches the parent console in diagnostic mode.
pub fn attach_parent_console() {
    #[cfg(windows)]
    unsafe {
        platform::attach_parent_console();
    }
}

/// Opens the validated ChatGPT login page as the default browser.
///
/// Only allows HTTPS authentication URLs provided by the app-server, and does not forward other
/// URLs to the browser.
pub(crate) fn open_validated_login_page(url: &str) -> io::Result<()> {
    #[cfg(windows)]
    {
        unsafe { platform::open_validated_login_page(url) }
    }
    #[cfg(not(windows))]
    {
        let _ = url;
        Err(io::Error::new(io::ErrorKind::Unsupported, "Windows only"))
    }
}

/// Returns the Windows user UI language identifier and the locale name.
pub fn user_ui_language() -> (Option<u16>, Option<String>) {
    #[cfg(windows)]
    unsafe {
        platform::user_ui_language()
    }
    #[cfg(not(windows))]
    {
        (None, None)
    }
}

/// Displays diagnostic summary results in a non-sensitive modal Windows dialog.
pub fn show_diagnostic_summary(title: &str, message: &str) -> io::Result<()> {
    show_localized_diagnostic_summary(title, message, crate::Language::English)
}

/// Displays the diagnostic summary and a default button with the selected UI language.
pub(crate) fn show_localized_diagnostic_summary(
    title: &str,
    message: &str,
    language: crate::Language,
) -> io::Result<()> {
    #[cfg(windows)]
    unsafe {
        platform::show_diagnostic_summary(title, message, language)
    }
    #[cfg(not(windows))]
    {
        let _ = (title, message, language);
        Err(io::Error::new(io::ErrorKind::Unsupported, "Windows only"))
    }
}
