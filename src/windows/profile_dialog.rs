//! The platform-independent contract for the usage profile management dialog.

use std::io;

use crate::{
    localized_text, normalize_profile_label, Language, LocalizationKey, ProfileValidationError,
    UsageProfileId,
};

use super::UsageProfileView;

#[cfg(windows)]
mod platform;

/// The screen coordinate range for monitor work areas, excluding the taskbar.
///
/// The `right` and `bottom` boundaries are exclusive, as in a Win32 `RECT` , and also support
/// monitors with negative coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DialogWorkArea {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl DialogWorkArea {
    /// Creates values for popup placement calculation from the Win32 work area rectangle.
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }
}

/// Stores the outer size of the window in physical pixel units, including the frame and caption.
///
/// Do not replace the client area size with the size of the outer dimensions of the dialog, as it
/// includes the frame and caption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DialogWindowSize {
    width: i32,
    height: i32,
}

impl DialogWindowSize {
    /// Creates size values from the width and height of the dialog's outer boundary.
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }
}

/// The screen coordinates of the top-left corner of the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DialogOrigin {
    x: i32,
    y: i32,
}

impl DialogOrigin {
    /// Creates screen coordinates from the new top-left position of the dialog.
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Centers the dialog box's perimeter within the specified work area.
///
/// Performs calculations using `i64` to avoid overflow issues even with negative coordinates on
/// multi-monitor setups. If the window exceeds the work area in one axis, it does not resize and
/// fixes the window's starting position to the work area's origin in that axis.
pub fn centered_dialog_origin(
    work_area: DialogWorkArea,
    window_size: DialogWindowSize,
) -> DialogOrigin {
    DialogOrigin::new(
        centered_dialog_axis(work_area.left, work_area.right, window_size.width),
        centered_dialog_axis(work_area.top, work_area.bottom, window_size.height),
    )
}

/// Calculates the starting coordinates of the dialog box's perimeter in a given axis.
///
/// Safely handles inverted or empty work areas, as well as windows with negative sizes, by treating
/// them as the starting point.
fn centered_dialog_axis(start: i32, end: i32, window_size: i32) -> i32 {
    let start = i64::from(start);
    let available = (i64::from(end) - start).max(0);
    let window_size = i64::from(window_size).max(0);
    if window_size >= available {
        return start as i32;
    }

    (start + (available - window_size) / 2) as i32
}

/// Implements the native layout policy for selecting the dialog box's base monitor.
///
/// Avoid using a `Cursor` when the owner window is gone or has no size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogMonitorAnchor {
    /// Uses the work area of the monitor where the current cursor is located.
    Cursor,
    /// Uses the work area of the monitor that has a valid owning window.
    Owner(windows::Win32::Foundation::HWND),
}

/// Selects the base monitor for the profile manager window based on the current cursor.
///
/// This selection does not perform Win32 lookups or window moves; platform-level layers handle
/// actual monitor queries.
pub const fn profile_manager_dialog_monitor_anchor() -> DialogMonitorAnchor {
    DialogMonitorAnchor::Cursor
}

/// Selects the base monitor for the add profile dialog based on the owner state.
///
/// If `owner_size` is missing or any axis is 0 or less, the owner is no longer a safe basis for
/// placement, so the cursor monitor is returned. The caller must only provide the live owner's
/// perimeter dimensions.
pub fn add_profile_dialog_monitor_anchor(
    owner: windows::Win32::Foundation::HWND,
    owner_size: Option<DialogWindowSize>,
) -> DialogMonitorAnchor {
    let Some(owner_size) = owner_size else {
        return DialogMonitorAnchor::Cursor;
    };
    if owner == windows::Win32::Foundation::HWND::default()
        || owner_size.width <= 0
        || owner_size.height <= 0
    {
        DialogMonitorAnchor::Cursor
    } else {
        DialogMonitorAnchor::Owner(owner)
    }
}

/// This is the path for classifying whether to use the profile dialog's centered boundaries or the
/// application's general boundaries.
///
/// Each route uses the common centered route while maintaining existing text, button styles, and
/// return values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileMessageRoute {
    /// Displays a safe operation failure error from the profile manager.
    ManagerSafeError,
    /// Displays a safe operation failure error from the add prompt dialog.
    AddPromptSafeError,
    /// Displays a validation warning for name verification.
    ValidationWarning,
    /// Displays a delete confirmation for profile deletion.
    DeleteConfirmation,
    /// Displays a login confirmation for newly selected or added profiles.
    LoginConfirmation,
    /// Displays an operation failure error for native UI action processing during profile
    /// operations.
    NativeOperationError,
}

/// Defines the screen placement contract for usage profiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileMessagePlacement {
    /// Centers the dialog box's perimeter within the work area of the selected monitor.
    Centered,
}

/// Returns the screen placement contract to apply to the profile message route.
///
/// `route` is the call chain of the message, and the return value is used by the platform code when
/// it selects the actual message box boundaries. This function does not perform Win32 calls or I/O.
pub const fn profile_message_placement(route: ProfileMessageRoute) -> ProfileMessagePlacement {
    match route {
        ProfileMessageRoute::ManagerSafeError
        | ProfileMessageRoute::AddPromptSafeError
        | ProfileMessageRoute::ValidationWarning
        | ProfileMessageRoute::DeleteConfirmation
        | ProfileMessageRoute::LoginConfirmation
        | ProfileMessageRoute::NativeOperationError => ProfileMessagePlacement::Centered,
    }
}

/// A copyable centered message box request to be used once during `MessageBoxW` activation.
///
/// Stores only the interpreted work area before calling to avoid Rust references being taken within
/// the message loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CenteredMessageBoxRequest {
    work_area: DialogWorkArea,
}

impl CenteredMessageBoxRequest {
    /// Creates a request to consume a monitor work area that was finished querying.
    const fn new(work_area: DialogWorkArea) -> Self {
        Self { work_area }
    }
}

/// Manages the nested call restore state of the current thread's centered message box request.
///
/// Installing the request returns the previous one by value. The activation hook uses `consume` to
/// take the current request exactly once. Use `restore` with the returned value when the call ends
/// to preserve the outer nested call's state.
#[derive(Debug, Default)]
struct CenteredMessageBoxRequestState {
    current: Option<CenteredMessageBoxRequest>,
}

impl CenteredMessageBoxRequestState {
    /// Installs a new request and returns the previous request to restore upon termination of the
    /// nested call.
    fn install(&mut self, request: CenteredMessageBoxRequest) -> Option<CenteredMessageBoxRequest> {
        self.current.replace(request)
    }

    /// Retrieves the centered message box request as a value, and if the same activated request is
    /// called again, it returns `None` .
    fn consume(&mut self) -> Option<CenteredMessageBoxRequest> {
        self.current.take()
    }

    /// Restores the request state that was saved before the centered message box call.
    fn restore(&mut self, previous: Option<CenteredMessageBoxRequest>) {
        self.current = previous;
    }
}

/// The maximum number of UTF-16 code units to store a scalar profile name without loss, which is
/// 80.
///
/// Since all scalars are auxiliary plane characters and each uses a two-unit surrogate pair, 80
/// units are sufficient to accommodate the `normalize_profile_label` limit without cutting it, and
/// an additional unit is required to secure the native edit buffer for null termination.
pub const PROFILE_LABEL_MAX_UTF16_UNITS: usize = 80;

/// The change request that the profile management dialog passes to the application layer.
///
/// Strings only contain values that have passed public profile name validation, and actual file,
/// configuration, and login I/O must be performed by the background application layer that consumes
/// this type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileDialogAction {
    /// Adds a managed profile with the specified display name.
    Add(String),
    /// Renames the display name of a specified usage profile (system or managed).
    Rename(UsageProfileId, String),
    /// Requests a browser login for the specified usage profile.
    Login(UsageProfileId),
    /// Requests a logout for the specified usage profile.
    Logout(UsageProfileId),
    /// Requests the deletion of a specified managed profile.
    Delete(UsageProfileId),
}

/// The command that the dialog provides from the selected profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileDialogCommand {
    /// Renames the display name.
    Rename,
    /// Starts a browser login.
    Login,
    /// Logs out from the current profile.
    Logout,
    /// Deletes a managed profile.
    Delete,
}

/// The role of the change control generated by the native profile manager.
///
/// `AddBelowList` is a small add button directly below the list, and the remaining items are placed
/// in the bottom task row. This contract ensures that the platform implementation and deterministic
/// testing use the same control configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileManagerControl {
    /// Opens an input field directly below the profile list.
    AddBelowList,
    /// Changes the display name of the selected profile.
    Rename,
    /// Requests a browser login for the selected management profile.
    Login,
    /// Logs out of the selected management profile.
    Logout,
    /// Deletes the selected management profile.
    Delete,
}

/// Defines the control roles and order generated by the profile manager.
///
/// Adds are only present below the list, and the bottom row contains only rename, login, logout,
/// and delete operations.
pub const PROFILE_MANAGER_CONTROLS: [ProfileManagerControl; 5] = [
    ProfileManagerControl::AddBelowList,
    ProfileManagerControl::Rename,
    ProfileManagerControl::Login,
    ProfileManagerControl::Logout,
    ProfileManagerControl::Delete,
];

/// The screen text and auxiliary description for the profile manager control.
///
/// `visible_text` is displayed directly on the native control, and `accessible_description` is used
/// for the localized tooltip or equivalent accessibility name when the purpose is not clear only
/// from the screen text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileManagerControlSpec {
    /// The localized screen text to be displayed on the control.
    pub visible_text: &'static str,
    /// The localized description to be provided in the tooltip or equivalent accessibility surface.
    pub accessible_description: Option<&'static str>,
}

/// Returns the button label sequence for the profile dialog in the actual display order,
/// considering the language.
///
/// Returns the Rename, Login, Logout, Delete, Add, and Cancel strings corresponding to `language` ,
/// without performing I/O or global state changes. The platform implementation must use this array
/// for both font measurement and control creation, so the display string and layout input do not
/// differ.
pub fn profile_dialog_button_labels(language: Language) -> [&'static str; 6] {
    [
        localized_text(LocalizationKey::UsageProfileRename, language),
        localized_text(LocalizationKey::UsageProfileLogin, language),
        localized_text(LocalizationKey::UsageProfileLogout, language),
        localized_text(LocalizationKey::UsageProfileDelete, language),
        localized_text(LocalizationKey::MenuAddUsageProfile, language),
        localized_text(LocalizationKey::UsageProfileCancel, language),
    ]
}

/// Transforms the manager control into screen text and accessibility description.
///
/// Uses the existing localization table of `language` without performing I/O. The additional
/// control below the list maintains `+` in the screen and provides `MenuAddUsageProfile` as the
/// auxiliary description.
pub fn profile_manager_control_spec(
    control: ProfileManagerControl,
    language: Language,
) -> ProfileManagerControlSpec {
    let labels = profile_dialog_button_labels(language);
    let (visible_text, accessible_description) = match control {
        ProfileManagerControl::AddBelowList => ("+", Some(labels[4])),
        ProfileManagerControl::Rename => (labels[0], None),
        ProfileManagerControl::Login => (labels[1], None),
        ProfileManagerControl::Logout => (labels[2], None),
        ProfileManagerControl::Delete => (labels[3], None),
    };
    ProfileManagerControlSpec {
        visible_text,
        accessible_description,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileManagerDialogPhase {
    Live,
    AddPromptActive,
    Closed,
}

/// Manages the single nested transition between the profile manager and the add input field.
///
/// The add input field can only be opened when the manager is active, and during the opening of the
/// input field, the second child or manager command is rejected. Cancellation returns the manager
/// to the active state, and submission retains exactly one validated Add operation and transitions
/// the manager to a state for closing.
#[derive(Clone, Debug)]
pub struct ProfileManagerDialogState {
    phase: ProfileManagerDialogPhase,
    result: Option<ProfileDialogAction>,
}

impl ProfileManagerDialogState {
    /// Creates an active manager state without a result.
    pub const fn new() -> Self {
        Self {
            phase: ProfileManagerDialogPhase::Live,
            result: None,
        }
    }

    /// Returns whether the manager currently accepts user commands.
    pub const fn accepts_manager_commands(&self) -> bool {
        matches!(self.phase, ProfileManagerDialogPhase::Live)
    }

    /// Records the start of the add prompt only when add is enabled and there are no other
    /// children.
    ///
    /// If the start is successful, the input field rejects the manager commands and re-entry of the
    /// add input field until completion.
    pub fn begin_add_prompt(&mut self, add_enabled: bool) -> bool {
        if !add_enabled || !self.accepts_manager_commands() {
            return false;
        }
        self.phase = ProfileManagerDialogPhase::AddPromptActive;
        true
    }

    /// Reflects the result of the opened add input field once in the manager state.
    ///
    /// `None` indicates a return to the active manager without a task. The Add operation
    /// transitions the manager to a state for closing and retains it only once.
    pub fn finish_add_prompt(&mut self, result: Option<ProfileDialogAction>) -> bool {
        if self.phase != ProfileManagerDialogPhase::AddPromptActive {
            return false;
        }
        match result {
            None => {
                self.phase = ProfileManagerDialogPhase::Live;
                true
            }
            Some(action @ ProfileDialogAction::Add(_)) => {
                self.result = Some(action);
                self.phase = ProfileManagerDialogPhase::Closed;
                true
            }
            Some(_) => {
                self.phase = ProfileManagerDialogPhase::Live;
                false
            }
        }
    }

    /// Closes the manager with the specified action and stores the result once.
    ///
    /// The child input window is closed or already closed; the operation is rejected.
    pub(crate) fn close_with_action(&mut self, action: ProfileDialogAction) -> bool {
        if !self.accepts_manager_commands() {
            return false;
        }
        self.result = Some(action);
        self.phase = ProfileManagerDialogPhase::Closed;
        true
    }

    /// The manager retrieves a stored action, and if the action is not found or has already been
    /// consumed, `None` is returned.
    pub fn take_result(&mut self) -> Option<ProfileDialogAction> {
        self.result.take()
    }
}

impl Default for ProfileManagerDialogState {
    fn default() -> Self {
        Self::new()
    }
}

/// This is the command to add a profile prompt from the usage profile input.
///
/// `Submit` performs validation of the display name, but `Cancel` simply indicates the result of
/// closing the window regardless of the input value. This enum handles UI events without file,
/// settings, or Codex I/O.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddProfilePromptCommand {
    /// Requests the creation of a profile using the provided display name.
    Submit,
    /// Closes the input window without making any changes or requests.
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddProfilePromptPhase {
    Live,
    Handling,
    Warning,
    Closed,
}

/// This is the pure state for serializing the nested warning lifecycle and command processing of
/// the additional prompt input.
///
/// The native layer handles only one command started from `Live` , and during the nested message
/// loop of the warning box, all submissions, cancellations, and closures are rejected. It cannot
/// create a second result even after successful or canceled closure.
#[derive(Clone, Debug)]
pub struct AddProfilePromptState {
    phase: AddProfilePromptPhase,
}

impl AddProfilePromptState {
    /// Creates a new state for the additional input window that can receive new commands.
    pub const fn new() -> Self {
        Self {
            phase: AddProfilePromptPhase::Live,
        }
    }

    /// Returns whether the current additional input window accepts commands.
    pub const fn accepts_commands(&self) -> bool {
        matches!(self.phase, AddProfilePromptPhase::Live)
    }

    /// Starts the processing of a user command from the active input window.
    ///
    /// If the command or warning is already being processed or the window is closed, `false` is
    /// returned to reject re-entry.
    pub fn begin_command(&mut self) -> bool {
        if !self.accepts_commands() {
            return false;
        }
        self.phase = AddProfilePromptPhase::Handling;
        true
    }

    /// Records the fact that the processing of the current successful or canceled command is about
    /// to open a warning box.
    pub fn begin_warning(&mut self) -> bool {
        if self.phase != AddProfilePromptPhase::Handling {
            return false;
        }
        self.phase = AddProfilePromptPhase::Warning;
        true
    }

    /// Restores the input window to a command-able state after the nested warning is closed.
    pub fn finish_warning(&mut self) -> bool {
        if self.phase != AddProfilePromptPhase::Warning {
            return false;
        }
        self.phase = AddProfilePromptPhase::Live;
        true
    }

    /// Transitions the input window to a state that can be closed only once with the current
    /// successful or canceled command.
    pub fn finish_close(&mut self) -> bool {
        if self.phase != AddProfilePromptPhase::Handling {
            return false;
        }
        self.phase = AddProfilePromptPhase::Closed;
        true
    }
}

impl Default for AddProfilePromptState {
    fn default() -> Self {
        Self::new()
    }
}

/// This is the standard modal keyboard command translated by `IsDialogMessageW` .
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileDialogKeyboardCommand {
    /// This is the standard accept command generated by the Enter key.
    Accept,
    /// This is the standard cancel command generated by the Escape key.
    Cancel,
}

/// The behavior of the dialog box after processing a standard modal keyboard command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileDialogKeyboardResult {
    /// Ignores the current dialog box without inferring any mutations.
    Ignore,
    /// Closes the dialog box without creating a new action.
    CloseWithoutAction,
}

/// Safely converts a standard modal keyboard command into a safe dialog box result.
///
/// Escape closes with cancel, and Enter ignores it because there is no explicit default mutation
/// button. This function does not create profile actions or perform I/O.
pub const fn profile_dialog_keyboard_result(
    command: ProfileDialogKeyboardCommand,
) -> ProfileDialogKeyboardResult {
    match command {
        ProfileDialogKeyboardCommand::Accept => ProfileDialogKeyboardResult::Ignore,
        ProfileDialogKeyboardCommand::Cancel => ProfileDialogKeyboardResult::CloseWithoutAction,
    }
}

/// This is the cleanup task that the Win32 layer must perform when closing the modal profile
/// window.
///
/// The cleanup order removes the user data pointer, destroys the live window, and restores the
/// owner of this dialog box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModalCleanupAction {
    /// First, remove the `GWLP_USERDATA` pointer from the window.
    ClearWindowState,
    /// Then, destroy the modal window that is still alive.
    DestroyWindow,
    /// Restore the owner window that was disabled by this modal dialog.
    RestoreOwner,
}

/// This is the modal profile window and the platform-independent lifetime model for the owner.
///
/// The cleanup order is determined regardless of whether the Win32 call succeeds, and if the owner
/// has already been disabled, it is not recorded as a target for restoration because the modal
/// dialog does not own it.
#[derive(Clone, Debug)]
pub struct ModalDialogLifecycle {
    owner_present: bool,
    owner_was_enabled: bool,
    owner_disabled_by_dialog: bool,
    window_alive: bool,
}

impl ModalDialogLifecycle {
    /// Records the owner's presence and enabled state before the modal starts.
    pub const fn new(owner_present: bool, owner_was_enabled: bool) -> Self {
        Self {
            owner_present,
            owner_was_enabled,
            owner_disabled_by_dialog: false,
            window_alive: false,
        }
    }

    /// Records that the native window has been created and is now holding the user data pointer.
    pub fn window_created(&mut self) {
        self.window_alive = true;
    }

    /// Records that the native window has been destroyed, and that there is no need to remove
    /// pointers or destroy the window.
    pub fn window_destroyed(&mut self) {
        self.window_alive = false;
    }

    /// Returns whether the current modal should disable the owner window.
    pub const fn should_disable_owner(&self) -> bool {
        self.owner_present && self.owner_was_enabled && !self.owner_disabled_by_dialog
    }

    /// Records that the current modal has directly disabled the owner window.
    pub fn owner_disabled(&mut self) {
        if self.should_disable_owner() {
            self.owner_disabled_by_dialog = true;
        }
    }

    /// Returns the safe execution order of the necessary cleanup actions.
    pub fn cleanup_actions(&self) -> Vec<ModalCleanupAction> {
        let mut actions = Vec::with_capacity(3);
        if self.window_alive {
            actions.push(ModalCleanupAction::ClearWindowState);
            actions.push(ModalCleanupAction::DestroyWindow);
        }
        if self.owner_disabled_by_dialog {
            actions.push(ModalCleanupAction::RestoreOwner);
        }
        actions
    }
}

/// This is the pure model that determines the selection and active state of the profile dialog
/// controller.
///
/// Owns only the profile display copy and does not access the file, settings, or Codex processes.
/// Uses the same policy as Win32 layer and crucial tests.
#[derive(Clone, Debug)]
pub struct ProfileDialogController {
    profiles: Vec<UsageProfileView>,
    selected_index: Option<usize>,
    mutation_pending: bool,
}

impl ProfileDialogController {
    /// Creates a dialog model for the profile display copy and the current mutation state.
    ///
    /// Initializes the first selected item with the `selected` indicator, and if none exists,
    /// selects the first item. Allows empty lists and disables all command based on selection.
    pub fn new(profiles: &[UsageProfileView], mutation_pending: bool) -> Self {
        let selected_index = profiles
            .iter()
            .position(|profile| profile.selected)
            .or_else(|| (!profiles.is_empty()).then_some(0));
        Self {
            profiles: profiles.to_vec(),
            selected_index,
            mutation_pending,
        }
    }

    /// Returns whether additional commands are enabled based on the maximum number of profiles and
    /// the mutation state.
    pub fn can_add(&self) -> bool {
        !self.mutation_pending && self.profiles.len() < crate::MAX_USAGE_PROFILES
    }

    /// Returns whether the specified command can be executed from the currently selected profile.
    ///
    /// Disables all commands if a mutation operation is in progress. The system profile allows only
    /// renaming and login, and logout and delete are always denied.
    pub fn command_enabled(&self, command: ProfileDialogCommand) -> bool {
        if self.mutation_pending {
            return false;
        }
        self.selected_profile()
            .map(|profile| available_profile_actions(profile).contains(&command))
            .unwrap_or(false)
    }

    /// Selects the list index and returns whether the item is valid.
    ///
    /// If the index is out of range, it does not change the current selection.
    pub fn select(&mut self, index: usize) -> bool {
        if index >= self.profiles.len() {
            return false;
        }
        self.selected_index = Some(index);
        true
    }

    /// Reflects the latest display profile and mutation state in the open dialog box. Returns
    /// whether the list row has changed and the native list needs to be repopulated.
    ///
    /// If the current user's profile ID exists in the new copy, the selection is maintained. If the
    /// profile is deleted, the selection safely moves to the first item, or if there is no first
    /// item, it moves to it. Returns whether the list row has changed and the native list needs to
    /// be repopulated.
    pub fn refresh(&mut self, profiles: &[UsageProfileView], mutation_pending: bool) -> bool {
        let selected_id = self.selected_profile().map(|profile| profile.id);
        let profiles_changed = self.profiles != profiles;
        self.profiles = profiles.to_vec();
        self.selected_index = selected_id
            .and_then(|id| self.profiles.iter().position(|profile| profile.id == id))
            .or_else(|| self.profiles.iter().position(|profile| profile.selected))
            .or_else(|| (!self.profiles.is_empty()).then_some(0));
        self.mutation_pending = mutation_pending;
        profiles_changed
    }

    /// Returns the currently selected insensitive display profile.
    pub fn selected_profile(&self) -> Option<&UsageProfileView> {
        self.selected_index
            .and_then(|index| self.profiles.get(index))
    }

    /// Returns an immutable profile representation with the specified index. The profile is
    /// non-sensitive and is returned for display.
    ///
    /// `index` out of range returns `None` and does not modify the selection or perform I/O. The
    /// returned reference contains only the display fields of the `UsageProfileView` .
    pub fn profile_at(&self, index: usize) -> Option<&UsageProfileView> {
        self.profiles.get(index)
    }

    /// Validates additional input and transforms it into a type-specific operation.
    ///
    /// Returns `Ok(None)` if the maximum number of entries is reached or if a change is in
    /// progress. Returns `ProfileValidationError` if the input is invalid and does not perform any
    /// I/O.
    pub fn submit_add(
        &self,
        value: &str,
    ) -> Result<Option<ProfileDialogAction>, ProfileValidationError> {
        if !self.can_add() {
            return Ok(None);
        }
        validated_label(value).map(|label| Some(ProfileDialogAction::Add(label)))
    }

    /// Validates the input for renaming a selected profile and transforms it into a type-specific
    /// operation.
    ///
    /// Returns `Ok(None)` if a change is in progress or if no selection is present, without
    /// performing any actual setting changes.
    pub fn submit_rename(
        &self,
        value: &str,
    ) -> Result<Option<ProfileDialogAction>, ProfileValidationError> {
        if !self.command_enabled(ProfileDialogCommand::Rename) {
            return Ok(None);
        }
        let Some(profile) = self.selected_profile() else {
            return Ok(None);
        };
        validated_label(value).map(|label| Some(ProfileDialogAction::Rename(profile.id, label)))
    }

    /// Returns a type-specific operation only if the selection command is permitted and the user
    /// has completed the necessary confirmation.
    ///
    /// If `confirmed` is false, the operation is treated as a cancel. Renaming is performed with
    /// separate input validation, so it is not generated in this method.
    pub fn confirmed_command(
        &self,
        command: ProfileDialogCommand,
        confirmed: bool,
    ) -> Option<ProfileDialogAction> {
        if !confirmed || !self.command_enabled(command) {
            return None;
        }
        let id = self.selected_profile()?.id;
        match command {
            ProfileDialogCommand::Login => Some(ProfileDialogAction::Login(id)),
            ProfileDialogCommand::Logout => Some(ProfileDialogAction::Logout(id)),
            ProfileDialogCommand::Delete => Some(ProfileDialogAction::Delete(id)),
            ProfileDialogCommand::Rename => None,
        }
    }
}

/// Calculates the active state of the administrator control and modifies or enables the profile
/// management control based on the policy.
///
/// The native layer applies this mapping to all administrator buttons, so additional buttons are
/// only enabled when `can_add()` is true, and selection-based operations follow the standard
/// command availability rules.
pub fn profile_manager_control_enabled(
    controller: &ProfileDialogController,
    control: ProfileManagerControl,
) -> bool {
    match control {
        ProfileManagerControl::AddBelowList => controller.can_add(),
        ProfileManagerControl::Rename => controller.command_enabled(ProfileDialogCommand::Rename),
        ProfileManagerControl::Login => controller.command_enabled(ProfileDialogCommand::Login),
        ProfileManagerControl::Logout => controller.command_enabled(ProfileDialogCommand::Logout),
        ProfileManagerControl::Delete => controller.command_enabled(ProfileDialogCommand::Delete),
    }
}

/// Returns the allowed management commands based on the profile type and login status.
///
/// System profiles provide renaming and login functionality, while logout and deletion are only
/// available for administrator profiles. The calculation of the return value does not perform I/O
/// or environment changes.
pub fn available_profile_actions(profile: &UsageProfileView) -> Vec<ProfileDialogCommand> {
    let mut actions = Vec::with_capacity(5);
    let mutable_managed_profile =
        profile.managed && matches!(profile.id, UsageProfileId::Managed(_));
    actions.push(ProfileDialogCommand::Rename);
    actions.push(ProfileDialogCommand::Login);
    if mutable_managed_profile && !profile.login_required {
        actions.push(ProfileDialogCommand::Logout);
    }
    if mutable_managed_profile {
        actions.push(ProfileDialogCommand::Delete);
    }
    actions
}

/// Creates a set of safe display strings to be used in the profile manager row label, considering
/// the language.
///
/// Copies the name and existing localized summary, and returns the role marker as a separate
/// string, only if the user-defined name is the same as the default name to avoid duplicate labels.
/// Does not modify the profile or perform I/O.
pub fn profile_manager_row_label(profile: &UsageProfileView, language: Language) -> String {
    if profile.id != UsageProfileId::System {
        return profile.label.clone();
    }
    let marker = localized_text(LocalizationKey::UsageProfileSystem, language);
    if profile.label == marker {
        profile.label.clone()
    } else {
        format!("{} ({marker})", profile.label)
    }
}

/// Provides a collection of safe string representations to be passed to the `ProfileManagerRowText`
/// struct for display in the owner-draw row.
///
/// Copies the name and existing localized summary, and returns the role marker as a separate
/// string. Stores the email in memory and hides it in `Debug` .
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileManagerRowText {
    /// The email to display below the profile name. `None` if it cannot be retrieved.
    pub account_email: Option<crate::AccountEmail>,
    /// The user-specified or localized profile display name.
    pub name: String,
    /// The usage or login state summary provided by the caller.
    pub summary: String,
    /// A localized string with reset permissions and limits, formatted in a single line.
    pub details: String,
    /// A collection of static string markers to be passed to the `ProfileManagerRowText` struct for
    /// display in the owner-draw row.
    pub markers: Vec<&'static str>,
}

/// Creates the name, summary, and role marker for the profile manager row text.
///
/// `profile` must be a validated display model. If the name of the system profile is already the
/// same as the current language system name, duplicate labels are avoided, and a separate text
/// marker is added to the current display profile.
pub fn profile_manager_row_text(
    profile: &UsageProfileView,
    language: Language,
) -> ProfileManagerRowText {
    let system_marker = localized_text(LocalizationKey::UsageProfileSystem, language);
    let mut markers = Vec::with_capacity(2);
    if profile.id == UsageProfileId::System && profile.label != system_marker {
        markers.push(system_marker);
    }
    if profile.selected {
        markers.push(localized_text(
            LocalizationKey::UsageProfileDisplayed,
            language,
        ));
    }
    ProfileManagerRowText {
        account_email: profile.account_email.clone(),
        name: profile.label.clone(),
        summary: profile.summary.clone(),
        details: profile.details.clone(),
        markers,
    }
}

/// Creates a safe single-string representation for the native listbox and assistive technology.
///
/// The `profile` includes only the display name, localized system and current marker, and the
/// existing safety summary. The marker is enclosed in parentheses and separated by commas, and the
/// summary is preserved after an em dash. Empty markers or empty summaries are omitted, and if the
/// retrieved email is present, the name is inserted after it. The return value is for assistive
/// technology and is not logged. No access to the authentication file or I/O is performed.
pub fn profile_manager_accessible_row_text(
    profile: &UsageProfileView,
    language: Language,
) -> String {
    let copy = profile_manager_row_text(profile, language);
    let mut text = copy.name;
    if let Some(email) = copy.account_email {
        text.push_str(" — ");
        text.push_str(email.as_str());
    }
    if !copy.markers.is_empty() {
        text.push_str(" (");
        text.push_str(&copy.markers.join(", "));
        text.push(')');
    }
    if !copy.summary.trim().is_empty() {
        text.push_str(" — ");
        text.push_str(&copy.summary);
    }
    if !copy.details.trim().is_empty() {
        text.push_str(" — ");
        text.push_str(&copy.details);
    }
    text
}

/// Normalizes and validates the input label for the profile dialog box according to the public
/// profile name rules.
///
/// Leading and trailing whitespace is removed from the `value` , and if it is empty or exceeds the
/// limit or contains path characters, a `ProfileValidationError` is returned.
pub fn validated_label(value: &str) -> Result<String, ProfileValidationError> {
    normalize_profile_label(value)
}

/// Transforms the profile addition prompt command into a validated profile task.
///
/// The `value` is normalized and validated according to the public display name rules when `Submit`
/// is pressed. An invalid value is returned as a `ProfileValidationError` , which can display an
/// error in the UI without closing the input box. `Cancel` does not check the input value and
/// returns `Ok(None)` , and this function does not perform I/O.
pub fn add_profile_prompt_result(
    value: &str,
    command: AddProfilePromptCommand,
) -> Result<Option<ProfileDialogAction>, ProfileValidationError> {
    match command {
        AddProfilePromptCommand::Submit => {
            validated_label(value).map(|label| Some(ProfileDialogAction::Add(label)))
        }
        AddProfilePromptCommand::Cancel => Ok(None),
    }
}

/// Creates the browser login confirmation string for the selected display profile.
///
/// The `label` is used for display purposes only and is not used in logs, paths, or environments.
/// The returned phrase combines browser account verification with the existing Codex CLI and IDE
/// login non-change ranges.
pub fn profile_login_confirmation(label: &str, language: Language) -> String {
    format!(
        "{}\n\n{}: {label}\n{}",
        localized_text(LocalizationKey::UsageProfileConfirmBrowserAccount, language),
        localized_text(LocalizationKey::UsageProfileDisplayed, language),
        localized_text(LocalizationKey::UsageProfileCliIdeUnchanged, language),
    )
}

/// Creates the local data deletion confirmation string for the specified display profile.
///
/// The `label` is displayed only for user confirmation, and the returned phrase specifies the
/// constraint that the deleted data is not recoverable.
pub fn profile_delete_confirmation(label: &str, language: Language) -> String {
    format!(
        "{}\n\n{}: {label}\n{}",
        localized_text(LocalizationKey::UsageProfileDeleteConfirm, language),
        localized_text(LocalizationKey::UsageProfileDisplayed, language),
        localized_text(LocalizationKey::UsageProfileDeleteIrrecoverable, language),
    )
}

/// Displays the profile list in a modal dialog box and returns a single type-specific operation.
///
/// The `profiles` is a memory-only copy of the display state, which may include validated emails,
/// and does not write to files or logs. If `mutation_pending` is true, all control changes are
/// disabled. On non-Windows platforms, it returns `Unsupported` without side effects.
pub fn show_profile_manager(
    profiles: &[UsageProfileView],
    mutation_pending: bool,
    language: Language,
) -> io::Result<Option<ProfileDialogAction>> {
    #[cfg(windows)]
    {
        platform::show_profile_manager(profiles, mutation_pending, language)
    }
    #[cfg(not(windows))]
    {
        let _ = (profiles, mutation_pending, language);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native Windows profile dialog is unavailable",
        ))
    }
}

/// Displays the open profile manager window to reflect the latest non-sensitive display state from
/// the backend.
///
/// The `refresh` is called on a short timer tick in the UI thread and should not perform file or
/// Codex I/O. The returned profile list should only contain the display information allowed by
/// `UsageProfileView` .
#[cfg(windows)]
pub(crate) unsafe fn show_profile_manager_owned_live(
    owner: windows::Win32::Foundation::HWND,
    profiles: &[UsageProfileView],
    mutation_pending: bool,
    language: Language,
    refresh: &mut dyn FnMut() -> (Vec<UsageProfileView>, bool),
) -> io::Result<Option<ProfileDialogAction>> {
    platform::show_profile_manager_owned(owner, profiles, mutation_pending, language, Some(refresh))
}

/// Uses the hidden message loop window as the owner to confirm the browser login of the selected
/// profile once.
///
/// The `label` is displayed only in the confirmation window, and the phrase guides the user on the
/// Codex CLI and IDE logins not changing. Actual login and browser operations are not performed.
/// The message flow of the usage profile is displayed according to the contract of placing it by
/// route.
///
/// The `route` is used to distinguish the call source, and `owner` , phrase, title, and button
/// style are passed to the platform's common message box boundary. The `language` is applied to the
/// default button phrase. The return value preserves the original `MessageBoxW` result.
///
/// # Safety
///
/// A nonzero `owner` must be a valid Win32 window handle for the duration of the call. This
/// function runs the nested message loop of `MessageBoxW` synchronously.
#[cfg(windows)]
pub(crate) unsafe fn show_profile_message(
    route: ProfileMessageRoute,
    owner: windows::Win32::Foundation::HWND,
    message: &str,
    title: &str,
    style: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE,
    language: Language,
) -> io::Result<windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_RESULT> {
    match profile_message_placement(route) {
        ProfileMessagePlacement::Centered => {
            show_centered_profile_message(owner, message, title, style, language)
        }
    }
}

/// Displays the usage profile message box in the center of the selected work area.
///
/// If a valid and visible `owner` exists, use the monitor of that window; otherwise, use the cursor
/// monitor. Monitor retrieval, hook installation, and window movement failures are safely backed up
/// to the Windows default layout. The default button text applies the `language` .
///
/// # Safety
///
/// A nonzero `owner` must be a Win32 window handle valid for the duration of the call. This
/// function runs the nested message loop of `MessageBoxW` synchronously.
#[cfg(windows)]
pub(crate) unsafe fn show_centered_profile_message(
    owner: windows::Win32::Foundation::HWND,
    message: &str,
    title: &str,
    style: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE,
    language: Language,
) -> io::Result<windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_RESULT> {
    platform::show_centered_profile_message(owner, message, title, style, language)
}

#[cfg(windows)]
pub(crate) unsafe fn confirm_profile_login_owned(
    owner: windows::Win32::Foundation::HWND,
    label: &str,
    language: Language,
) -> io::Result<bool> {
    platform::confirm_profile_login_owned(owner, label, language)
}

/// Confirms whether to start the browser login of the selected profile.
///
/// The confirmation window guides the user on the Codex CLI and IDE logins not changing. On
/// non-Windows platforms, it returns `Unsupported` without side effects.
pub fn confirm_profile_login(language: Language) -> io::Result<bool> {
    #[cfg(windows)]
    {
        platform::confirm_profile_login(language)
    }
    #[cfg(not(windows))]
    {
        let _ = language;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native Windows profile confirmation is unavailable",
        ))
    }
}

/// Confirms whether to delete the local profile data for the specified display name.
///
/// The `label` is used only in the screen phrase and is not converted to path, class name, or
/// command ID. On non-Windows platforms, it returns `Unsupported` without side effects.
pub fn confirm_profile_delete(label: &str, language: Language) -> io::Result<bool> {
    #[cfg(windows)]
    {
        platform::confirm_profile_delete(label, language)
    }
    #[cfg(not(windows))]
    {
        let _ = (label, language);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native Windows profile confirmation is unavailable",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_dialog_centers_a_standard_manager_in_the_work_area() {
        let origin = centered_dialog_origin(
            DialogWorkArea::new(0, 0, 1920, 1040),
            DialogWindowSize::new(650, 410),
        );

        assert_eq!(origin, DialogOrigin::new(635, 315));
    }

    #[test]
    fn centered_dialog_preserves_negative_secondary_monitor_coordinates() {
        let origin = centered_dialog_origin(
            DialogWorkArea::new(-1920, -40, 0, 1000),
            DialogWindowSize::new(513, 401),
        );

        assert_eq!(origin, DialogOrigin::new(-1217, 279));
    }

    #[test]
    fn centered_dialog_rounds_odd_dimensions_down_from_the_work_area_start() {
        let origin = centered_dialog_origin(
            DialogWorkArea::new(10, 15, 1931, 1056),
            DialogWindowSize::new(651, 411),
        );

        assert_eq!(origin, DialogOrigin::new(645, 330));
    }

    #[test]
    fn centered_dialog_anchors_an_oversized_window_at_the_work_area_start() {
        let origin = centered_dialog_origin(
            DialogWorkArea::new(100, 50, 2020, 1090),
            DialogWindowSize::new(2000, 1200),
        );

        assert_eq!(origin, DialogOrigin::new(100, 50));
    }
}
