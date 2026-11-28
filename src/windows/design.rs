#[cfg(test)]
mod tests {
    use super::{
        add_profile_layout, profile_manager_layout, scale_logical, DialogLayoutInput,
        DialogPalette, DialogTheme, ROW_HEIGHT,
    };
    use crate::windows::ProfileUsageStatus;

    #[test]
    fn profile_status_colors_match_design_md() {
        let light = DialogPalette::for_theme(DialogTheme::Light);
        assert_eq!(light.status(ProfileUsageStatus::Healthy), 0x0074_c748);
        assert_eq!(light.status(ProfileUsageStatus::Warning), 0x0023_a6f5);
        assert_eq!(light.status(ProfileUsageStatus::Critical), 0x005c_5cff);
    }

    #[test]
    fn native_text_and_primary_buttons_meet_wcag_aa() {
        for theme in [DialogTheme::Light, DialogTheme::Dark] {
            let palette = DialogPalette::for_theme(theme);
            assert!(contrast_ratio(palette.primary_text.colorref, palette.focus.colorref) >= 4.5);
            assert!(contrast_ratio(palette.text.colorref, palette.background.colorref) >= 4.5);
            assert!(
                contrast_ratio(palette.secondary_text.colorref, palette.background.colorref) >= 4.5
            );
            assert!(contrast_ratio(palette.muted_text.colorref, palette.surface.colorref) >= 4.5);
        }
    }

    fn contrast_ratio(first: u32, second: u32) -> f64 {
        let first = relative_luminance(first);
        let second = relative_luminance(second);
        (first.max(second) + 0.05) / (first.min(second) + 0.05)
    }

    fn relative_luminance(colorref: u32) -> f64 {
        let channel = |shift: u32| {
            let value = f64::from((colorref >> shift) & 0xff_u32) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(0) + 0.7152 * channel(8) + 0.0722 * channel(16)
    }

    #[test]
    fn logical_dimensions_scale_at_supported_dpis() {
        for (dpi, expected_row_height) in [(96, 94), (120, 118), (144, 141), (168, 165), (192, 188)]
        {
            assert_eq!(scale_logical(ROW_HEIGHT, dpi), expected_row_height);
        }
    }

    #[test]
    fn manager_layout_keeps_buttons_single_line_and_uses_whole_button_fallback() {
        let one_row =
            profile_manager_layout(DialogLayoutInput::new(620, 96, false, [74, 70, 82, 62]));
        assert_eq!(one_row.action_rows, 1);
        assert!(one_row
            .action_buttons
            .windows(2)
            .all(|pair| pair[0].right <= pair[1].left));

        let two_rows =
            profile_manager_layout(DialogLayoutInput::new(420, 96, false, [150, 146, 158, 138]));
        assert_eq!(two_rows.action_rows, 2);
        assert!(two_rows
            .action_buttons
            .iter()
            .all(|rect| rect.width() >= 32));
    }

    #[test]
    fn manager_layout_keeps_an_ordinary_requested_client_width() {
        let layout =
            profile_manager_layout(DialogLayoutInput::new(620, 96, false, [74, 70, 82, 62]));

        assert_eq!(layout.client.width(), 620);
        assert_eq!(layout.content.width(), 588);
    }

    #[test]
    fn add_layout_keeps_an_ordinary_requested_client_width() {
        let layout = add_profile_layout(DialogLayoutInput::new(620, 96, false, [74, 70, 82, 62]));

        assert_eq!(layout.client.width(), 620);
        assert_eq!(layout.content.width(), 588);
    }

    #[test]
    fn manager_layout_greedily_packs_trailing_buttons_before_expanding() {
        let layout =
            profile_manager_layout(DialogLayoutInput::new(420, 96, false, [350, 100, 100, 100]));

        assert_eq!(layout.client.width(), 420);
        assert_eq!(layout.action_rows, 2);
        assert_eq!(layout.action_buttons[1].top, layout.action_buttons[2].top);
        assert_eq!(layout.action_buttons[2].top, layout.action_buttons[3].top);
        assert_ne!(layout.action_buttons[0].top, layout.action_buttons[1].top);
    }

    #[test]
    fn arabic_layout_mirrors_selection_edge_and_action_alignment() {
        let ltr = profile_manager_layout(DialogLayoutInput::new(620, 96, false, [74, 70, 82, 62]));
        let rtl = profile_manager_layout(DialogLayoutInput::new(620, 96, true, [74, 70, 82, 62]));
        assert_eq!(ltr.selection_edge.left, ltr.list.left);
        assert_eq!(rtl.selection_edge.right, rtl.list.right);
        assert_eq!(ltr.action_buttons[3].right, ltr.content.right);
        assert_eq!(rtl.action_buttons[0].left, rtl.content.left);
    }

    #[test]
    fn dialog_layouts_stay_inside_client_and_keep_controls_separate_at_supported_dpis() {
        for dpi in [96, 120, 144, 168, 192] {
            let input = DialogLayoutInput::new(620, dpi, false, [74, 70, 82, 62]);
            let manager = profile_manager_layout(input);
            assert_rectangles_are_valid(
                manager.client,
                &[
                    manager.list,
                    manager.add_control,
                    manager.name_label,
                    manager.name_edit,
                    manager.action_buttons[0],
                    manager.action_buttons[1],
                    manager.action_buttons[2],
                    manager.action_buttons[3],
                ],
            );

            let add = add_profile_layout(input);
            assert_rectangles_are_valid(
                add.client,
                &[
                    add.name_label,
                    add.name_edit,
                    add.action_buttons[0],
                    add.action_buttons[1],
                ],
            );
        }
    }

    fn assert_rectangles_are_valid(client: super::LogicalRect, controls: &[super::LogicalRect]) {
        assert!(controls.iter().all(|rect| rect.is_inside(client)));
        assert!(controls
            .iter()
            .enumerate()
            .all(|(index, rect)| controls[index + 1..]
                .iter()
                .all(|other| !rect.intersects(*other))));
    }
}
use crate::windows::ProfileUsageStatus;

/// Dialog brightness theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogTheme {
    /// Theme for bright Windows surfaces.
    Light,
    /// Theme for dark Windows surfaces.
    Dark,
}

/// Win32 `COLORREF` order (BB-GG-RR) and opacity together, storing the dialog color token.
///
/// The transparent token passes `colorref` as the base color and `opacity` from 0 to 255 as the
/// alpha value. The actual composition must be performed in the drawing layer with the current
/// surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DialogColor {
    /// Color value in BB-GG-RR order to pass to the Win32 GDI.
    pub colorref: u32,
    /// The base color is the opacity from 0 to 255 to be combined with the surface.
    pub opacity: u8,
}

impl DialogColor {
    /// Creates a fully opaque Win32 color token.
    pub const fn opaque(colorref: u32) -> Self {
        Self {
            colorref,
            opacity: u8::MAX,
        }
    }

    /// Creates a Win32 color token with the specified opacity.
    pub const fn translucent(colorref: u32, opacity: u8) -> Self {
        Self { colorref, opacity }
    }
}

/// A collection of color tokens commonly used for dialog rendering.
///
/// All colors are Win32 `COLORREF` bytes in little-endian order, and the actual combination of
/// translucent tokens is performed by the caller for the current surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DialogPalette {
    /// The default background color of the window.
    pub background: DialogColor,
    /// The default content surface color.
    pub surface: DialogColor,
    /// The surface color for elements one level above, such as the selection bar.
    pub elevated_surface: DialogColor,
    /// The standard border color.
    pub border: DialogColor,
    /// The color of the decorative separator inside the surface. It is not used for control
    /// boundaries or focus.
    pub subtle_border: DialogColor,
    /// The default text color.
    pub text: DialogColor,
    /// The high-contrast text color used on the primary action button above.
    pub primary_text: DialogColor,
    /// The secondary text color.
    pub secondary_text: DialogColor,
    /// The muted text color for inactive or auxiliary information.
    pub muted_text: DialogColor,
    /// The background track color for the progress bar.
    pub progress_track: DialogColor,
    /// The hover surface overlay color.
    pub hover: DialogColor,
    /// The pressed surface overlay color.
    pub pressed: DialogColor,
    /// The focus border color for the keyboard.
    pub focus: DialogColor,
    /// The color representing normal usage.
    pub healthy: DialogColor,
    /// The color representing warning usage.
    pub warning: DialogColor,
    /// The color representing critical usage.
    pub critical: DialogColor,
}

impl DialogPalette {
    /// Returns a color token for the design system color of the specified theme.
    pub const fn for_theme(theme: DialogTheme) -> Self {
        match theme {
            DialogTheme::Light => Self {
                background: DialogColor::opaque(0x00fa_fafa),
                surface: DialogColor::opaque(0x00ff_ffff),
                elevated_surface: DialogColor::opaque(0x00fb_efe5),
                border: DialogColor::opaque(0x00ad_adad),
                subtle_border: DialogColor::opaque(0x00e4_e4e4),
                text: DialogColor::opaque(0x001f_1f1f),
                primary_text: DialogColor::opaque(0x00ff_ffff),
                secondary_text: DialogColor::opaque(0x0045_4545),
                muted_text: DialogColor::opaque(0x005e_5e5e),
                progress_track: DialogColor::translucent(0x0000_0000, 36),
                hover: DialogColor::translucent(0x0000_0000, 13),
                pressed: DialogColor::translucent(0x0000_0000, 23),
                focus: DialogColor::opaque(0x00b8_5f00),
                healthy: DialogColor::opaque(0x0074_c748),
                warning: DialogColor::opaque(0x0023_a6f5),
                critical: DialogColor::opaque(0x005c_5cff),
            },
            DialogTheme::Dark => Self {
                background: DialogColor::opaque(0x0024_2424),
                surface: DialogColor::opaque(0x0029_2929),
                elevated_surface: DialogColor::opaque(0x004c_3c2c),
                border: DialogColor::opaque(0x006b_6b6b),
                subtle_border: DialogColor::opaque(0x003e_3e3e),
                text: DialogColor::opaque(0x00f5_f5f5),
                primary_text: DialogColor::opaque(0x0024_2424),
                secondary_text: DialogColor::opaque(0x00d0_d0d0),
                muted_text: DialogColor::opaque(0x00b0_b0b0),
                progress_track: DialogColor::translucent(0x00ff_ffff, 36),
                hover: DialogColor::translucent(0x00ff_ffff, 15),
                pressed: DialogColor::translucent(0x00ff_ffff, 26),
                focus: DialogColor::opaque(0x00ff_cc99),
                healthy: DialogColor::opaque(0x0074_c748),
                warning: DialogColor::opaque(0x0023_a6f5),
                critical: DialogColor::opaque(0x005c_5cff),
            },
        }
    }

    /// Returns a translucent Win32 color value corresponding to the profile usage status.
    pub const fn status(self, status: ProfileUsageStatus) -> u32 {
        match status {
            ProfileUsageStatus::Healthy => self.healthy.colorref,
            ProfileUsageStatus::Warning => self.warning.colorref,
            ProfileUsageStatus::Critical => self.critical.colorref,
        }
    }
}

/// The logical pixel padding outside the dialog.
pub const OUTER_PADDING: i32 = 16;
/// The logical pixel height of a profile row containing name, email, status, and limit indicators.
pub const ROW_HEIGHT: i32 = 94;
/// The minimum logical pixel height for buttons and control elements.
pub const CONTROL_HEIGHT: i32 = 32;
/// The logical pixel edge thickness for displaying the selected profile.
pub const SELECTION_EDGE: i32 = 3;
/// The logical pixel height for the progress bar displayed in the profile row.
pub const PROGRESS_HEIGHT: i32 = 3;
/// The logical pixel spacing between adjacent controls.
pub const GAP_6: i32 = 6;
/// The logical pixel spacing between controls in the same row.
pub const GAP_8: i32 = 8;
/// The logical pixel spacing between sections.
pub const GAP_12: i32 = 12;

const LABEL_HEIGHT: i32 = 18;
const PROFILE_LIST_ROWS: i32 = 3;

/// Scales the logical size to the physical pixel size based on the specified DPI.
///
/// If the DPI is less than 96, it handles it as 96 to prevent abnormal scaling.
pub const fn scale_logical(value: i32, dpi: u32) -> i32 {
    let dpi = at_least_96_dpi(dpi);
    ((value as i64 * dpi as i64 + 48) / 96) as i32
}

/// Converts the measured button string width to the physical pixel width of a single-row button.
///
/// `measured_text_width` must be the width measured at the current DPI and the dialog box font, and
/// the return value ensures sufficient text padding and minimum width. The text is not truncated in
/// this function.
pub const fn button_width(measured_text_width: i32, dpi: u32) -> i32 {
    let padded = measured_text_width + scale_logical(24, dpi);
    if padded > scale_logical(72, dpi) {
        padded
    } else {
        scale_logical(72, dpi)
    }
}

/// A rectangular box represented by physical pixel coordinates.
///
/// The name originates from the logical layout, but the coordinates returned by the layout function
/// are all converted to physical pixels according to the input DPI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogicalRect {
    /// The left physical pixel coordinate.
    pub left: i32,
    /// The top physical pixel coordinate.
    pub top: i32,
    /// The right physical pixel coordinate (exclusive).
    pub right: i32,
    /// The bottom physical pixel coordinate (exclusive).
    pub bottom: i32,
}

impl LogicalRect {
    /// Creates a rectangle from the two corner coordinates.
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Returns the physical pixel width of the rectangle.
    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    /// Returns the physical pixel height of the rectangle.
    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }

    /// Returns whether this rectangle is within the physical pixel boundary of the `container` .
    pub const fn is_inside(self, container: Self) -> bool {
        self.left >= container.left
            && self.top >= container.top
            && self.right <= container.right
            && self.bottom <= container.bottom
            && self.width() >= 0
            && self.height() >= 0
    }

    /// Returns whether the interiors of the two rectangles intersect. A touch of edges does not
    /// count as an intersection.
    pub const fn intersects(self, other: Self) -> bool {
        self.left < other.right
            && self.right > other.left
            && self.top < other.bottom
            && self.bottom > other.top
    }
}

/// Input values required for the pure dialog box layout calculation.
///
/// `client_width` is the total logical client width in 96 DPI, including the outer padding, and
/// `action_text_widths` is the string width of the four manager buttons measured at the current DPI
/// and font. `rtl` is a value explicitly set by the caller to indicate whether to arrange in an RTL
/// locale (e.g., Arabic).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DialogLayoutInput {
    /// The width of the request dialog client logic, including outer padding.
    pub client_width: i32,
    /// The current window DPI.
    pub dpi: u32,
    /// Indicates whether to arrange from right to left.
    pub rtl: bool,
    /// The measured physical pixel string width of the actions Rename, Login, Logout, Delete in
    /// order.
    pub action_text_widths: [i32; 4],
}

impl DialogLayoutInput {
    /// Creates a layout input including the measured manager button width and direction.
    ///
    /// Corrects the negative width to 0. The returned layout may be wider than the requested width
    /// to ensure the minimum button width and the necessary number of action rows.
    pub const fn new(client_width: i32, dpi: u32, rtl: bool, action_text_widths: [i32; 4]) -> Self {
        Self {
            client_width: non_negative(client_width),
            dpi,
            rtl,
            action_text_widths: [
                non_negative(action_text_widths[0]),
                non_negative(action_text_widths[1]),
                non_negative(action_text_widths[2]),
                non_negative(action_text_widths[3]),
            ],
        }
    }
}

const fn at_least_96_dpi(dpi: u32) -> u32 {
    if dpi < 96 {
        96
    } else {
        dpi
    }
}

const fn non_negative(value: i32) -> i32 {
    if value < 0 {
        0
    } else {
        value
    }
}

/// The collection of physical pixel rectangles that the ProfileManager dialog will draw.
///
/// The `action_buttons` maintain the order Rename, Login, Logout, Delete. The button strings are
/// always on a single line, and if a row is full, the buttons are moved to the second row only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileManagerLayout {
    /// The final client physical pixel boundary.
    pub client: LogicalRect,
    /// The physical pixel boundary excluding outer padding.
    pub content: LogicalRect,
    /// The physical pixel boundary of the profile list.
    pub list: LogicalRect,
    /// The starting or ending edge rectangle to draw the selection state.
    pub selection_edge: LogicalRect,
    /// The physical pixel boundary of the control for adding a profile below the list.
    pub add_control: LogicalRect,
    /// The physical pixel boundary of the profile name label.
    pub name_label: LogicalRect,
    /// The physical pixel boundary of the profile name edit control.
    pub name_edit: LogicalRect,
    /// The physical pixel boundaries of the Rename, Login, Logout, Delete buttons.
    pub action_buttons: [LogicalRect; 4],
    /// The number of action rows that accept the buttons, which is 1 or 2.
    pub action_rows: u8,
}

/// The collection of physical pixel rectangles that the AddProfile dialog will draw.
///
/// The `action_buttons` are Add, Cancel in order, and if necessary, the entire button is moved to
/// the second row to avoid cutting the string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddProfileLayout {
    /// The final client physical pixel boundary.
    pub client: LogicalRect,
    /// The physical pixel boundary excluding outer padding.
    pub content: LogicalRect,
    /// The physical pixel boundary of the profile name label.
    pub name_label: LogicalRect,
    /// The physical pixel boundary of the profile name edit control.
    pub name_edit: LogicalRect,
    /// The physical pixel boundaries of the Add, Cancel buttons.
    pub action_buttons: [LogicalRect; 2],
    /// The number of actions supported by the button, and it is 1 or 2.
    pub action_rows: u8,
}

/// Calculates the pure, deterministic physical pixel layout of the profile manager dialog.
///
/// The input is the logical client width, DPI, whether it is RTL, and the measured width of the
/// action string based on the current font. The returned rectangle is a physical pixel coordinate
/// and is within `client` . If RTL, it reverses the action alignment and left/right, and uses only
/// a maximum of two rows of button unit replacements for the action string, without cutting or
/// wrapping the text.
pub fn profile_manager_layout(input: DialogLayoutInput) -> ProfileManagerLayout {
    let scale = |value| scale_logical(value, input.dpi);
    let padding = scale(OUTER_PADDING);
    let gap_6 = scale(GAP_6);
    let gap_8 = scale(GAP_8);
    let gap_12 = scale(GAP_12);
    let control_height = scale(CONTROL_HEIGHT);
    let widths = input
        .action_text_widths
        .map(|width| button_width(width, input.dpi));
    let single_row_width = widths.iter().sum::<i32>() + gap_8 * 3;
    let requested_content_width = (scale(input.client_width) - padding * 2).max(0);
    let content_width = requested_content_width.max(minimum_two_row_width(widths, gap_8));
    let action_rows = if single_row_width <= content_width {
        1
    } else {
        2
    };
    let client_width = content_width + padding * 2;

    let list = LogicalRect::new(
        padding,
        padding,
        padding + content_width,
        padding + scale(ROW_HEIGHT * PROFILE_LIST_ROWS),
    );
    let selection_width = scale(SELECTION_EDGE);
    let selection_edge = if input.rtl {
        LogicalRect::new(
            list.right - selection_width,
            list.top,
            list.right,
            list.bottom,
        )
    } else {
        LogicalRect::new(
            list.left,
            list.top,
            list.left + selection_width,
            list.bottom,
        )
    };
    let add_top = list.bottom + gap_6;
    let add_left = if input.rtl {
        list.right - control_height
    } else {
        list.left
    };
    let add_control = LogicalRect::new(
        add_left,
        add_top,
        add_left + control_height,
        add_top + control_height,
    );
    let label_top = add_control.bottom + gap_12;
    let name_label = LogicalRect::new(
        list.left,
        label_top,
        list.right,
        label_top + scale(LABEL_HEIGHT),
    );
    let edit_top = name_label.bottom + gap_6;
    let name_edit = LogicalRect::new(list.left, edit_top, list.right, edit_top + control_height);
    let actions_top = name_edit.bottom + gap_12;
    let action_buttons = manager_action_buttons(
        list,
        actions_top,
        control_height,
        gap_8,
        widths,
        action_rows,
        input.rtl,
    );
    let actions_height =
        control_height * i32::from(action_rows) + gap_8 * i32::from(action_rows - 1);
    let client = LogicalRect::new(0, 0, client_width, actions_top + actions_height + padding);

    ProfileManagerLayout {
        client,
        content: LogicalRect::new(list.left, list.top, list.right, client.bottom - padding),
        list,
        selection_edge,
        add_control,
        name_label,
        name_edit,
        action_buttons,
        action_rows,
    }
}

/// Calculates the pure, deterministic physical pixel layout of the profile addition dialog.
///
/// The first two values of `action_text_widths` are the current font-measured widths of Add and
/// Cancel, respectively. The returned rectangle is a physical pixel coordinate, and in RTL, it
/// reverses the start/end alignment of the action, does not cut the text, and uses only a maximum
/// of two rows of button unit replacements.
pub fn add_profile_layout(input: DialogLayoutInput) -> AddProfileLayout {
    let scale = |value| scale_logical(value, input.dpi);
    let padding = scale(OUTER_PADDING);
    let gap_6 = scale(GAP_6);
    let gap_8 = scale(GAP_8);
    let gap_12 = scale(GAP_12);
    let control_height = scale(CONTROL_HEIGHT);
    let widths = [
        button_width(input.action_text_widths[0], input.dpi),
        button_width(input.action_text_widths[1], input.dpi),
    ];
    let requested_content_width = (scale(input.client_width) - padding * 2).max(0);
    let content_width = requested_content_width.max(widths[0].max(widths[1]));
    let action_rows = if widths[0] + gap_8 + widths[1] <= content_width {
        1
    } else {
        2
    };
    let client_width = content_width + padding * 2;
    let content = LogicalRect::new(padding, padding, padding + content_width, padding);
    let name_label = LogicalRect::new(
        content.left,
        content.top,
        content.right,
        content.top + scale(LABEL_HEIGHT),
    );
    let edit_top = name_label.bottom + gap_6;
    let name_edit = LogicalRect::new(
        content.left,
        edit_top,
        content.right,
        edit_top + control_height,
    );
    let actions_top = name_edit.bottom + gap_12;
    let action_buttons = add_action_buttons(
        content,
        actions_top,
        control_height,
        gap_8,
        widths,
        action_rows,
        input.rtl,
    );
    let actions_height =
        control_height * i32::from(action_rows) + gap_8 * i32::from(action_rows - 1);
    let client = LogicalRect::new(0, 0, client_width, actions_top + actions_height + padding);

    AddProfileLayout {
        client,
        content: LogicalRect::new(
            content.left,
            content.top,
            content.right,
            client.bottom - padding,
        ),
        name_label,
        name_edit,
        action_buttons,
        action_rows,
    }
}

fn manager_action_buttons(
    content: LogicalRect,
    top: i32,
    height: i32,
    gap: i32,
    widths: [i32; 4],
    rows: u8,
    rtl: bool,
) -> [LogicalRect; 4] {
    let mut buttons = [LogicalRect::default(); 4];
    let mut row = i32::from(rows) - 1;
    let mut cursor = trailing_edge(content, rtl);
    let mut buttons_in_row = 0;

    for offset in 0..widths.len() {
        let index = if rtl {
            offset
        } else {
            widths.len() - 1 - offset
        };
        let width = widths[index];
        if buttons_in_row > 0 && available_width(cursor, content, rtl) < gap + width {
            row -= 1;
            cursor = trailing_edge(content, rtl);
            buttons_in_row = 0;
        }

        if buttons_in_row > 0 {
            cursor = if rtl { cursor + gap } else { cursor - gap };
        }
        let button_top = top + row * (height + gap);
        buttons[index] = if rtl {
            LogicalRect::new(cursor, button_top, cursor + width, button_top + height)
        } else {
            LogicalRect::new(cursor - width, button_top, cursor, button_top + height)
        };
        cursor = if rtl {
            buttons[index].right
        } else {
            buttons[index].left
        };
        buttons_in_row += 1;
    }

    buttons
}

fn minimum_two_row_width(widths: [i32; 4], gap: i32) -> i32 {
    let mut minimum = i32::MAX;
    for split in 1..widths.len() {
        let first = row_width(&widths[..split], gap);
        let second = row_width(&widths[split..], gap);
        minimum = minimum.min(first.max(second));
    }
    minimum
}

fn row_width(widths: &[i32], gap: i32) -> i32 {
    widths.iter().sum::<i32>() + gap * (widths.len() as i32 - 1)
}

fn trailing_edge(content: LogicalRect, rtl: bool) -> i32 {
    if rtl {
        content.left
    } else {
        content.right
    }
}

fn available_width(cursor: i32, content: LogicalRect, rtl: bool) -> i32 {
    if rtl {
        content.right - cursor
    } else {
        cursor - content.left
    }
}

fn add_action_buttons(
    content: LogicalRect,
    top: i32,
    height: i32,
    gap: i32,
    widths: [i32; 2],
    rows: u8,
    rtl: bool,
) -> [LogicalRect; 2] {
    if rows == 1 {
        place_pair(content, top, height, gap, widths[0], widths[1], rtl)
    } else if rtl {
        [
            LogicalRect::new(content.left, top, content.left + widths[0], top + height),
            LogicalRect::new(
                content.left,
                top + height + gap,
                content.left + widths[1],
                top + height * 2 + gap,
            ),
        ]
    } else {
        [
            LogicalRect::new(content.right - widths[0], top, content.right, top + height),
            LogicalRect::new(
                content.right - widths[1],
                top + height + gap,
                content.right,
                top + height * 2 + gap,
            ),
        ]
    }
}

fn place_pair(
    content: LogicalRect,
    top: i32,
    height: i32,
    gap: i32,
    first_width: i32,
    second_width: i32,
    rtl: bool,
) -> [LogicalRect; 2] {
    if rtl {
        let first = content.left;
        let second = first + first_width + gap;
        [
            LogicalRect::new(first, top, first + first_width, top + height),
            LogicalRect::new(second, top, second + second_width, top + height),
        ]
    } else {
        let second = content.right - second_width;
        let first = second - gap - first_width;
        [
            LogicalRect::new(first, top, first + first_width, top + height),
            LogicalRect::new(second, top, second + second_width, top + height),
        ]
    }
}
