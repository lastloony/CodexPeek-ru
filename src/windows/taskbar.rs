//! Supports taskbar widget placement and native connection.

use super::{
    taskbar_widget::{TASKBAR_MIN_WIDTH_LOGICAL, TASKBAR_WIDTH_LOGICAL},
    widget::{logical_to_physical, Rect},
};
use std::fmt;

const WS_CHILD_VALUE: u32 = 0x4000_0000;
const WS_POPUP_VALUE: u32 = 0x8000_0000;
const WS_CLIPSIBLINGS_VALUE: u32 = 0x0400_0000;

/// Taskbar and notification area screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskbarGeometry {
    /// Taskbar screen coordinates.
    pub taskbar: Rect,
    /// Notification area screen coordinates.
    pub notification: Rect,
    /// The area that a widget cannot encroach upon for the taskbar.
    pub occupied: Option<Rect>,
}

/// The reasons why taskbar placement cannot be performed safely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskbarPlacementError {
    /// Vertical taskbars are not supported.
    VerticalTaskbar,
    /// There is no space to place the widget in front of the notification area.
    InsufficientSpace,
}

/// Calculates the child coordinates for the taskbar that do not overlap with the notification area.
pub fn place_taskbar_widget(
    geometry: TaskbarGeometry,
    widget_size: (i32, i32),
    minimum_width: i32,
    offset: i32,
) -> Result<Rect, TaskbarPlacementError> {
    if offset < 0 {
        return Err(TaskbarPlacementError::InsufficientSpace);
    }
    if geometry.taskbar.height() > geometry.taskbar.width() {
        return Err(TaskbarPlacementError::VerticalTaskbar);
    }
    let right = geometry.notification.left.saturating_sub(offset);
    let preferred_left = right.saturating_sub(widget_size.0);
    let occupied_right = geometry
        .occupied
        .map(|occupied| occupied.right)
        .unwrap_or(geometry.taskbar.left)
        .max(geometry.taskbar.left);
    let left = preferred_left.max(occupied_right);
    if widget_size.0 <= 0
        || widget_size.1 <= 0
        || minimum_width <= 0
        || minimum_width > widget_size.0
        || right.saturating_sub(left) < minimum_width
        || left < geometry.taskbar.left
        || right > geometry.taskbar.right
        || widget_size.1 > geometry.taskbar.height()
    {
        return Err(TaskbarPlacementError::InsufficientSpace);
    }
    Ok(Rect::new(
        left,
        geometry.taskbar.top,
        right,
        geometry.taskbar.top + widget_size.1,
    ))
}

/// Returns the minimum physical width a widget can be reduced to in the target DPI.
pub fn taskbar_widget_minimum_width(dpi: u32) -> i32 {
    logical_to_physical(TASKBAR_MIN_WIDTH_LOGICAL, dpi)
}

/// Returns the physical size of a cropped widget, sized to fit the taskbar height.
///
/// The `taskbar_height` and returned value are physical pixels, and `dpi` is the DPI of the target
/// taskbar. It rejects heights exceeding 48 logical pixels and less than 36 logical pixels, which
/// would make the 2-row cropped renderer unreadable.
pub fn taskbar_widget_size(
    taskbar_height: i32,
    dpi: u32,
) -> Result<(i32, i32), TaskbarPlacementError> {
    let minimum_height = logical_to_physical(36, dpi);
    if taskbar_height < minimum_height {
        Err(TaskbarPlacementError::InsufficientSpace)
    } else {
        Ok((
            logical_to_physical(TASKBAR_WIDTH_LOGICAL, dpi),
            taskbar_height.min(logical_to_physical(48, dpi)),
        ))
    }
}

/// Transforms the previous top-level window style into a taskbar child window style.
///
/// Removes the popup flag from `previous_style` and returns the value set for the child window and
/// sibling clipping flags.
const fn taskbar_child_style(previous_style: u32) -> u32 {
    (previous_style & !WS_POPUP_VALUE) | WS_CHILD_VALUE | WS_CLIPSIBLINGS_VALUE
}

/// Indicates a failed stage in the taskbar attachment transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum TaskbarAttachmentStage {
    /// ReadOriginalStyle
    ReadOriginalStyle,
    /// ReadOriginalParent
    ReadOriginalParent,
    /// ApplyChildStyle
    ApplyChildStyle,
    /// VerifyChildStyle
    VerifyChildStyle,
    /// SetParent
    SetParent,
    /// VerifyParent
    VerifyParent,
    /// Applies the position and frame for the taskbar attachment.
    SetPosition,
}

/// The public trait for the taskbar attachment backend.
///
/// Forces the test implementation with the Windows implementation to run in the same order and
/// rollback logic.
#[doc(hidden)]
pub trait TaskbarAttachmentBackend {
    /// A copyable value identifying the parent window.
    type Parent: Copy + Eq;
    /// An error type that describes the cause of a window manipulation failure, implementing
    /// `fmt::Display` .
    type Error: fmt::Display;

    /// Reads the current style.
    fn read_style(&mut self) -> Result<u32, Self::Error>;
    /// Reads the current parent window, returning `None` if it is the top-level window.
    fn read_parent(&mut self) -> Result<Option<Self::Parent>, Self::Error>;
    /// Sets the window style.
    fn set_style(&mut self, style: u32) -> Result<(), Self::Error>;
    /// Sets the parent window, returning `None` to revert to the top-level window.
    fn set_parent(&mut self, parent: Option<Self::Parent>) -> Result<(), Self::Error>;
    /// Applies the calculated taskbar position and frame changes.
    fn set_position(&mut self) -> Result<(), Self::Error>;
    /// Refreshes the frame by recalculating the non-client frame.
    fn refresh_frame(&mut self) -> Result<(), Self::Error>;
}

/// An error that preserves both taskbar connection failure and rollback failure.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct TaskbarAttachmentError {
    failed_stage: TaskbarAttachmentStage,
    operation_error: String,
    rollback_error: Option<String>,
}

impl TaskbarAttachmentError {
    /// Returns the stage of the first failed connection.
    pub const fn failed_stage(&self) -> TaskbarAttachmentStage {
        self.failed_stage
    }

    /// Returns whether an error occurred during the process of restoring the original parent and
    /// style.
    pub const fn rollback_failed(&self) -> bool {
        self.rollback_error.is_some()
    }
}

impl fmt::Display for TaskbarAttachmentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "taskbar attachment {:?} failed: {}",
            self.failed_stage, self.operation_error
        )?;
        if let Some(rollback_error) = &self.rollback_error {
            write!(formatter, "; rollback failed: {rollback_error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for TaskbarAttachmentError {}

/// Applies taskbar child style, parent, and position in order, and rolls back to the original state
/// if a failure occurs.
///
/// `backend` is the actual or test window manipulator, and `target_parent` is the taskbar to
/// connect to. If successful, all stages have passed read validation; if failed, it returns the
/// initial failure stage and the rollback error together.
#[doc(hidden)]
pub fn run_taskbar_attachment<B: TaskbarAttachmentBackend>(
    backend: &mut B,
    target_parent: B::Parent,
) -> Result<(), TaskbarAttachmentError> {
    let original_style = backend
        .read_style()
        .map_err(|error| TaskbarAttachmentError {
            failed_stage: TaskbarAttachmentStage::ReadOriginalStyle,
            operation_error: error.to_string(),
            rollback_error: None,
        })?;
    let original_parent = backend
        .read_parent()
        .map_err(|error| TaskbarAttachmentError {
            failed_stage: TaskbarAttachmentStage::ReadOriginalParent,
            operation_error: error.to_string(),
            rollback_error: None,
        })?;
    let child_style = taskbar_child_style(original_style);
    let operation = (|| -> Result<(), (TaskbarAttachmentStage, String)> {
        backend
            .set_style(child_style)
            .map_err(|error| stage_error(TaskbarAttachmentStage::ApplyChildStyle, error))?;
        let style = backend
            .read_style()
            .map_err(|error| stage_error(TaskbarAttachmentStage::VerifyChildStyle, error))?;
        if style != child_style {
            return Err((
                TaskbarAttachmentStage::VerifyChildStyle,
                format!("style mismatch: expected {child_style:#x}, got {style:#x}"),
            ));
        }
        backend
            .set_parent(Some(target_parent))
            .map_err(|error| stage_error(TaskbarAttachmentStage::SetParent, error))?;
        let parent = backend
            .read_parent()
            .map_err(|error| stage_error(TaskbarAttachmentStage::VerifyParent, error))?;
        if parent != Some(target_parent) {
            return Err((
                TaskbarAttachmentStage::VerifyParent,
                "parent verification mismatch".to_owned(),
            ));
        }
        backend
            .set_position()
            .map_err(|error| stage_error(TaskbarAttachmentStage::SetPosition, error))
    })();
    operation.map_err(|(failed_stage, operation_error)| {
        attachment_failure(
            backend,
            failed_stage,
            operation_error,
            original_parent,
            original_style,
        )
    })
}

fn stage_error(
    stage: TaskbarAttachmentStage,
    error: impl fmt::Display,
) -> (TaskbarAttachmentStage, String) {
    (stage, error.to_string())
}

fn attachment_failure<B: TaskbarAttachmentBackend>(
    backend: &mut B,
    failed_stage: TaskbarAttachmentStage,
    operation_error: String,
    original_parent: Option<B::Parent>,
    original_style: u32,
) -> TaskbarAttachmentError {
    TaskbarAttachmentError {
        failed_stage,
        operation_error,
        rollback_error: rollback_attachment(backend, original_parent, original_style),
    }
}

fn rollback_attachment<B: TaskbarAttachmentBackend>(
    backend: &mut B,
    original_parent: Option<B::Parent>,
    original_style: u32,
) -> Option<String> {
    let mut errors = Vec::new();
    if let Err(error) = backend.set_parent(original_parent) {
        errors.push(error.to_string());
    }
    match backend.read_parent() {
        Ok(parent) if parent == original_parent => {}
        Ok(_) => errors.push("parent rollback verification mismatch".to_owned()),
        Err(error) => errors.push(error.to_string()),
    }
    if let Err(error) = backend.set_style(original_style) {
        errors.push(error.to_string());
    }
    match backend.read_style() {
        Ok(style) if style == original_style => {}
        Ok(_) => errors.push("style rollback verification mismatch".to_owned()),
        Err(error) => errors.push(error.to_string()),
    }
    if let Err(error) = backend.refresh_frame() {
        errors.push(error.to_string());
    }
    (!errors.is_empty()).then(|| errors.join(", "))
}

/// This indicates whether the widget is attached to the taskbar or in a detached floating state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum WidgetSurface<T> {
    /// It represents the state where the widget is connected to the specified taskbar target.
    Attached(T),
    /// It is the top-level floating window state, detached from the taskbar.
    Detached,
}

/// This is the window computation boundary used by the adjuster to maintain the widget window even
/// when taskbar attachment fails.
///
/// Implementations should immediately reflect detached windows created with `create_detached` in
/// the `surfaces` and update the surface state after successful attach/detach. All methods must
/// perform short window computations on the UI thread and should not perform file or network I/O.
#[doc(hidden)]
pub trait WidgetSurfaceBackend {
    /// This is the window handle type to identify the window during adjustment.
    type Window: Copy + Eq;
    /// This is the target identifier type for the taskbar.
    type Target: Copy + Eq;
    /// This is an error format for window creation, connection, placement, or cleanup failures.
    type Error;

    /// Returns a copy of the currently alive window and the actual surface state.
    fn surfaces(&self) -> Vec<(Self::Window, WidgetSurface<Self::Target>)>;
    /// Creates a detached floating widget at a safe top-most position and returns its handle.
    fn create_detached(&mut self) -> Result<Self::Window, Self::Error>;
    /// Attaches an existing floating window to the specified taskbar.
    fn attach(&mut self, window: Self::Window, target: Self::Target) -> Result<(), Self::Error>;
    /// Restores a given window to its top-most floating state and a safe position.
    fn detach(&mut self, window: Self::Window) -> Result<(), Self::Error>;
    /// Destroys a window that is no longer needed.
    fn destroy(&mut self, window: Self::Window) -> Result<(), Self::Error>;
}

/// Adjusts the current taskbar target and widget window, returning a recoverable attach error.
///
/// If the target is absent or one or more attaches fail, it maintains exactly one floating window.
/// After the target appears, it reuses the existing attached window and the fallback window, thus
/// preventing the creation of duplicate windows. The returned vector contains only attach errors
/// recovered as a floating fallback. Creation, detachment, and destruction failures are immediately
/// returned as `Err` .
#[doc(hidden)]
pub fn reconcile_widget_surfaces<B>(
    backend: &mut B,
    targets: &[B::Target],
) -> Result<Vec<B::Error>, B::Error>
where
    B: WidgetSurfaceBackend,
{
    let current = backend.surfaces();
    if (!targets.is_empty() && surfaces_match_targets(&current, targets))
        || (targets.is_empty()
            && current.len() == 1
            && matches!(current[0].1, WidgetSurface::Detached))
    {
        return Ok(Vec::new());
    }

    if targets.is_empty() {
        let keep = current
            .iter()
            .find(|(_, surface)| matches!(surface, WidgetSurface::Detached))
            .or_else(|| current.first())
            .copied();
        let (window, surface) = match keep {
            Some(existing) => existing,
            None => {
                let window = backend.create_detached()?;
                (window, WidgetSurface::Detached)
            }
        };
        if !matches!(surface, WidgetSurface::Detached) {
            backend.detach(window)?;
        }
        for (candidate, _) in current {
            if candidate != window {
                backend.destroy(candidate)?;
            }
        }
        return Ok(Vec::new());
    }

    let mut attached_targets = Vec::new();
    let mut detached = None;
    for (window, surface) in current {
        match surface {
            WidgetSurface::Attached(target)
                if targets.contains(&target) && !attached_targets.contains(&target) =>
            {
                attached_targets.push(target);
            }
            WidgetSurface::Detached if detached.is_none() => detached = Some(window),
            _ => backend.destroy(window)?,
        }
    }
    if attached_targets.len() == targets.len() {
        if let Some(window) = detached {
            backend.destroy(window)?;
        }
        return Ok(Vec::new());
    }

    let mut errors = Vec::new();
    let mut fallback_locked = false;
    for target in targets.iter().copied() {
        if attached_targets.contains(&target) {
            continue;
        }
        let window = if !fallback_locked {
            detached
                .take()
                .map(Ok)
                .unwrap_or_else(|| backend.create_detached())?
        } else {
            backend.create_detached()?
        };
        match backend.attach(window, target) {
            Ok(()) => attached_targets.push(target),
            Err(error) => {
                errors.push(error);
                if detached.is_none() {
                    detached = Some(window);
                    fallback_locked = true;
                } else {
                    backend.destroy(window)?;
                }
                if attached_targets.is_empty() {
                    break;
                }
            }
        }
    }
    Ok(errors)
}

fn surfaces_match_targets<W: Copy + Eq, T: Copy + Eq>(
    surfaces: &[(W, WidgetSurface<T>)],
    targets: &[T],
) -> bool {
    surfaces.len() == targets.len()
        && surfaces
            .iter()
            .zip(targets)
            .all(|((_, surface), target)| *surface == WidgetSurface::Attached(*target))
}

#[cfg(windows)]
mod platform;

#[cfg(windows)]
pub(crate) use platform::{
    attach_to_taskbar, reposition_taskbar_widget, TaskbarObserver, TaskbarTarget,
    TASKBAR_LAYOUT_CHANGED,
};

#[cfg(windows)]
/// Verifies whether a supported horizontal taskbar and notification area are available.
pub use platform::taskbar_available;

#[cfg(not(windows))]
/// Taskbars cannot be used on platforms other than Windows.
pub fn taskbar_available() -> bool {
    false
}
