//! Represents the usage area representation and DPI layout for the taskbar widget.

use super::{
    widget::logical_to_physical, ConsumptionPaceState, UsageRowView, WidgetDataState,
    WidgetViewModel,
};
use crate::windows::widget::Rect;

/// Defines the logical width of the widget when there is free space on the taskbar. The constant is
/// 208.
pub const TASKBAR_WIDTH_LOGICAL: i32 = 208;

/// Specifies the minimum logical width required to maintain content while ensuring the taskbar icon
/// does not overlap.
pub const TASKBAR_MIN_WIDTH_LOGICAL: i32 = 88;

/// Describes the widget surface layout, separating the profile header and existing abbreviated text
/// based on the connection status of the widget to the taskbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WidgetSurfaceLayout {
    /// Indicates the area to display the selected profile name when the floating widget is
    /// separated.
    pub profile_header: Option<Rect>,
    /// Represents the area occupied by the existing abbreviated usage text.
    pub content: Rect,
}

/// Calculates the appropriate surface layout for the widget's taskbar connection status.
///
/// If `attached_to_taskbar` is true, does not modify the existing text area by even one pixel.
/// Otherwise, reserves space for the selection profile header and coordinates are physical pixels.
pub fn widget_surface_layout(
    width: i32,
    height: i32,
    dpi: u32,
    attached_to_taskbar: bool,
) -> WidgetSurfaceLayout {
    let width = width.max(0);
    let height = height.max(0);
    if attached_to_taskbar {
        return WidgetSurfaceLayout {
            profile_header: None,
            content: Rect::new(0, 0, width, height),
        };
    }

    let header_bottom = logical_to_physical(18, dpi).min(height);
    let horizontal_inset = logical_to_physical(8, dpi).min(width / 2);
    let header_top = logical_to_physical(2, dpi).min(header_bottom);
    WidgetSurfaceLayout {
        profile_header: Some(Rect::new(
            horizontal_inset,
            header_top,
            width - horizontal_inset,
            header_bottom,
        )),
        content: Rect::new(0, header_bottom, width, height),
    }
}

/// Returns the selected profile name to display when the profile header is provided, given a
/// `WidgetViewModel` and a `WidgetSurfaceLayout` .
///
/// Returns `None` when the widget is connected to the taskbar or has an empty label. The returned
/// string is owned by the `WidgetViewModel` and does not create new paths or account identifiers.
pub fn profile_header_text(view: &WidgetViewModel, layout: WidgetSurfaceLayout) -> Option<&str> {
    layout
        .profile_header
        .and((!view.usage_profile_label.is_empty()).then_some(view.usage_profile_label.as_str()))
}

/// Moves the hover brightness approximately 150ms from the current value to the target value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HoverTransition {
    value: u8,
    target: u8,
}

/// Determines if native refresh is needed based on whether the stored UTF-16 tooltip and the new
/// string differ.
///
/// Returns `false` for identical strings to avoid unnecessary refresh messages being sent to the
/// Windows tooltip when it is already being displayed. Does not modify the ownership of the input
/// buffer or the string termination style.
pub(crate) fn tooltip_text_needs_update(previous: &[u16], next: &[u16]) -> bool {
    previous != next
}

impl HoverTransition {
    /// Sets the new target based on whether the mouse is hovering and maintains the current value.
    pub fn set_hovered(&mut self, hovered: bool) {
        self.target = if hovered { u8::MAX } else { 0 };
    }

    /// Advances the widget by one frame and returns whether additional frames are needed.
    pub fn tick(&mut self) -> bool {
        if self.value == self.target {
            return false;
        }
        if self.value < self.target {
            self.value = self.value.saturating_add(26).min(self.target);
        } else {
            self.value = self.value.saturating_sub(26).max(self.target);
        }
        self.value != self.target
    }

    /// Returns the current hover brightness value.
    pub const fn value(self) -> u8 {
        self.value
    }
}

/// Represents the risk expression used in the taskbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskbarRisk {
    /// Indicates that usage is less than 70%.
    Healthy,
    /// Indicates that usage is between 70% and 90% (exclusive).
    Warning,
    /// Indicates that usage is greater than or equal to 90%.
    Critical,
    /// Indicates that the initial usage is being loaded.
    Loading,
    /// Indicates that the recent query failed.
    Error,
}

impl TaskbarRisk {
    /// Converts the usage percentage into the taskbar-specific risk stage.
    pub fn from_percent(percent: f64) -> Self {
        if percent >= 90.0 {
            Self::Critical
        } else if percent >= 70.0 {
            Self::Warning
        } else {
            Self::Healthy
        }
    }
}

/// Represents the consumption rate or query state expressed by the taskbar's upper-left status
/// point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskbarIndicator {
    /// Allows for comfortable consumption speed during initialization.
    Comfortable,
    /// Allows for normal consumption speed during initialization.
    Normal,
    /// Presents a fast consumption speed with potential issues during initialization.
    Fast,
    /// Represents a neutral state that cannot be measured or evaluated.
    Neutral,
    /// Indicates an error state due to a failed recent query.
    Error,
}

/// Provides a visual state that separates the status dot and progress bar to maintain distinct
/// meanings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskbarVisualState {
    /// Represents the status dot or error indication.
    pub indicator: TaskbarIndicator,
    /// Represents the risk stage for the current usage progress bar.
    pub progress_risk: TaskbarRisk,
}

/// Transforms the widget's view model into a visual state consisting of the status dot and current
/// usage progress bar.
///
/// Prioritizes query errors and loading over the status dot, and the progress bar uses the primary
/// usage window with an irrelevant query state. If no rows are available to display, it returns a
/// loading color.
pub fn taskbar_visual_state(view: &WidgetViewModel) -> TaskbarVisualState {
    let progress_risk = select_weekly_row(view.primary.as_ref(), view.secondary.as_ref())
        .map(|row| TaskbarRisk::from_percent(row.used_percent))
        .unwrap_or(TaskbarRisk::Loading);
    let indicator = match view.data_state {
        WidgetDataState::Error => TaskbarIndicator::Error,
        WidgetDataState::Loading => TaskbarIndicator::Neutral,
        WidgetDataState::Ready => match view.consumption_pace.state {
            ConsumptionPaceState::Comfortable => TaskbarIndicator::Comfortable,
            ConsumptionPaceState::Normal => TaskbarIndicator::Normal,
            ConsumptionPaceState::Fast | ConsumptionPaceState::Exhausted => TaskbarIndicator::Fast,
            ConsumptionPaceState::Measuring
            | ConsumptionPaceState::InsufficientActivity
            | ConsumptionPaceState::Unavailable
            | ConsumptionPaceState::Disabled => TaskbarIndicator::Neutral,
        },
    };
    TaskbarVisualState {
        indicator,
        progress_risk,
    }
}

/// Selects the weekly row as the primary value, and if no weekly row is available, it returns the
/// unique default window.
pub fn select_weekly_row<'a>(
    primary: Option<&'a UsageRowView>,
    secondary: Option<&'a UsageRowView>,
) -> Option<&'a UsageRowView> {
    secondary.or(primary)
}

/// Returns two usage windows in 5-hour priority order to display in the taskbar content.
///
/// Places the `primary` window in the first row if it exists, and the `secondary` window in the
/// second row. For accounts without a default window, it elevates the secondary window to the first
/// row to avoid empty rows.
pub fn taskbar_rows<'a>(
    primary: Option<&'a UsageRowView>,
    secondary: Option<&'a UsageRowView>,
) -> [Option<&'a UsageRowView>; 2] {
    match primary {
        Some(primary) => [Some(primary), secondary],
        None => [secondary, None],
    }
}

/// Calculates the actual filled width using the progress bar width and display percentage.
///
/// Limits the display percentage to 0-100%, and handles invalid negative or excessive values to
/// prevent drawing outside the layout.
pub(crate) fn progress_fill_width(width: i32, display_percent: f64) -> i32 {
    (f64::from(width) * display_percent.clamp(0.0, 100.0) / 100.0).round() as i32
}

/// Represents the stage of rendering the taskbar widget to fit the available width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskbarLayoutMode {
    /// Displays the status dot and the usage rates of the two usage windows with their period
    /// labels.
    Full,
    /// Displays the usage rates of the status dot and the two usage windows, omitting the period
    /// labels.
    Compact,
    /// Displays only the usage rate of the first usage window in the center.
    Minimal,
}

/// Represents the fixed area of the taskbar glass widget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskbarLayout {
    /// Represents the rendering stage adapted to the current width.
    pub mode: TaskbarLayoutMode,
    /// Represents the entire client area.
    pub window: Rect,
    /// Represents the status dot area.
    pub dot: Option<Rect>,
    /// Represents the label area for the first usage window (typically 5 hours).
    pub label: Option<Rect>,
    /// The second usage window (typically weekly) label area.
    pub secondary_label: Option<Rect>,
    /// The right fixed percentage area of the first usage window.
    pub percent: Rect,
    /// The right fixed percentage area of the second usage window.
    pub secondary_percent: Option<Rect>,
    /// The progress bar area of the first usage window.
    pub progress: Rect,
    /// The progress bar area of the second usage window.
    pub secondary_progress: Option<Rect>,
}

impl TaskbarLayout {
    /// Calculates the fixed areas according to the actual client size and DPI.
    pub fn for_size(width: i32, height: i32, dpi: u32) -> Self {
        Self::for_rows(width, height, dpi, true)
    }

    /// Calculates the fixed areas according to the actual client size and the number of rows to
    /// display, DPI, and whether the secondary area should be included.
    pub(crate) fn for_rows(width: i32, height: i32, dpi: u32, include_secondary: bool) -> Self {
        let scale = |value| logical_to_physical(value, dpi);
        let mode = if width >= scale(140) {
            TaskbarLayoutMode::Full
        } else if width >= scale(100) {
            TaskbarLayoutMode::Compact
        } else {
            TaskbarLayoutMode::Minimal
        };
        let inset = scale(11).min((width / 4).max(1));
        let row_count = if mode == TaskbarLayoutMode::Minimal || !include_secondary {
            1
        } else {
            2
        };
        let top_padding = scale(2).max(1).min(height.max(1));
        let bottom_padding = scale(3)
            .max(1)
            .min(height.saturating_sub(top_padding).max(1));
        let row_gap = if row_count == 2 { scale(2).max(1) } else { 0 };
        let available_height = height
            .saturating_sub(top_padding)
            .saturating_sub(bottom_padding)
            .saturating_sub(row_gap)
            .max(row_count);
        let primary_row_height = (available_height / row_count).max(1);
        let secondary_row_height = (available_height - primary_row_height).max(1);
        let primary_top = top_padding;
        let primary_bottom = primary_top + primary_row_height;
        let secondary_top = primary_bottom + row_gap;
        let secondary_bottom = secondary_top + secondary_row_height;
        let progress_height = scale(2).max(1).min(
            (primary_row_height
                .min(secondary_row_height)
                .saturating_sub(2))
            .max(1),
        );
        let primary_progress_top = primary_bottom.saturating_sub(progress_height);
        let secondary_progress_top = secondary_bottom.saturating_sub(progress_height);
        let primary_text_bottom = primary_progress_top
            .saturating_sub(1)
            .max(primary_top + 1)
            .min(primary_progress_top);
        let secondary_text_bottom = secondary_progress_top
            .saturating_sub(1)
            .max(secondary_top + 1)
            .min(secondary_progress_top);
        let dot_size = scale(6).min(primary_row_height.max(1));
        let dot_top = primary_top + primary_row_height.saturating_sub(dot_size) / 2;
        let label_left = inset + dot_size + scale(8);
        let percent_width = scale(42).min((width / 3).max(1));
        let full_percent_left = (width - inset - percent_width).max(label_left + scale(8));
        let label_right = full_percent_left.saturating_sub(scale(4).max(1));
        let (dot, label, percent, secondary_label, secondary_percent) = match mode {
            TaskbarLayoutMode::Full => (
                Some(Rect::new(
                    inset,
                    dot_top,
                    inset + dot_size,
                    dot_top + dot_size,
                )),
                Some(Rect::new(
                    label_left,
                    primary_top,
                    label_right,
                    primary_text_bottom,
                )),
                Rect::new(
                    full_percent_left,
                    primary_top,
                    width - inset,
                    primary_text_bottom,
                ),
                Some(Rect::new(
                    label_left,
                    secondary_top,
                    label_right,
                    secondary_text_bottom,
                )),
                Some(Rect::new(
                    full_percent_left,
                    secondary_top,
                    width - inset,
                    secondary_text_bottom,
                )),
            ),
            TaskbarLayoutMode::Compact => (
                Some(Rect::new(
                    inset,
                    dot_top,
                    inset + dot_size,
                    dot_top + dot_size,
                )),
                None,
                Rect::new(label_left, primary_top, width - inset, primary_text_bottom),
                None,
                Some(Rect::new(
                    label_left,
                    secondary_top,
                    width - inset,
                    secondary_text_bottom,
                )),
            ),
            TaskbarLayoutMode::Minimal => (
                None,
                None,
                Rect::new(inset, primary_top, width - inset, primary_text_bottom),
                None,
                None,
            ),
        };

        Self {
            mode,
            window: Rect::new(0, 0, width, height),
            dot,
            label,
            secondary_label,
            percent,
            secondary_percent,
            progress: Rect::new(inset, primary_progress_top, width - inset, primary_bottom),
            secondary_progress: (row_count == 2).then_some(Rect::new(
                inset,
                secondary_progress_top,
                width - inset,
                secondary_bottom,
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{windows::UsageRowView, UsageLevel};

    use super::{progress_fill_width, tooltip_text_needs_update, TaskbarLayout};

    #[test]
    fn full_layout_reserves_two_usage_rows() {
        let layout = TaskbarLayout::for_size(208, 48, 96);

        let secondary_label = layout
            .secondary_label
            .expect("full layout should include a secondary label");
        let secondary_percent = layout
            .secondary_percent
            .expect("full layout should include a secondary percent");
        let secondary_progress = layout
            .secondary_progress
            .expect("full layout should include a secondary progress bar");

        assert!(layout.progress.bottom <= secondary_progress.top);
        for rect in [
            layout
                .label
                .expect("full layout should include a primary label"),
            secondary_label,
            layout.percent,
            secondary_percent,
            layout.progress,
            secondary_progress,
        ] {
            assert!(rect.is_inside(layout.window));
        }
    }

    #[test]
    fn minimal_layout_keeps_only_the_primary_usage_row() {
        let layout = TaskbarLayout::for_size(99, 48, 96);

        assert!(layout.secondary_label.is_none());
        assert!(layout.secondary_percent.is_none());
        assert!(layout.secondary_progress.is_none());
    }

    #[test]
    fn single_row_layout_uses_the_available_body_height() {
        let layout = TaskbarLayout::for_rows(208, 48, 96, false);

        assert!(layout.secondary_progress.is_none());
        assert!(layout.progress.bottom > 30);
        assert!(layout.progress.is_inside(layout.window));
    }

    #[test]
    fn two_row_layout_stays_inside_the_minimum_taskbar_height_at_supported_dpis() {
        for dpi in [96, 120, 144, 192] {
            let width = crate::windows::widget::logical_to_physical(208, dpi);
            let height = crate::windows::widget::logical_to_physical(36, dpi);
            let layout = TaskbarLayout::for_size(width, height, dpi);
            let secondary_progress = layout
                .secondary_progress
                .expect("full layout should include a secondary progress bar");

            assert!(layout.progress.is_inside(layout.window));
            assert!(secondary_progress.is_inside(layout.window));
            assert!(layout.progress.bottom <= secondary_progress.top);
        }
    }

    #[test]
    fn taskbar_rows_prioritize_primary_and_promote_secondary_when_missing() {
        let primary = UsageRowView {
            label: "5h".to_owned(),
            used_percent: 10.0,
            display_percent: 10.0,
            percent_text: "10%".to_owned(),
            reset_text: "later".to_owned(),
            level: UsageLevel::Stable,
            forecast: super::super::ForecastView::Hidden,
        };
        let secondary = UsageRowView {
            label: "7d".to_owned(),
            used_percent: 20.0,
            display_percent: 20.0,
            percent_text: "20%".to_owned(),
            reset_text: "tomorrow".to_owned(),
            level: UsageLevel::Stable,
            forecast: super::super::ForecastView::Hidden,
        };

        let rows = super::taskbar_rows(Some(&primary), Some(&secondary));
        assert!(std::ptr::eq(rows[0].expect("primary row"), &primary));
        assert!(std::ptr::eq(rows[1].expect("secondary row"), &secondary));

        let promoted = super::taskbar_rows(None, Some(&secondary));
        assert!(std::ptr::eq(promoted[0].expect("promoted row"), &secondary));
        assert!(promoted[1].is_none());
    }

    #[test]
    fn progress_fill_width_follows_the_display_percent_and_clamps_it() {
        assert_eq!(progress_fill_width(100, 20.0), 20);
        assert_eq!(progress_fill_width(100, 80.0), 80);
        assert_eq!(progress_fill_width(100, -1.0), 0);
        assert_eq!(progress_fill_width(100, 125.0), 100);
    }

    #[test]
    fn unchanged_tooltip_text_does_not_need_a_native_update() {
        let text = "Codex usage\nStatus: Polling";
        let encoded: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();

        assert!(!tooltip_text_needs_update(&encoded, &encoded));
    }

    #[test]
    fn changed_tooltip_text_needs_a_native_update() {
        let previous: Vec<u16> = "Codex usage".encode_utf16().chain(Some(0)).collect();
        let next: Vec<u16> = "Codex usage\nStatus: Polling"
            .encode_utf16()
            .chain(Some(0))
            .collect();

        assert!(tooltip_text_needs_update(&previous, &next));
    }
}
