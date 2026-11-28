//! Models the native window lifetime and recovery decision in a pure state.

/// The reason Explorer or a timer requested a recovery check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryEvent {
    /// Explorer has recreated the taskbar.
    TaskbarCreated,
    /// Periodic status checks.
    Timer,
}

/// The recovery action needed for the current widget state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryDecision {
    /// Keeps the current widget as is.
    Keep,
    /// Reapplies the current display policy to the existing widget.
    Reapply,
    /// Creates a new widget and applies the display policy.
    RecreateAndApply,
    /// The widget is not needed because the current hidden policy is in effect.
    NoWidgetNeeded,
}

/// The native resource cleanup action to perform on shutdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupAction {
    /// Stops the window timer.
    StopTimer,
    /// Removes the tray icon.
    RemoveTray,
    /// Destroys the widget window.
    DestroyWidget,
    /// Destroys the hidden owner window.
    DestroyOwner,
}

/// Native lifecycle with ownership and recent taskbar connection status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeLifecycle {
    owner_exists: bool,
    widget_exists: bool,
    timer_active: bool,
    tray_exists: bool,
    widget_was_taskbar_owned: bool,
}

impl NativeLifecycle {
    /// Records the creation of a hidden owner window.
    pub fn owner_created(&mut self) {
        self.owner_exists = true;
    }

    /// Records the creation of a widget window.
    pub fn widget_created(&mut self) {
        self.widget_exists = true;
        self.widget_was_taskbar_owned = false;
    }

    /// Records the start of a timer.
    pub fn timer_started(&mut self) {
        self.timer_active = true;
    }

    /// Records the creation of a tray icon.
    pub fn tray_created(&mut self) {
        self.tray_exists = true;
    }

    /// Records that the widget has become a child of the taskbar.
    pub fn widget_attached_to_taskbar(&mut self) {
        self.widget_was_taskbar_owned = true;
    }

    /// Records that the widget handle has been invalidated by `WM_NCDESTROY` .
    pub fn widget_destroyed(&mut self) {
        self.widget_exists = false;
    }

    /// Returns the appropriate action based on the current state and recovery event.
    pub fn recovery_decision(
        &self,
        event: RecoveryEvent,
        widget_visible: bool,
    ) -> RecoveryDecision {
        if !self.widget_exists {
            return if widget_visible || self.widget_was_taskbar_owned {
                RecoveryDecision::RecreateAndApply
            } else {
                RecoveryDecision::NoWidgetNeeded
            };
        }
        if matches!(event, RecoveryEvent::TaskbarCreated) {
            RecoveryDecision::Reapply
        } else {
            RecoveryDecision::Keep
        }
    }

    /// Returns the resources owned by the current owner in a safe shutdown order.
    pub fn cleanup_actions(&self) -> Vec<CleanupAction> {
        let mut actions = Vec::with_capacity(4);
        if self.timer_active {
            actions.push(CleanupAction::StopTimer);
        }
        if self.tray_exists {
            actions.push(CleanupAction::RemoveTray);
        }
        if self.widget_exists {
            actions.push(CleanupAction::DestroyWidget);
        }
        if self.owner_exists {
            actions.push(CleanupAction::DestroyOwner);
        }
        actions
    }
}
