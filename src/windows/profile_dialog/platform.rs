use std::{
    cell::RefCell,
    ffi::c_void,
    io,
    panic::{catch_unwind, AssertUnwindSafe},
};

use windows::{
    core::{w, BOOL, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT,
            POINT, RECT, SIZE, WPARAM,
        },
        Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE},
        Graphics::Gdi::{
            CreateFontW, CreateSolidBrush, DeleteObject, DrawFocusRect, DrawTextW, FillRect, GetDC,
            GetMonitorInfoW, GetStockObject, GetSysColor, GetSysColorBrush, GetTextExtentPoint32W,
            InvalidateRect, MonitorFromPoint, MonitorFromWindow, ReleaseDC, RestoreDC, SaveDC,
            SelectObject, SetBkColor, SetBkMode, SetDCBrushColor, SetTextColor, BACKGROUND_MODE,
            CLIP_DEFAULT_PRECIS, CLR_INVALID, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
            COLOR_WINDOWTEXT, DC_BRUSH, DEFAULT_CHARSET, DEFAULT_GUI_FONT, DEFAULT_PITCH,
            DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_RIGHT, DT_RTLREADING,
            DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_MEDIUM, FW_NORMAL, HBRUSH, HDC, HFONT, HGDIOBJ,
            MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, OUT_DEFAULT_PRECIS,
            PROOF_QUALITY, TRANSPARENT,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::{
            Controls::{
                SetWindowTheme, CDDS_PREPAINT, CDIS_DEFAULT, CDIS_DISABLED, CDIS_FOCUS, CDIS_HOT,
                CDIS_SELECTED, CDRF_SKIPDEFAULT, DRAWITEMSTRUCT, EM_SETLIMITTEXT, NMCUSTOMDRAW,
                NMCUSTOMDRAW_DRAW_STATE_FLAGS, NM_CUSTOMDRAW, ODS_FOCUS, ODS_SELECTED, ODT_LISTBOX,
                TOOLTIPS_CLASSW, TTF_IDISHWND, TTF_RTLREADING, TTF_SUBCLASS, TTM_ADDTOOLW,
                TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
            },
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
            Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus},
            WindowsAndMessaging::{
                CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                EnumChildWindows, GetClientRect, GetCursorPos, GetDlgItem, GetMessageW,
                GetWindowLongPtrW, GetWindowRect, GetWindowTextW, IsDialogMessageW, IsWindow,
                IsWindowVisible, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassW,
                SendMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
                SetWindowTextW, SetWindowsHookExW, ShowWindow, TranslateMessage,
                UnhookWindowsHookEx, BS_DEFPUSHBUTTON, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW,
                CW_USEDEFAULT, GWLP_USERDATA, HCBT_ACTIVATE, HHOOK, HMENU, IDCANCEL, IDC_ARROW,
                IDOK, IDYES, LBN_SELCHANGE, LBS_HASSTRINGS, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY,
                LBS_OWNERDRAWFIXED, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL,
                LB_SETITEMHEIGHT, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_OKCANCEL, MB_YESNO,
                MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                SWP_NOZORDER, SW_SHOW, WH_CBT, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND,
                WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY,
                WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_NCCREATE, WM_NCDESTROY, WM_NOTIFY,
                WM_SETFONT, WM_SETTINGCHANGE, WM_THEMECHANGED, WM_TIMER, WNDCLASSW, WS_BORDER,
                WS_CAPTION, WS_CHILD, WS_EX_DLGMODALFRAME, WS_EX_LAYOUTRTL, WS_EX_NOINHERITLAYOUT,
                WS_EX_RTLREADING, WS_EX_TOOLWINDOW, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
                WS_VSCROLL,
            },
        },
    },
};

use crate::windows::{
    design::{
        add_profile_layout, profile_manager_layout, scale_logical, DialogColor, DialogLayoutInput,
        DialogPalette, DialogTheme, LogicalRect,
    },
    theme, ProfileUsageStatus,
};
use crate::{localized_text, Language, LocalizationKey, ProfileValidationError};

use super::{
    add_profile_dialog_monitor_anchor, add_profile_prompt_result, centered_dialog_origin,
    profile_delete_confirmation, profile_dialog_button_labels, profile_dialog_keyboard_result,
    profile_login_confirmation, profile_manager_accessible_row_text,
    profile_manager_control_enabled, profile_manager_dialog_monitor_anchor,
    profile_manager_row_text, show_profile_message, AddProfilePromptCommand, AddProfilePromptState,
    CenteredMessageBoxRequest, CenteredMessageBoxRequestState, DialogMonitorAnchor,
    DialogWindowSize, DialogWorkArea, ModalCleanupAction, ModalDialogLifecycle,
    ProfileDialogAction, ProfileDialogCommand, ProfileDialogController,
    ProfileDialogKeyboardCommand, ProfileDialogKeyboardResult, ProfileManagerControl,
    ProfileManagerDialogState, ProfileManagerRowText, ProfileMessageRoute, UsageProfileView,
    PROFILE_LABEL_MAX_UTF16_UNITS, PROFILE_MANAGER_CONTROLS,
};

const DIALOG_CLASS: PCWSTR = w!("CodexUsageMonitor.ProfileDialog.v1");
const ADD_DIALOG_CLASS: PCWSTR = w!("CodexUsageMonitor.AddProfileDialog.v1");
const PROFILE_LIST_ID: i32 = 4100;
const PROFILE_NAME_ID: i32 = 4101;
const OPEN_ADD_ID: i32 = 4102;
const RENAME_ID: i32 = 4103;
const LOGIN_ID: i32 = 4104;
const LOGOUT_ID: i32 = 4105;
const DELETE_ID: i32 = 4106;
const ADD_PROFILE_NAME_ID: i32 = 4200;
const PROFILE_REFRESH_TIMER_ID: usize = 1;
const PROFILE_REFRESH_INTERVAL_MS: u32 = 250;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DialogFontFace {
    SegoeUiVariable,
    SegoeUi,
}

/// Abstracts the Win32 calls that create and release the dialog's GDI resources.
///
/// The test harness verifies proper ownership transfer without actual HWNDs or GDI objects. The
/// implementation treats the 0 handle creation as a failure, and passes only valid handles created
/// by the boundary to `delete_object` .
trait DialogResourceBackend {
    fn create_font(&mut self, dpi: u32, heading: bool, face: DialogFontFace) -> HFONT;
    fn stock_font(&mut self) -> HFONT;
    fn create_brush(&mut self, colorref: u32) -> HBRUSH;
    fn delete_object(&mut self, object: HGDIOBJ);
}

struct WindowsDialogResourceBackend;

impl DialogResourceBackend for WindowsDialogResourceBackend {
    fn create_font(&mut self, dpi: u32, heading: bool, face: DialogFontFace) -> HFONT {
        let height = if heading { 16 } else { 14 };
        let weight = if heading { FW_MEDIUM } else { FW_NORMAL };
        let face = match face {
            DialogFontFace::SegoeUiVariable => w!("Segoe UI Variable"),
            DialogFontFace::SegoeUi => w!("Segoe UI"),
        };
        // SAFETY: The call uses fixed font attributes and a static UTF-16 font name.
        // DialogVisualResources immediately takes ownership of the returned handle.
        unsafe {
            CreateFontW(
                -scale_logical(height, dpi),
                0,
                0,
                0,
                weight.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                PROOF_QUALITY,
                u32::from(DEFAULT_PITCH.0 | FF_SWISS.0),
                face,
            )
        }
    }

    fn stock_font(&mut self) -> HFONT {
        // SAFETY: DEFAULT_GUI_FONT is a stock object the process does not own. The returned handle
        // is marked unowned and is never passed to DeleteObject.
        unsafe { HFONT(GetStockObject(DEFAULT_GUI_FONT).0) }
    }

    fn create_brush(&mut self, colorref: u32) -> HBRUSH {
        // SAFETY: The call takes only a COLORREF value, and the caller immediately takes ownership
        // of the returned brush.
        unsafe { CreateSolidBrush(windows::Win32::Foundation::COLORREF(colorref)) }
    }

    fn delete_object(&mut self, object: HGDIOBJ) {
        // SAFETY: The caller passes only valid, unreleased objects created by this backend.
        unsafe {
            let _ = DeleteObject(object);
        }
    }
}

struct DialogResourceSet {
    body_font: HFONT,
    heading_font: HFONT,
    background_brush: HBRUSH,
    surface_brush: HBRUSH,
    owns_body_font: bool,
    owns_heading_font: bool,
    owns_background_brush: bool,
    owns_surface_brush: bool,
}

impl DialogResourceSet {
    fn has_complete_brush_set(&self) -> bool {
        self.owns_background_brush
            && self.owns_surface_brush
            && !self.background_brush.0.is_null()
            && !self.surface_brush.0.is_null()
    }
}

#[derive(Clone, Copy)]
struct DialogVisualSnapshot {
    body_font: HFONT,
    heading_font: HFONT,
    dark: bool,
}

#[derive(Clone, Copy)]
struct ProfileRowPaintResources {
    dpi: u32,
    palette: DialogPalette,
    body_font: HFONT,
    heading_font: HFONT,
}

struct StagedDialogVisualResources {
    dpi: u32,
    palette: DialogPalette,
    resources: DialogResourceSet,
}

impl StagedDialogVisualResources {
    fn snapshot(&self) -> DialogVisualSnapshot {
        DialogVisualSnapshot {
            body_font: self.resources.body_font,
            heading_font: self.resources.heading_font,
            dark: self.palette == DialogPalette::for_theme(DialogTheme::Dark),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DialogVisualUpdateOutcome {
    Applied,
    Coalesced,
}

struct DialogVisualResources {
    dpi: u32,
    palette: DialogPalette,
    body_font: HFONT,
    heading_font: HFONT,
    background_brush: HBRUSH,
    surface_brush: HBRUSH,
    owns_body_font: bool,
    owns_heading_font: bool,
    owns_background_brush: bool,
    owns_surface_brush: bool,
    backend: Box<dyn DialogResourceBackend>,
    update_in_progress: bool,
    pending_update: Option<(u32, DialogTheme)>,
}

impl DialogVisualResources {
    /// The function generates dialog box fonts and brushes appropriate for the specified DPI and
    /// Windows theme.
    ///
    /// If font creation fails completely, the system's default font is borrowed, and the GDI object
    /// created is owned by the return value, ensuring it is released exactly once during deletion
    /// or drop.
    fn new(dpi: u32, theme: DialogTheme) -> Self {
        Self::new_with_backend(dpi, theme, Box::new(WindowsDialogResourceBackend))
    }

    fn new_with_backend(
        dpi: u32,
        theme: DialogTheme,
        mut backend: Box<dyn DialogResourceBackend>,
    ) -> Self {
        let palette = DialogPalette::for_theme(theme);
        let resources = Self::allocate(&mut *backend, dpi, palette);
        Self {
            dpi,
            palette,
            body_font: resources.body_font,
            heading_font: resources.heading_font,
            background_brush: resources.background_brush,
            surface_brush: resources.surface_brush,
            owns_body_font: resources.owns_body_font,
            owns_heading_font: resources.owns_heading_font,
            owns_background_brush: resources.owns_background_brush,
            owns_surface_brush: resources.owns_surface_brush,
            backend,
            update_in_progress: false,
            pending_update: None,
        }
    }

    /// The function separates and prepares new GDI resources for the dialog box when DPI or theme
    /// changes occur.
    ///
    /// The returned staged set is not yet applied to controls or stored in an active state. The
    /// caller must first apply all new fonts to the controls and then replace it with
    /// `commit_staged` , releasing the previous set. If DPI and palette remain the same, `None` is
    /// returned without any allocation.
    fn rebuild_for_dpi(
        &mut self,
        dpi: u32,
        theme: DialogTheme,
    ) -> Option<StagedDialogVisualResources> {
        let palette = DialogPalette::for_theme(theme);
        if self.dpi == dpi && self.palette == palette {
            return None;
        }
        let resources = Self::allocate(&mut *self.backend, dpi, palette);
        if !resources.has_complete_brush_set() {
            release_dialog_resource_set(&mut *self.backend, resources);
            return None;
        }
        Some(StagedDialogVisualResources {
            dpi,
            palette,
            resources,
        })
    }

    fn allocate(
        backend: &mut dyn DialogResourceBackend,
        dpi: u32,
        palette: DialogPalette,
    ) -> DialogResourceSet {
        let (body_font, owns_body_font) = create_dialog_font(backend, dpi, false);
        let (heading_font, owns_heading_font) = create_dialog_font(backend, dpi, true);
        let background_brush = backend.create_brush(palette.background.colorref);
        let surface_brush = backend.create_brush(palette.surface.colorref);
        DialogResourceSet {
            body_font,
            heading_font,
            background_brush,
            surface_brush,
            owns_body_font,
            owns_heading_font,
            owns_background_brush: !background_brush.0.is_null(),
            owns_surface_brush: !surface_brush.0.is_null(),
        }
    }

    fn snapshot(&self) -> DialogVisualSnapshot {
        DialogVisualSnapshot {
            body_font: self.body_font,
            heading_font: self.heading_font,
            dark: self.palette == DialogPalette::for_theme(DialogTheme::Dark),
        }
    }

    /// The `profile_row_snapshot` function copies only the necessary values for owner-draw rows,
    /// separating resource object borrowing and GDI calls.
    fn profile_row_snapshot(&self) -> ProfileRowPaintResources {
        ProfileRowPaintResources {
            dpi: self.dpi,
            palette: self.palette,
            body_font: self.body_font,
            heading_font: self.heading_font,
        }
    }

    /// The function returns the owner-draw row height corresponding to the fully committed current
    /// DPI.
    ///
    /// The final `self.dpi` is used, even if there are nested visual resource updates, and the
    /// returned value is the physical pixel height that can be copied before a Win32 call.
    fn profile_row_height(&self) -> i32 {
        scale_logical(crate::windows::design::ROW_HEIGHT, self.dpi).max(1)
    }

    fn detach_active(&mut self) -> DialogResourceSet {
        let resources = DialogResourceSet {
            body_font: self.body_font,
            heading_font: self.heading_font,
            background_brush: self.background_brush,
            surface_brush: self.surface_brush,
            owns_body_font: self.owns_body_font,
            owns_heading_font: self.owns_heading_font,
            owns_background_brush: self.owns_background_brush,
            owns_surface_brush: self.owns_surface_brush,
        };
        self.owns_body_font = false;
        self.owns_heading_font = false;
        self.owns_background_brush = false;
        self.owns_surface_brush = false;
        resources
    }

    fn commit_staged(&mut self, staged: StagedDialogVisualResources) -> DialogResourceSet {
        let previous = self.detach_active();
        self.dpi = staged.dpi;
        self.palette = staged.palette;
        self.body_font = staged.resources.body_font;
        self.heading_font = staged.resources.heading_font;
        self.background_brush = staged.resources.background_brush;
        self.surface_brush = staged.resources.surface_brush;
        self.owns_body_font = staged.resources.owns_body_font;
        self.owns_heading_font = staged.resources.owns_heading_font;
        self.owns_background_brush = staged.resources.owns_background_brush;
        self.owns_surface_brush = staged.resources.owns_surface_brush;
        previous
    }

    fn release_set(&mut self, resources: DialogResourceSet) {
        release_dialog_resource_set(&mut *self.backend, resources);
    }
}

/// The ownership of the dialog box GDI object is released exactly once.
///
/// Null handles and built-in stock objects are skipped, and when the partially constructed staged
/// set is discarded, only the objects that were successfully created are cleaned up.
fn release_dialog_resource_set(
    backend: &mut dyn DialogResourceBackend,
    resources: DialogResourceSet,
) {
    for (object, owned) in [
        (HGDIOBJ(resources.body_font.0), resources.owns_body_font),
        (
            HGDIOBJ(resources.heading_font.0),
            resources.owns_heading_font,
        ),
        (
            HGDIOBJ(resources.background_brush.0),
            resources.owns_background_brush,
        ),
        (
            HGDIOBJ(resources.surface_brush.0),
            resources.owns_surface_brush,
        ),
    ] {
        if owned && !object.0.is_null() {
            backend.delete_object(object);
        }
    }
}

impl Drop for DialogVisualResources {
    fn drop(&mut self) {
        let active = self.detach_active();
        self.release_set(active);
    }
}

fn create_dialog_font(
    backend: &mut dyn DialogResourceBackend,
    dpi: u32,
    heading: bool,
) -> (HFONT, bool) {
    for face in [DialogFontFace::SegoeUiVariable, DialogFontFace::SegoeUi] {
        let font = backend.create_font(dpi, heading, face);
        if !font.0.is_null() {
            return (font, true);
        }
    }
    (backend.stock_font(), false)
}

fn current_dialog_theme() -> DialogTheme {
    if theme::system_uses_light_theme() {
        DialogTheme::Light
    } else {
        DialogTheme::Dark
    }
}

#[derive(Clone, Copy)]
struct DialogChildVisualContext {
    body_font: HFONT,
    dark: bool,
}

/// The dialog visual resource replacement is executed in the staged application order, and nested
/// requests are combined into the final value.
///
/// The `resources` must be a single, long-lived `DialogVisualResources` that remains in the same UI
/// thread throughout the call and all nested calls. The `apply` function must only use the copied
/// value and not retain a reference to the resource object's Rust borrow. Failure to do so would
/// result in a crash.
///
/// # Safety
///
/// `resources` must point to one `DialogVisualResources` that remains live on the same UI thread
/// throughout this call and all nested calls. `apply` must use only the supplied Copy values and
/// must not retain a Rust reference to the resources.
unsafe fn update_dialog_visual_resources<F>(
    resources: *mut DialogVisualResources,
    mut dpi: u32,
    mut theme: DialogTheme,
    mut apply: F,
) -> DialogVisualUpdateOutcome
where
    F: FnMut(DialogVisualSnapshot),
{
    {
        let resources = &mut *resources;
        if resources.update_in_progress {
            resources.pending_update = Some((dpi, theme));
            return DialogVisualUpdateOutcome::Coalesced;
        }
        resources.update_in_progress = true;
    }

    loop {
        let staged = (*resources).rebuild_for_dpi(dpi, theme);
        let visual = staged
            .as_ref()
            .map(StagedDialogVisualResources::snapshot)
            .unwrap_or_else(|| (*resources).snapshot());

        apply(visual);

        if let Some(staged) = staged {
            let previous = (*resources).commit_staged(staged);
            (*resources).release_set(previous);
        }

        let pending = {
            let resources = &mut *resources;
            match resources.pending_update.take() {
                Some(pending) => Some(pending),
                None => {
                    resources.update_in_progress = false;
                    None
                }
            }
        };
        let Some((pending_dpi, pending_theme)) = pending else {
            break;
        };
        dpi = pending_dpi;
        theme = pending_theme;
    }

    DialogVisualUpdateOutcome::Applied
}

/// The function applies the current font and Windows control theme to the dialog box and all child
/// controls.
///
/// `dialog` and the enumerated child HWNDs must be valid during the call, and the font in the
/// snapshot must be owned by the caller. The function uses a copy value and does not retain a
/// reference to the original resource object's Rust borrow during Win32 calls. DWM or individual
/// control theme application failures are treated as a fallback to a supported Windows version's
/// visual fallback, and modal generation is not interrupted.
unsafe fn apply_dialog_visuals(dialog: HWND, visual: DialogVisualSnapshot) {
    let dark_attribute = i32::from(visual.dark);
    let _ = DwmSetWindowAttribute(
        dialog,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        (&dark_attribute as *const i32).cast(),
        std::mem::size_of_val(&dark_attribute) as u32,
    );
    let _ = SendMessageW(
        dialog,
        WM_SETFONT,
        Some(WPARAM(visual.heading_font.0 as usize)),
        Some(LPARAM(1)),
    );
    let context = DialogChildVisualContext {
        body_font: visual.body_font,
        dark: visual.dark,
    };
    let _ = EnumChildWindows(
        Some(dialog),
        Some(apply_dialog_child_visuals),
        LPARAM((&context as *const DialogChildVisualContext) as isize),
    );
}

/// `lparam` must be a live `DialogChildVisualContext` during the `EnumChildWindows` call, and
/// callbacks must not retain pointers.
unsafe extern "system" fn apply_dialog_child_visuals(child: HWND, lparam: LPARAM) -> BOOL {
    let context = *(lparam.0 as *const DialogChildVisualContext);
    let _ = SendMessageW(
        child,
        WM_SETFONT,
        Some(WPARAM(context.body_font.0 as usize)),
        Some(LPARAM(1)),
    );
    let sub_app = if context.dark {
        w!("DarkMode_Explorer")
    } else {
        w!("Explorer")
    };
    let _ = SetWindowTheme(child, sub_app, PCWSTR::null());
    BOOL(1)
}

/// The dialog box GDI resources are replaced and child controls are restyled after a system theme
/// or DPI change.
///
/// `dialog` must be a live dialog box, and `resources` must outlive all of its child HWNDs.
/// Registry, DWM, and theme API failures fall back to a dark theme or default title bar.
unsafe fn rebuild_dialog_visuals(dialog: HWND, resources: *mut DialogVisualResources) {
    rebuild_dialog_visuals_for_dpi(dialog, resources, GetDpiForWindow(dialog).max(96));
}

/// The staged resources are applied to all children, and the row height is committed to the final
/// DPI.
///
/// `resources` must belong to the same UI thread as `dialog` and outlive it. Nested DPI and theme
/// updates are coalesced at the existing boundary. Row height and invalidation use only the final
/// committed DPI. Unsupported or failed DWM or theme operations do not prevent the dialog from
/// working.
unsafe fn rebuild_dialog_visuals_for_dpi(
    dialog: HWND,
    resources: *mut DialogVisualResources,
    requested_dpi: u32,
) {
    let outcome = update_dialog_visual_resources(
        resources,
        requested_dpi.max(96),
        current_dialog_theme(),
        |visual| {
            // SAFETY: Only a Copy snapshot is passed. No Rust reference to the resources remains
            // live during the external call.
            unsafe { apply_dialog_visuals(dialog, visual) };
        },
    );
    if outcome == DialogVisualUpdateOutcome::Applied {
        let row_height = {
            // SAFETY: After the update completes, only the committed DPI is copied. The borrow of
            // the resources ends before the external call.
            (*resources).profile_row_height()
        };
        if let Ok(list) = GetDlgItem(Some(dialog), PROFILE_LIST_ID) {
            let _ = SendMessageW(
                list,
                LB_SETITEMHEIGHT,
                Some(WPARAM(0)),
                Some(LPARAM(row_height as isize)),
            );
        }
        let _ = InvalidateRect(Some(dialog), None, true);
    }
}

const PREFERRED_DIALOG_CLIENT_WIDTH: i32 = 620;

fn dialog_window_style() -> WINDOW_STYLE {
    WS_POPUP | WS_CAPTION | WS_SYSMENU
}

fn dialog_root_ex_style(language: Language) -> WINDOW_EX_STYLE {
    let mut style = WS_EX_DLGMODALFRAME;
    if language == Language::Arabic {
        style = style | WS_EX_LAYOUTRTL | WS_EX_NOINHERITLAYOUT;
    }
    style
}

fn dialog_child_text_ex_style(language: Language) -> WINDOW_EX_STYLE {
    if language == Language::Arabic {
        WS_EX_RTLREADING
    } else {
        WINDOW_EX_STYLE::default()
    }
}

fn physical_to_logical_floor(value: i32, dpi: u32) -> i32 {
    let dpi = dpi.max(96);
    ((i64::from(value.max(0)) * 96) / i64::from(dpi)) as i32
}

/// Measure the width of one line of text in physical pixels using the current dialog body font.
///
/// The `hdc` and `font` must be valid during the call, and the function restores the GDI object
/// chosen before returning. The `text` must be a non-newline localized button label. Measurement
/// failures return an operating system error.
unsafe fn measure_text_width(hdc: HDC, font: HFONT, text: &str) -> io::Result<i32> {
    if hdc.0.is_null() || font.0.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dialog text measurement requires a live DC and font",
        ));
    }
    if text.is_empty() {
        return Ok(0);
    }

    let previous_font = SelectObject(hdc, HGDIOBJ(font.0));
    if previous_font.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    let text = text.encode_utf16().collect::<Vec<_>>();
    let mut size = SIZE::default();
    let measured = GetTextExtentPoint32W(hdc, &text, &mut size).as_bool();
    let _ = SelectObject(hdc, previous_font);
    if measured {
        Ok(size.cx.max(0))
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The active font measures six public button labels in their actual display order.
///
/// The window DC returns successfully or unsuccessfully, without using sensitive data or external
/// I/O.
unsafe fn measure_profile_dialog_buttons(
    dialog: HWND,
    font: HFONT,
    language: Language,
) -> io::Result<[i32; 6]> {
    let dc = GetDC(Some(dialog));
    if dc.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    let labels = profile_dialog_button_labels(language);
    let result = (|| {
        let mut widths = [0; 6];
        for (index, label) in labels.iter().enumerate() {
            widths[index] = measure_text_width(dc, font, label)?;
        }
        Ok(widths)
    })();
    let _ = ReleaseDC(Some(dialog), dc);
    result
}

unsafe fn adjusted_dialog_outer_size(
    client: LogicalRect,
    dpi: u32,
    language: Language,
) -> io::Result<DialogWindowSize> {
    let mut outer = RECT {
        left: 0,
        top: 0,
        right: client.width(),
        bottom: client.height(),
    };
    AdjustWindowRectExForDpi(
        &mut outer,
        dialog_window_style(),
        false,
        dialog_root_ex_style(language),
        dpi.max(96),
    )
    .map_err(win_error)?;
    Ok(DialogWindowSize::new(
        outer.right - outer.left,
        outer.bottom - outer.top,
    ))
}

unsafe fn requested_client_width_for_work_area(
    work_area: Option<DialogWorkArea>,
    dpi: u32,
    language: Language,
) -> i32 {
    let Some(work_area) = work_area else {
        return PREFERRED_DIALOG_CLIENT_WIDTH;
    };
    let work_width = (i64::from(work_area.right) - i64::from(work_area.left))
        .clamp(0, i64::from(i32::MAX)) as i32;
    let empty_client = LogicalRect::default();
    let frame_width = adjusted_dialog_outer_size(empty_client, dpi, language)
        .map(|outer| outer.width.max(0))
        .unwrap_or_default();
    physical_to_logical_floor((work_width - frame_width).max(1), dpi)
        .clamp(1, PREFERRED_DIALOG_CLIENT_WIDTH)
}

unsafe fn maximum_client_height_for_work_area(
    work_area: DialogWorkArea,
    dpi: u32,
    language: Language,
) -> i32 {
    let work_height = (i64::from(work_area.bottom) - i64::from(work_area.top))
        .clamp(0, i64::from(i32::MAX)) as i32;
    let frame_height = adjusted_dialog_outer_size(LogicalRect::default(), dpi, language)
        .map(|outer| outer.height.max(0))
        .unwrap_or_default();
    (work_height - frame_height).max(0)
}

fn translate_rect_y(rect: LogicalRect, offset: i32) -> LogicalRect {
    LogicalRect::new(
        rect.left,
        rect.top + offset,
        rect.right,
        rect.bottom + offset,
    )
}

/// The manager fits the layout to the client height, preserving the manager's fixed height control
/// while reducing the list viewport to complete rows.
///
/// If the `maximum_client_height` can accommodate one row and the remaining controls, it selects
/// only 1 to 3 complete rows. If the work area is smaller, it returns the minimum row layout to
/// avoid damaging control height, and limits the window itself to the final outer boundary in the
/// visible work area.
fn fit_manager_layout_to_client_height(
    mut layout: crate::windows::design::ProfileManagerLayout,
    maximum_client_height: i32,
    dpi: u32,
) -> crate::windows::design::ProfileManagerLayout {
    let row_height = scale_logical(crate::windows::design::ROW_HEIGHT, dpi).max(1);
    let original_rows = (layout.list.height() / row_height).max(1);
    let fixed_height = layout.client.height() - layout.list.height();
    let fitting_rows =
        ((maximum_client_height - fixed_height) / row_height).clamp(1, original_rows);
    let new_list_height = fitting_rows * row_height;
    let reduction = layout.list.height() - new_list_height;
    if reduction <= 0 {
        return layout;
    }

    layout.list.bottom -= reduction;
    layout.selection_edge.bottom = layout.list.bottom;
    for rect in [
        &mut layout.add_control,
        &mut layout.name_label,
        &mut layout.name_edit,
    ] {
        *rect = translate_rect_y(*rect, -reduction);
    }
    for rect in &mut layout.action_buttons {
        *rect = translate_rect_y(*rect, -reduction);
    }
    layout.client.bottom -= reduction;
    layout.content.bottom -= reduction;
    layout
}

/// Limit the requested outer dimensions to the destination work area on both axes and move the
/// current top-left corner into the visible range.
///
/// Supports monitors with negative coordinates and requests larger than the work area. The returned
/// RECT stays within the work area and preserves the requested width and height where possible.
fn bound_dialog_outer_rect(
    current: RECT,
    desired: DialogWindowSize,
    work_area: DialogWorkArea,
) -> RECT {
    let work_width = (i64::from(work_area.right) - i64::from(work_area.left))
        .clamp(0, i64::from(i32::MAX)) as i32;
    let work_height = (i64::from(work_area.bottom) - i64::from(work_area.top))
        .clamp(0, i64::from(i32::MAX)) as i32;
    let width = desired.width.clamp(0, work_width);
    let height = desired.height.clamp(0, work_height);
    let maximum_left = work_area.right - width;
    let maximum_top = work_area.bottom - height;
    let left = current.left.clamp(work_area.left, maximum_left);
    let top = current.top.clamp(work_area.top, maximum_top);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

unsafe fn resize_dialog_for_client(
    dialog: HWND,
    client: LogicalRect,
    dpi: u32,
    language: Language,
    work_area: Option<DialogWorkArea>,
) -> io::Result<()> {
    let outer = adjusted_dialog_outer_size(client, dpi, language)?;
    let mut current = RECT::default();
    let has_current = GetWindowRect(dialog, &mut current).is_ok();
    let bounded = work_area.map(|work_area| {
        if !has_current {
            current.left = work_area.left;
            current.top = work_area.top;
        }
        bound_dialog_outer_rect(current, outer, work_area)
    });
    let (x, y, width, height, flags) = if let Some(rect) = bounded {
        (
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    } else {
        (
            0,
            0,
            outer.width,
            outer.height,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER,
        )
    };
    SetWindowPos(dialog, None, x, y, width, height, flags).map_err(win_error)
}

/// Convert the layout rectangle in physical pixels to the parent window's `SetWindowPos` coordinate
/// system.
///
/// If `mirrored_parent` is true, compensate for the `WS_EX_LAYOUTRTL` parent's horizontal mirroring
/// so the final screen rectangle matches the input `rect` exactly. The vertical coordinates and
/// size stay the same.
fn dialog_child_setpos_rect(
    rect: LogicalRect,
    parent_client_width: i32,
    mirrored_parent: bool,
) -> LogicalRect {
    if mirrored_parent {
        LogicalRect::new(
            parent_client_width - rect.right,
            rect.top,
            parent_client_width - rect.left,
            rect.bottom,
        )
    } else {
        rect
    }
}

unsafe fn move_dialog_control(
    control: HWND,
    desired_physical_rect: LogicalRect,
    parent_client_width: i32,
    mirrored_parent: bool,
) -> io::Result<()> {
    let rect =
        dialog_child_setpos_rect(desired_physical_rect, parent_client_width, mirrored_parent);
    SetWindowPos(
        control,
        None,
        rect.left,
        rect.top,
        rect.width(),
        rect.height(),
        SWP_NOACTIVATE | SWP_NOZORDER,
    )
    .map_err(win_error)
}

/// Measure the manager buttons again using the committed font and DPI and reposition all existing
/// child HWNDs.
///
/// `state` must point to the live state of the same manager window. Copy only the handles and
/// values needed before calling Win32 so no Rust references remain live if `SetWindowPos` reenters
/// the message handler.
unsafe fn relayout_manager_dialog(
    dialog: HWND,
    state: *mut DialogState,
    requested_client_width: i32,
    work_area: Option<DialogWorkArea>,
) -> io::Result<()> {
    let (language, dpi, body_font, list, name_label, edit) = {
        let state = &*state;
        (
            state.language,
            state.resources.dpi,
            state.resources.body_font,
            state.list,
            state.name_label,
            state.edit,
        )
    };
    let measured = measure_profile_dialog_buttons(dialog, body_font, language)?;
    let mut layout = profile_manager_layout(DialogLayoutInput::new(
        requested_client_width,
        dpi,
        language == Language::Arabic,
        measured[..4].try_into().expect("four manager widths"),
    ));
    if let Some(work_area) = work_area {
        layout = fit_manager_layout_to_client_height(
            layout,
            maximum_client_height_for_work_area(work_area, dpi, language),
            dpi,
        );
    }
    resize_dialog_for_client(dialog, layout.client, dpi, language, work_area)?;
    let rtl = language == Language::Arabic;
    let client_width = layout.client.width();

    move_dialog_control(list, layout.list, client_width, rtl)?;
    // Restore the selected row's scroll position when changing from the initial one-pixel list to
    // the actual row height.
    let selected = SendMessageW(list, LB_GETCURSEL, None, None).0;
    if selected >= 0 {
        let _ = SendMessageW(list, LB_SETCURSEL, Some(WPARAM(selected as usize)), None);
    }
    if let Ok(add) = GetDlgItem(Some(dialog), OPEN_ADD_ID) {
        move_dialog_control(add, layout.add_control, client_width, rtl)?;
    }
    move_dialog_control(name_label, layout.name_label, client_width, rtl)?;
    move_dialog_control(edit, layout.name_edit, client_width, rtl)?;
    for (control, rect) in [
        (RENAME_ID, layout.action_buttons[0]),
        (LOGIN_ID, layout.action_buttons[1]),
        (LOGOUT_ID, layout.action_buttons[2]),
        (DELETE_ID, layout.action_buttons[3]),
    ] {
        if let Ok(control) = GetDlgItem(Some(dialog), control) {
            move_dialog_control(control, rect, client_width, rtl)?;
        }
    }
    let _ = InvalidateRect(Some(dialog), None, true);
    Ok(())
}

/// Measures two tasks in the additional dialog box with the committed font and DPI, and moves the
/// existing child HWND.
///
/// `state` reads only Copy values, then performs size changes and child movement. DPI and theme
/// message re-entry does not cause overlapping references. Buttons always preserve the actual
/// measured width of a single-line text and common padding.
unsafe fn relayout_add_dialog(
    dialog: HWND,
    state: *mut AddDialogState,
    requested_client_width: i32,
    work_area: Option<DialogWorkArea>,
) -> io::Result<()> {
    let (language, dpi, body_font, name_label, edit) = {
        let state = &*state;
        (
            state.language,
            state.resources.dpi,
            state.resources.body_font,
            state.name_label,
            state.edit,
        )
    };
    let measured = measure_profile_dialog_buttons(dialog, body_font, language)?;
    let layout = add_profile_layout(DialogLayoutInput::new(
        requested_client_width,
        dpi,
        language == Language::Arabic,
        [measured[4], measured[5], 0, 0],
    ));
    resize_dialog_for_client(dialog, layout.client, dpi, language, work_area)?;
    let rtl = language == Language::Arabic;
    let client_width = layout.client.width();

    move_dialog_control(name_label, layout.name_label, client_width, rtl)?;
    move_dialog_control(edit, layout.name_edit, client_width, rtl)?;
    for (control, rect) in [
        (IDOK.0, layout.action_buttons[0]),
        (IDCANCEL.0, layout.action_buttons[1]),
    ] {
        if let Ok(control) = GetDlgItem(Some(dialog), control) {
            move_dialog_control(control, rect, client_width, rtl)?;
        }
    }
    let _ = InvalidateRect(Some(dialog), None, true);
    Ok(())
}

unsafe fn dialog_control_color(
    resources: &DialogVisualResources,
    message: u32,
    wparam: WPARAM,
) -> LRESULT {
    let dc = HDC(wparam.0 as *mut c_void);
    let _ = SetTextColor(
        dc,
        windows::Win32::Foundation::COLORREF(resources.palette.text.colorref),
    );
    let background = if message == WM_CTLCOLORSTATIC || message == WM_CTLCOLORBTN {
        resources.palette.background.colorref
    } else {
        resources.palette.surface.colorref
    };
    let _ = SetBkColor(dc, windows::Win32::Foundation::COLORREF(background));
    let brush = if message == WM_CTLCOLORSTATIC || message == WM_CTLCOLORBTN {
        resources.background_brush
    } else {
        resources.surface_brush
    };
    LRESULT(brush.0 as isize)
}

unsafe fn erase_dialog_background(
    dialog: HWND,
    resources: &DialogVisualResources,
    wparam: WPARAM,
) -> bool {
    let mut client = RECT::default();
    if GetClientRect(dialog, &mut client).is_err() {
        return false;
    }
    erase_dialog_background_with(resources, |brush| {
        if FillRect(HDC(wparam.0 as *mut c_void), &client, brush) == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    })
}

/// The erase message is treated as successful only if the background brush is valid and the actual
/// fill succeeds.
///
/// If the initial brush allocation fails or `FillRect` fails, `false` is returned to allow the
/// caller to pass to Windows' default handling. The `fill` only receives active brushes without
/// transferring ownership.
fn erase_dialog_background_with<F>(resources: &DialogVisualResources, fill: F) -> bool
where
    F: FnOnce(HBRUSH) -> io::Result<()>,
{
    let brush = resources.background_brush;
    !brush.0.is_null() && fill(brush).is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimaryButtonSurface {
    Normal,
    Hot,
    Pressed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimaryButtonCue {
    None,
    Focus,
    DefaultBorder,
    DefaultBorderAndFocus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PrimaryButtonPaintState {
    surface: PrimaryButtonSurface,
    cue: PrimaryButtonCue,
}

/// Converts the native custom-draw flags into meaningful visual states for the primary button.
///
/// Inactive buttons maintain native neutral rendering with `None` . The primary button
/// distinguishes its border and standard focus rectangle, and preserves both cues when both flags
/// are present.
fn primary_button_paint_state(
    item_state: NMCUSTOMDRAW_DRAW_STATE_FLAGS,
    enabled: bool,
) -> Option<PrimaryButtonPaintState> {
    if !enabled || item_state.contains(CDIS_DISABLED) {
        return None;
    }
    let surface = if item_state.contains(CDIS_SELECTED) {
        PrimaryButtonSurface::Pressed
    } else if item_state.contains(CDIS_HOT) {
        PrimaryButtonSurface::Hot
    } else {
        PrimaryButtonSurface::Normal
    };
    let cue = match (
        item_state.contains(CDIS_DEFAULT),
        item_state.contains(CDIS_FOCUS),
    ) {
        (true, true) => PrimaryButtonCue::DefaultBorderAndFocus,
        (true, false) => PrimaryButtonCue::DefaultBorder,
        (false, true) => PrimaryButtonCue::Focus,
        (false, false) => PrimaryButtonCue::None,
    };
    Some(PrimaryButtonPaintState { surface, cue })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimaryButtonPaintStage {
    DefaultBorder,
    Border,
    Surface,
}

/// A low-level boundary for observing the DC brush color application and restoration in the primary
/// button fill from Win32.
///
/// Like `SetDCBrushColor` , `set_brush_color` returns the previous color or `CLR_INVALID` .
/// `fill_rect` fills the given rectangle with the selected stock DC brush without changing the DC
/// color.
trait PrimaryButtonBrushBackend {
    fn set_brush_color(&mut self, color: COLORREF) -> COLORREF;
    fn fill_rect(&mut self, rect: &RECT) -> io::Result<()>;
}

/// Fills the primary button rectangle and restores the DC brush color successfully across all
/// possible paths. The brush color is restored regardless of whether the fill operation succeeds or
/// fails.
///
/// If the color application fails, the fill operation is not performed. If the application
/// succeeds, the previous color is restored regardless of whether the `FillRect` fails, and if
/// either the fill or the restore fails, an error is returned to the caller, causing it to fall
/// back to native default drawing.
fn fill_primary_button_rect<B: PrimaryButtonBrushBackend>(
    backend: &mut B,
    rect: &RECT,
    color: u32,
) -> io::Result<()> {
    let previous = backend.set_brush_color(COLORREF(color));
    if previous.0 == CLR_INVALID {
        return Err(io::Error::other(
            "primary button brush color could not be applied",
        ));
    }

    let fill_result = backend.fill_rect(rect);
    let restored = backend.set_brush_color(previous);
    if restored.0 == CLR_INVALID {
        return Err(io::Error::other(
            "primary button brush color could not be restored",
        ));
    }
    fill_result
}

struct WindowsPrimaryButtonBrushBackend {
    dc: HDC,
    brush: HBRUSH,
}

impl PrimaryButtonBrushBackend for WindowsPrimaryButtonBrushBackend {
    fn set_brush_color(&mut self, color: COLORREF) -> COLORREF {
        // SAFETY: The DC is valid for the current NM_CUSTOMDRAW notification.
        unsafe { SetDCBrushColor(self.dc, color) }
    }

    fn fill_rect(&mut self, rect: &RECT) -> io::Result<()> {
        // SAFETY: The DC, stock brush, and RECT are valid throughout this synchronous custom paint
        // call.
        if unsafe { FillRect(self.dc, rect, self.brush) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

/// This GDI boundary separates the primary button paint stage and the DC state save/restore.
///
/// The actual implementation uses only the current notification `HDC` , and the test implementation
/// can definitively fail any of the essential steps. Successful selection and color changes must be
/// restored by the caller using the corresponding restore method. The usage of the DC is limited to
/// the notification scope.
trait PrimaryButtonPaintBackend {
    fn fill_rect(
        &mut self,
        stage: PrimaryButtonPaintStage,
        rect: &RECT,
        color: u32,
    ) -> io::Result<()>;
    fn select_font(&mut self, font: HFONT) -> io::Result<HGDIOBJ>;
    fn set_transparent_background(&mut self) -> io::Result<BACKGROUND_MODE>;
    fn set_text_color(&mut self, color: COLORREF) -> io::Result<COLORREF>;
    fn draw_text(&mut self, text: &str, rect: &mut RECT, rtl: bool) -> io::Result<()>;
    fn draw_focus(&mut self, rect: &RECT) -> io::Result<()>;
    fn restore_font(&mut self, font: HGDIOBJ) -> io::Result<()>;
    fn restore_background(&mut self, mode: BACKGROUND_MODE) -> io::Result<()>;
    fn restore_text_color(&mut self, color: COLORREF) -> io::Result<()>;
}

struct WindowsPrimaryButtonPaintBackend {
    dc: HDC,
}

impl PrimaryButtonPaintBackend for WindowsPrimaryButtonPaintBackend {
    fn fill_rect(
        &mut self,
        _stage: PrimaryButtonPaintStage,
        rect: &RECT,
        color: u32,
    ) -> io::Result<()> {
        // SAFETY: DC_BRUSH is a stock object the process does not own and must not delete.
        let brush = unsafe { HBRUSH(GetStockObject(DC_BRUSH).0) };
        if brush.0.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut backend = WindowsPrimaryButtonBrushBackend { dc: self.dc, brush };
        fill_primary_button_rect(&mut backend, rect, color)
    }

    fn select_font(&mut self, font: HFONT) -> io::Result<HGDIOBJ> {
        // SAFETY: The font belongs to the committed dialog resources and remains live until the
        // notification ends.
        let previous = unsafe { SelectObject(self.dc, HGDIOBJ(font.0)) };
        if previous.0.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(previous)
        }
    }

    fn set_transparent_background(&mut self) -> io::Result<BACKGROUND_MODE> {
        // SAFETY: The DC is valid for the current notification.
        let previous = unsafe { SetBkMode(self.dc, TRANSPARENT) };
        if previous == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(BACKGROUND_MODE(previous as u32))
        }
    }

    fn set_text_color(&mut self, color: COLORREF) -> io::Result<COLORREF> {
        // SAFETY: The DC is valid for the current notification.
        let previous = unsafe { SetTextColor(self.dc, color) };
        if previous.0 == CLR_INVALID {
            Err(io::Error::last_os_error())
        } else {
            Ok(previous)
        }
    }

    fn draw_text(&mut self, text: &str, rect: &mut RECT, rtl: bool) -> io::Result<()> {
        let mut text = text.encode_utf16().collect::<Vec<_>>();
        let mut format = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;
        if rtl {
            format |= DT_RTLREADING;
        }
        // SAFETY: The UTF-16 buffer and RECT remain live throughout the synchronous DrawTextW call.
        if unsafe { DrawTextW(self.dc, &mut text, rect, format) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn draw_focus(&mut self, rect: &RECT) -> io::Result<()> {
        // SAFETY: The DC and RECT are valid for the current notification.
        if unsafe { DrawFocusRect(self.dc, rect) }.as_bool() {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn restore_font(&mut self, font: HGDIOBJ) -> io::Result<()> {
        // SAFETY: The font is the previously selected object saved by this backend during the
        // current paint operation.
        if unsafe { SelectObject(self.dc, font) }.0.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn restore_background(&mut self, mode: BACKGROUND_MODE) -> io::Result<()> {
        // SAFETY: The mode is the previous background mode saved by this backend during the current
        // paint operation.
        if unsafe { SetBkMode(self.dc, mode) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn restore_text_color(&mut self, color: COLORREF) -> io::Result<()> {
        // SAFETY: The color is the previous text color saved by this backend during the current
        // paint operation.
        if unsafe { SetTextColor(self.dc, color) }.0 == CLR_INVALID {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

/// Performs all essential steps of the custom paint for the primary button and returns only a
/// successful completion status.
///
/// Reverses the font/background/text DC state in reverse order, regardless of failure points.
/// `false` indicates that the caller should use native default rendering if `CDRF_SKIPDEFAULT` is
/// not returned.
fn paint_primary_button<B: PrimaryButtonPaintBackend>(
    backend: &mut B,
    rect: RECT,
    label: &str,
    font: HFONT,
    palette: DialogPalette,
    rtl: bool,
    state: PrimaryButtonPaintState,
) -> bool {
    if rect.right <= rect.left || rect.bottom <= rect.top || label.is_empty() || font.0.is_null() {
        return false;
    }
    let overlay = match state.surface {
        PrimaryButtonSurface::Pressed => Some(palette.pressed),
        PrimaryButtonSurface::Hot => Some(palette.hover),
        PrimaryButtonSurface::Normal => None,
    };
    let surface = overlay
        .map(|overlay| composite_dialog_color(overlay, palette.focus))
        .unwrap_or(palette.focus.colorref);

    let mut border_rect = rect;
    let mut previous_font = None;
    let mut previous_background = None;
    let mut previous_text = None;
    let painted = (|| -> io::Result<()> {
        if matches!(
            state.cue,
            PrimaryButtonCue::DefaultBorder | PrimaryButtonCue::DefaultBorderAndFocus
        ) {
            backend.fill_rect(
                PrimaryButtonPaintStage::DefaultBorder,
                &border_rect,
                palette.focus.colorref,
            )?;
            border_rect.left += 2;
            border_rect.top += 2;
            border_rect.right -= 2;
            border_rect.bottom -= 2;
        }
        backend.fill_rect(
            PrimaryButtonPaintStage::Border,
            &border_rect,
            palette.border.colorref,
        )?;
        let mut inner = RECT {
            left: border_rect.left + 1,
            top: border_rect.top + 1,
            right: border_rect.right - 1,
            bottom: border_rect.bottom - 1,
        };
        backend.fill_rect(PrimaryButtonPaintStage::Surface, &inner, surface)?;
        previous_font = Some(backend.select_font(font)?);
        previous_background = Some(backend.set_transparent_background()?);
        previous_text = Some(backend.set_text_color(COLORREF(palette.primary_text.colorref))?);
        backend.draw_text(label, &mut inner, rtl)?;
        if matches!(
            state.cue,
            PrimaryButtonCue::Focus | PrimaryButtonCue::DefaultBorderAndFocus
        ) {
            let focus = RECT {
                left: rect.left + 4,
                top: rect.top + 4,
                right: rect.right - 4,
                bottom: rect.bottom - 4,
            };
            backend.draw_focus(&focus)?;
        }
        Ok(())
    })();

    let mut restored = true;
    if let Some(color) = previous_text {
        restored &= backend.restore_text_color(color).is_ok();
    }
    if let Some(mode) = previous_background {
        restored &= backend.restore_background(mode).is_ok();
    }
    if let Some(font) = previous_font {
        restored &= backend.restore_font(font).is_ok();
    }
    painted.is_ok() && restored
}

/// Draws a single line of the Windows highlight color on the active primary button's
/// `NM_CUSTOMDRAW` notification.
///
/// If the notification is not for the target button or prepaint stage, or if the button is
/// inactive, the native default rendering is maintained. `lparam` must be the current `WM_NOTIFY`
/// 's `NMCUSTOMDRAW` , and the GDI selection object and color/background mode must be restored
/// before returning. Unsupported custom draws are discarded implicitly.
unsafe fn draw_primary_button_notification(
    lparam: LPARAM,
    expected_id: i32,
    label: &str,
    font: HFONT,
    palette: DialogPalette,
    rtl: bool,
) -> LRESULT {
    if lparam.0 == 0 {
        return LRESULT(0);
    }
    let draw = &*(lparam.0 as *const NMCUSTOMDRAW);
    if draw.hdr.code != NM_CUSTOMDRAW
        || draw.hdr.idFrom != expected_id as usize
        || draw.dwDrawStage != CDDS_PREPAINT
        || draw.hdc.0.is_null()
    {
        return LRESULT(0);
    }
    let Some(state) = primary_button_paint_state(
        draw.uItemState,
        IsWindowEnabled(draw.hdr.hwndFrom).as_bool(),
    ) else {
        return LRESULT(0);
    };
    let mut backend = WindowsPrimaryButtonPaintBackend { dc: draw.hdc };
    if paint_primary_button(&mut backend, draw.rc, label, font, palette, rtl, state) {
        LRESULT(CDRF_SKIPDEFAULT as isize)
    } else {
        LRESULT(0)
    }
}

struct DialogState {
    controller: ProfileDialogController,
    interaction: ProfileManagerDialogState,
    language: Language,
    list: HWND,
    name_label: HWND,
    edit: HWND,
    add_tooltip: HWND,
    add_tooltip_text: Vec<u16>,
    resources: DialogVisualResources,
}

struct AddDialogState {
    name_label: HWND,
    edit: HWND,
    language: Language,
    result: Option<ProfileDialogAction>,
    interaction: AddProfilePromptState,
    resources: DialogVisualResources,
}

/// The role of the design palette to be applied to the profile row background.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileRowSurfaceRole {
    /// The default surface role for an unselected list row.
    Neutral,
    /// The surfaced role for native list selection being applied.
    Selected,
}

/// The pure visual state to be passed to the owner-draw profile row.
///
/// Does not store the DC brush color or the GDI handle itself, but only contains typed usage of
/// native selection and focus, and text marking status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProfileRowVisualState {
    surface: ProfileRowSurfaceRole,
    progress: Option<(u8, ProfileUsageStatus)>,
    system_marker: bool,
    current_marker: bool,
    focused: bool,
}

/// Transforms the profile row visual model and native item state into an owner-draw decision. This
/// function does not create an indicator if the login state is required or the percent/status pair
/// is incomplete. Valid percent values are limited to 100 to prevent exceeding the width of the row
/// even when damaged external input is present. The function does not parse strings or modify the
/// global `UsageLevel` policy.
///
/// Progress indicators are not created for login-required states or percent/status pairs that are
/// incomplete.
/// Valid percent values are limited to 100 to prevent them from exceeding the line width even when
/// encountering damaged external input. The function does not parse strings or modify the global
/// `UsageLevel` policy.
fn profile_row_visual_state(
    profile: &UsageProfileView,
    selected: bool,
    focused: bool,
) -> ProfileRowVisualState {
    let progress = if profile.login_required {
        None
    } else {
        profile
            .used_percent
            .zip(profile.usage_status)
            .map(|(percent, status)| (percent.min(100), status))
    };
    ProfileRowVisualState {
        surface: if selected {
            ProfileRowSurfaceRole::Selected
        } else {
            ProfileRowSurfaceRole::Neutral
        },
        progress,
        system_marker: profile.id == crate::UsageProfileId::System,
        current_marker: profile.selected,
        focused,
    }
}

/// The transparent dialog box color is composited with the transparent line surface using the Win32
/// `COLORREF` .
///
/// `foreground.opacity` is applied equally to each BGR channel, resulting in an opaque color that
/// can be directly passed to the GDI solid brush. The function does not use floating-point numbers
/// or external state.
fn composite_dialog_color(foreground: DialogColor, background: DialogColor) -> u32 {
    let alpha = u32::from(foreground.opacity);
    let inverse = u32::from(u8::MAX) - alpha;
    let blend = |shift: u32| {
        let foreground_channel = (foreground.colorref >> shift) & 0xff;
        let background_channel = (background.colorref >> shift) & 0xff;
        (foreground_channel * alpha + background_channel * inverse + 127) / 255
    };
    blend(0) | (blend(8) << 8) | (blend(16) << 16)
}

/// Layouts the first line of the profile row, taking into account the actual width of the role
/// marker. The remaining area is assigned to the name. If the width is extremely narrow, the marker
/// is prioritized, and the name area is reduced to 0 to prevent the role meaning from being
/// combined with the name substring.
///
/// Separates the GDI state changes and stock fallback for the owner-draw row into observable
/// boundaries. The implementation must save and restore the entire DC state for each drawing
/// attempt, apply and restore DC brush color, apply and restore text state, and use the system
/// color brush and built-in `DEFAULT_GUI_FONT` . The detailed recovery is the best attempt for
/// deterministic cleanup, and the safety of subsequent drawing depends only on the overall
/// checkpoint recovery result. Test implementations inject failure points deterministically without
/// an actual HDC.
fn profile_row_surface_color(palette: DialogPalette, role: ProfileRowSurfaceRole) -> u32 {
    match role {
        ProfileRowSurfaceRole::Neutral => palette.background.colorref,
        ProfileRowSurfaceRole::Selected => palette.elevated_surface.colorref,
    }
}

/// Stores and restores the entire DC brush and text state, applies and restores DC brush color,
/// applies and restores text state, and uses the system color brush and built-in `DEFAULT_GUI_FONT`
/// . The detailed recovery is the best attempt for deterministic cleanup, and the safety of
/// subsequent drawing depends only on the overall checkpoint recovery result.
///
/// `dpi` is scaled to 96 DPI if it is less than 96. The returned value is the physical pixel left
/// and right padding used by the owner-draw line text and progress indicator.
fn profile_row_content_padding(dpi: u32) -> i32 {
    scale_logical(crate::windows::design::OUTER_PADDING, dpi)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProfileRowFirstLineLayout {
    name: LogicalRect,
    markers: Option<LogicalRect>,
}

/// Recovers to a minimal row by drawing the system color and stock font if custom path drawing
/// fails. The `paint_profile_row_with_fallback` function is used to draw the custom path brush,
/// fill, text, focus, or detailed state recovery error.
///
/// `line` and `marker_width` are the physical pixels of the current DPI. In LTR, the marker is
/// positioned to the right, and in RTL, it is positioned to the left, with DPI-scaled spacing
/// between the name and the marker. If the width is extremely narrow, the marker is prioritized,
/// and the name area is reduced to 0 to prevent the abbreviation of the name from disappearing
/// together with the line.
fn profile_row_first_line_layout(
    line: LogicalRect,
    marker_width: i32,
    dpi: u32,
    rtl: bool,
) -> ProfileRowFirstLineLayout {
    let width = line.width().max(0);
    let marker_width = marker_width.clamp(0, width);
    if marker_width == 0 {
        return ProfileRowFirstLineLayout {
            name: line,
            markers: None,
        };
    }
    let gap = scale_logical(crate::windows::design::GAP_8, dpi).min(width - marker_width);
    if rtl {
        let markers = LogicalRect::new(line.left, line.top, line.left + marker_width, line.bottom);
        ProfileRowFirstLineLayout {
            name: LogicalRect::new(markers.right + gap, line.top, line.right, line.bottom),
            markers: Some(markers),
        }
    } else {
        let markers =
            LogicalRect::new(line.right - marker_width, line.top, line.right, line.bottom);
        ProfileRowFirstLineLayout {
            name: LogicalRect::new(line.left, line.top, markers.left - gap, line.bottom),
            markers: Some(markers),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileRowFillStage {
    Surface,
    Separator,
    SelectionEdge,
    ProgressTrack,
    ProgressFill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileRowTextStage {
    Name,
    Email,
    Markers,
    Summary,
    Details,
    Fallback,
}

/// Draws the profile row, using the current DPI and palette, and recovers to the stock GDI if
/// custom path drawing fails. The `item.hDC` and `item.rcItem` must be within the range allowed by
/// Windows for the current drawing callback. The caller must end all Rust borrows to the dialog box
/// state and all GDI calls before drawing the GDI call.
///
/// The implementation must save and restore the entire DC state on each drawing attempt, restore
/// the DC brush color and state, restore the text state in reverse order, and ensure the use of the
/// `DEFAULT_GUI_FONT` . Detailed restoration is the best attempt for deterministic cleanup, and the
/// safety of subsequent drawing depends only on the result of the overall checkpoint restoration.
/// Test implementations inject failure points deterministically without a real HDC.
trait ProfileRowPaintBackend {
    fn save_dc_checkpoint(&mut self) -> io::Result<i32>;
    fn restore_dc_checkpoint(&mut self, checkpoint: i32) -> io::Result<()>;
    fn apply_fill_color(&mut self, color: COLORREF) -> io::Result<COLORREF>;
    fn fill_custom_rect(&mut self, stage: ProfileRowFillStage, rect: &RECT) -> io::Result<()>;
    fn restore_fill_color(&mut self, color: COLORREF) -> io::Result<()>;
    fn fill_system_rect(&mut self, rect: &RECT, selected: bool) -> io::Result<COLORREF>;
    fn default_gui_font(&mut self) -> io::Result<HFONT>;
    fn select_font(&mut self, font: HFONT) -> io::Result<HGDIOBJ>;
    fn set_transparent_background(&mut self) -> io::Result<BACKGROUND_MODE>;
    fn set_text_color(&mut self, color: COLORREF) -> io::Result<COLORREF>;
    fn measure_text_width(&mut self, text: &str) -> io::Result<i32>;
    fn draw_text(
        &mut self,
        stage: ProfileRowTextStage,
        text: &str,
        rect: &mut RECT,
        format: DRAW_TEXT_FORMAT,
    ) -> io::Result<()>;
    fn draw_focus(&mut self, rect: &RECT) -> io::Result<()>;
    fn restore_font(&mut self, font: HGDIOBJ) -> io::Result<()>;
    fn restore_background(&mut self, mode: BACKGROUND_MODE) -> io::Result<()>;
    fn restore_text_color(&mut self, color: COLORREF) -> io::Result<()>;
}

struct WindowsProfileRowPaintBackend {
    dc: HDC,
    dc_brush: HBRUSH,
}

impl WindowsProfileRowPaintBackend {
    /// The current `WM_DRAWITEM` HDC is created and the stock DC brush handle is stored.
    ///
    /// Unsafe fn new(dc: HDC) -> Self: stock object ownership is not taken, and the null stock
    /// brush is passed to custom fill failure, and the system color brush fallback is continuously
    /// attempted. The function does not use floating-point numbers or external state.
    unsafe fn new(dc: HDC) -> Self {
        Self {
            dc,
            dc_brush: HBRUSH(GetStockObject(DC_BRUSH).0),
        }
    }
}

impl ProfileRowPaintBackend for WindowsProfileRowPaintBackend {
    fn save_dc_checkpoint(&mut self) -> io::Result<i32> {
        let checkpoint = unsafe { SaveDC(self.dc) };
        if checkpoint == 0 {
            Err(io::Error::other(
                "profile row DC checkpoint could not be saved",
            ))
        } else {
            Ok(checkpoint)
        }
    }

    fn restore_dc_checkpoint(&mut self, checkpoint: i32) -> io::Result<()> {
        if unsafe { RestoreDC(self.dc, checkpoint) }.as_bool() {
            Ok(())
        } else {
            Err(io::Error::other(
                "profile row DC checkpoint could not be restored",
            ))
        }
    }

    fn apply_fill_color(&mut self, color: COLORREF) -> io::Result<COLORREF> {
        let previous = unsafe { SetDCBrushColor(self.dc, color) };
        if previous.0 == CLR_INVALID {
            Err(io::Error::other(
                "profile row brush color could not be applied",
            ))
        } else {
            Ok(previous)
        }
    }

    fn fill_custom_rect(&mut self, _stage: ProfileRowFillStage, rect: &RECT) -> io::Result<()> {
        if self.dc_brush.0.is_null() {
            return Err(io::Error::other(
                "profile row stock DC brush is unavailable",
            ));
        }
        if unsafe { FillRect(self.dc, rect, self.dc_brush) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn restore_fill_color(&mut self, color: COLORREF) -> io::Result<()> {
        if unsafe { SetDCBrushColor(self.dc, color) }.0 == CLR_INVALID {
            Err(io::Error::other(
                "profile row brush color could not be restored",
            ))
        } else {
            Ok(())
        }
    }

    fn fill_system_rect(&mut self, rect: &RECT, selected: bool) -> io::Result<COLORREF> {
        let (background, text) = if selected {
            (COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT)
        } else {
            (COLOR_WINDOW, COLOR_WINDOWTEXT)
        };
        let brush = unsafe { GetSysColorBrush(background) };
        if brush.0.is_null() || unsafe { FillRect(self.dc, rect, brush) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(COLORREF(unsafe { GetSysColor(text) }))
        }
    }

    fn default_gui_font(&mut self) -> io::Result<HFONT> {
        let font = unsafe { HFONT(GetStockObject(DEFAULT_GUI_FONT).0) };
        if font.0.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(font)
        }
    }

    fn select_font(&mut self, font: HFONT) -> io::Result<HGDIOBJ> {
        let previous = unsafe { SelectObject(self.dc, HGDIOBJ(font.0)) };
        if previous.0.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(previous)
        }
    }

    fn set_transparent_background(&mut self) -> io::Result<BACKGROUND_MODE> {
        let previous = unsafe { SetBkMode(self.dc, TRANSPARENT) };
        if previous == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(BACKGROUND_MODE(previous as u32))
        }
    }

    fn set_text_color(&mut self, color: COLORREF) -> io::Result<COLORREF> {
        let previous = unsafe { SetTextColor(self.dc, color) };
        if previous.0 == CLR_INVALID {
            Err(io::Error::last_os_error())
        } else {
            Ok(previous)
        }
    }

    fn measure_text_width(&mut self, text: &str) -> io::Result<i32> {
        if text.is_empty() {
            return Ok(0);
        }
        let text = text.encode_utf16().collect::<Vec<_>>();
        let mut size = SIZE::default();
        if unsafe { GetTextExtentPoint32W(self.dc, &text, &mut size) }.as_bool() {
            Ok(size.cx.max(0))
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn draw_text(
        &mut self,
        _stage: ProfileRowTextStage,
        text: &str,
        rect: &mut RECT,
        format: DRAW_TEXT_FORMAT,
    ) -> io::Result<()> {
        if text.is_empty() || rect.right <= rect.left || rect.bottom <= rect.top {
            return Ok(());
        }
        let mut text = text.encode_utf16().collect::<Vec<_>>();
        if unsafe { DrawTextW(self.dc, &mut text, rect, format) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn draw_focus(&mut self, rect: &RECT) -> io::Result<()> {
        if unsafe { DrawFocusRect(self.dc, rect) }.as_bool() {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn restore_font(&mut self, font: HGDIOBJ) -> io::Result<()> {
        if unsafe { SelectObject(self.dc, font) }.0.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn restore_background(&mut self, mode: BACKGROUND_MODE) -> io::Result<()> {
        if unsafe { SetBkMode(self.dc, mode) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn restore_text_color(&mut self, color: COLORREF) -> io::Result<()> {
        if unsafe { SetTextColor(self.dc, color) }.0 == CLR_INVALID {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

fn paint_profile_row_custom_fill<B: ProfileRowPaintBackend>(
    backend: &mut B,
    stage: ProfileRowFillStage,
    rect: &RECT,
    color: u32,
) -> io::Result<()> {
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return Ok(());
    }
    let previous = backend.apply_fill_color(COLORREF(color))?;
    let fill_result = backend.fill_custom_rect(stage, rect);
    let restore_result = backend.restore_fill_color(previous);
    match (fill_result, restore_result) {
        (Err(error), _) | (Ok(()), Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    }
}

fn restore_profile_row_text_state<B: ProfileRowPaintBackend>(
    backend: &mut B,
    previous_font: Option<HGDIOBJ>,
    previous_background: Option<BACKGROUND_MODE>,
    previous_text: Option<COLORREF>,
) -> io::Result<()> {
    let mut first_error = None;
    if let Some(color) = previous_text {
        if let Err(error) = backend.restore_text_color(color) {
            first_error = Some(error);
        }
    }
    if let Some(mode) = previous_background {
        if let Err(error) = backend.restore_background(mode) {
            first_error.get_or_insert(error);
        }
    }
    if let Some(font) = previous_font {
        if let Err(error) = backend.restore_font(font) {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn directional_profile_text_format(rtl: bool) -> DRAW_TEXT_FORMAT {
    let mut format = DT_SINGLELINE | DT_NOPREFIX;
    if rtl {
        format |= DT_RTLREADING | DT_RIGHT;
    }
    format
}

fn rect_from_logical(rect: LogicalRect) -> RECT {
    RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_profile_row_custom<B: ProfileRowPaintBackend>(
    backend: &mut B,
    rect: RECT,
    profile: &UsageProfileView,
    copy: &ProfileManagerRowText,
    visuals: ProfileRowPaintResources,
    rtl: bool,
    selected: bool,
    focused: bool,
) -> io::Result<()> {
    if rect.right <= rect.left || rect.bottom <= rect.top || visuals.body_font.0.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid profile row drawing target",
        ));
    }
    let visual = profile_row_visual_state(profile, selected, focused);
    let surface_color = profile_row_surface_color(visuals.palette, visual.surface);
    paint_profile_row_custom_fill(backend, ProfileRowFillStage::Surface, &rect, surface_color)?;
    paint_profile_row_custom_fill(
        backend,
        ProfileRowFillStage::Separator,
        &RECT {
            top: rect.bottom - scale_logical(1, visuals.dpi).max(1),
            ..rect
        },
        visuals.palette.subtle_border.colorref,
    )?;

    let edge_width = scale_logical(crate::windows::design::SELECTION_EDGE, visuals.dpi).max(1);
    if selected {
        let edge = if rtl {
            RECT {
                left: rect.right - edge_width,
                right: rect.right,
                ..rect
            }
        } else {
            RECT {
                left: rect.left,
                right: rect.left + edge_width,
                ..rect
            }
        };
        paint_profile_row_custom_fill(
            backend,
            ProfileRowFillStage::SelectionEdge,
            &edge,
            visuals.palette.focus.colorref,
        )?;
    }

    let horizontal_padding = profile_row_content_padding(visuals.dpi);
    let leading_inset = horizontal_padding + edge_width;
    let content_left = rect.left
        + if rtl {
            horizontal_padding
        } else {
            leading_inset
        };
    let content_right = rect.right
        - if rtl {
            leading_inset
        } else {
            horizontal_padding
        };
    if content_right <= content_left {
        return Ok(());
    }

    if let Some((percent, status)) = visual.progress {
        let progress_height =
            scale_logical(crate::windows::design::PROGRESS_HEIGHT, visuals.dpi).max(1);
        let progress_bottom = rect.bottom - scale_logical(5, visuals.dpi);
        let progress_track = RECT {
            left: content_left,
            top: progress_bottom - progress_height,
            right: content_right,
            bottom: progress_bottom,
        };
        let track_color = composite_dialog_color(
            visuals.palette.progress_track,
            DialogColor::opaque(surface_color),
        );
        paint_profile_row_custom_fill(
            backend,
            ProfileRowFillStage::ProgressTrack,
            &progress_track,
            track_color,
        )?;
        let track_width = (content_right - content_left).max(0);
        let fill_width = (i64::from(track_width) * i64::from(percent.min(100)) / 100) as i32;
        if fill_width > 0 {
            let progress_fill = if rtl {
                RECT {
                    left: content_right - fill_width,
                    right: content_right,
                    ..progress_track
                }
            } else {
                RECT {
                    left: content_left,
                    right: content_left + fill_width,
                    ..progress_track
                }
            };
            paint_profile_row_custom_fill(
                backend,
                ProfileRowFillStage::ProgressFill,
                &progress_fill,
                visuals.palette.status(status),
            )?;
        }
    }

    let mut previous_font = None;
    let mut previous_background = None;
    let mut previous_text = None;
    let painted = (|| -> io::Result<()> {
        previous_font = Some(backend.select_font(visuals.body_font)?);
        previous_background = Some(backend.set_transparent_background()?);
        previous_text = Some(backend.set_text_color(COLORREF(visuals.palette.text.colorref))?);

        let base_format = directional_profile_text_format(rtl);
        let marker_text = copy.markers.join(" · ");
        let first_line = LogicalRect::new(
            content_left,
            rect.top + scale_logical(5, visuals.dpi),
            content_right,
            rect.top + scale_logical(24, visuals.dpi),
        );
        let marker_width = backend.measure_text_width(&marker_text)?;
        let first_line = profile_row_first_line_layout(first_line, marker_width, visuals.dpi, rtl);
        let mut name_rect = rect_from_logical(first_line.name);
        backend.select_font(visuals.heading_font)?;
        backend.draw_text(
            ProfileRowTextStage::Name,
            &copy.name,
            &mut name_rect,
            base_format | DT_END_ELLIPSIS,
        )?;
        backend.select_font(visuals.body_font)?;
        backend.set_text_color(COLORREF(visuals.palette.secondary_text.colorref))?;
        if let Some(marker_rect) = first_line.markers {
            let mut marker_rect = rect_from_logical(marker_rect);
            backend.draw_text(
                ProfileRowTextStage::Markers,
                &marker_text,
                &mut marker_rect,
                base_format,
            )?;
        }
        let mut email_rect = RECT {
            left: content_left,
            top: rect.top + scale_logical(26, visuals.dpi),
            right: content_right,
            bottom: rect.top + scale_logical(43, visuals.dpi),
        };
        backend.draw_text(
            ProfileRowTextStage::Email,
            copy.account_email
                .as_ref()
                .map_or("—", crate::AccountEmail::as_str),
            &mut email_rect,
            (base_format & !DT_RTLREADING) | DT_END_ELLIPSIS,
        )?;
        let mut summary_rect = RECT {
            top: rect.top + scale_logical(43, visuals.dpi),
            bottom: rect.top + scale_logical(60, visuals.dpi),
            ..email_rect
        };
        backend.draw_text(
            ProfileRowTextStage::Summary,
            &copy.summary,
            &mut summary_rect,
            base_format | DT_END_ELLIPSIS,
        )?;
        let mut details_rect = RECT {
            left: content_left,
            top: rect.top + scale_logical(60, visuals.dpi),
            right: content_right,
            bottom: rect.top + scale_logical(77, visuals.dpi),
        };
        backend.draw_text(
            ProfileRowTextStage::Details,
            &copy.details,
            &mut details_rect,
            base_format | DT_END_ELLIPSIS,
        )?;
        if visual.focused {
            backend.draw_focus(&RECT {
                left: rect.left + 1,
                top: rect.top + 1,
                right: rect.right - 1,
                bottom: rect.bottom - 1,
            })?;
        }
        Ok(())
    })();
    let restored =
        restore_profile_row_text_state(backend, previous_font, previous_background, previous_text);
    painted.and(restored)
}

fn paint_profile_row_fallback<B: ProfileRowPaintBackend>(
    backend: &mut B,
    rect: RECT,
    accessible_text: &str,
    rtl: bool,
    selected: bool,
    focused: bool,
) -> io::Result<()> {
    let text_color = backend.fill_system_rect(&rect, selected)?;
    let font = backend.default_gui_font()?;
    let mut previous_font = None;
    let mut previous_background = None;
    let mut previous_text = None;
    let painted = (|| -> io::Result<()> {
        previous_font = Some(backend.select_font(font)?);
        previous_background = Some(backend.set_transparent_background()?);
        previous_text = Some(backend.set_text_color(text_color)?);
        let mut text_rect = RECT {
            left: rect.left + 2,
            top: rect.top,
            right: rect.right - 2,
            bottom: rect.bottom,
        };
        backend.draw_text(
            ProfileRowTextStage::Fallback,
            accessible_text,
            &mut text_rect,
            directional_profile_text_format(rtl) | DT_END_ELLIPSIS | DT_VCENTER,
        )?;
        if focused {
            backend.draw_focus(&RECT {
                left: rect.left + 1,
                top: rect.top + 1,
                right: rect.right - 1,
                bottom: rect.bottom - 1,
            })?;
        }
        Ok(())
    })();
    let restored =
        restore_profile_row_text_state(backend, previous_font, previous_background, previous_text);
    painted.and(restored)
}

/// Paint_profile_row_checkpointed<B, F>(backend: &mut B, paint: F) -> io::Result<bool>: `paint`
/// fails, the internal recovery steps are executed first, and the checkpoint is recovered before
/// the fallback is attempted.
///
/// Even if `paint` fails, the internal detailed restore procedure is executed first, and then the
/// checkpoint is restored. `Ok(true)` indicates that drawing and checkpoint restoration have both
/// succeeded, while `Ok(false)` indicates that drawing has failed but checkpoint restoration has
/// succeeded, allowing other paths to safely attempt them. If calls corresponding to `SaveDC` or
/// `RestoreDC` fail, the HDC state cannot be trusted, and an error is returned.
fn paint_profile_row_checkpointed<B, F>(backend: &mut B, paint: F) -> io::Result<bool>
where
    B: ProfileRowPaintBackend,
    F: FnOnce(&mut B) -> io::Result<()>,
{
    let checkpoint = backend.save_dc_checkpoint()?;
    let painted = paint(backend);
    backend.restore_dc_checkpoint(checkpoint)?;
    Ok(painted.is_ok())
}

/// Unsafe fn draw_profile_row: The profile flow passes the actual message path to the profile flow
/// as an observable boundary for display. The test backend observes paths and results mapping, and
/// the product backend calls the existing centered `MessageBoxW` boundary.
///
/// Custom brush application, fill, text, focus, or detailed state restore errors are only passed as
/// a fallback when the entire DC checkpoint has been restored. Each path uses an independent
/// checkpoint, and only if one of the two paths completes all drawing and checkpoint restoration,
/// it returns `true` . If checkpoint saving or restoring fails, the HDC state is not trusted and
/// `false` is immediately returned, so the `WM_DRAWITEM` caller does not incorrectly report that it
/// has handled unsafe owner-draw.
#[allow(clippy::too_many_arguments)]
fn paint_profile_row_with_fallback<B: ProfileRowPaintBackend>(
    backend: &mut B,
    rect: RECT,
    profile: &UsageProfileView,
    copy: &ProfileManagerRowText,
    accessible_text: &str,
    visuals: ProfileRowPaintResources,
    rtl: bool,
    selected: bool,
    focused: bool,
) -> bool {
    match paint_profile_row_checkpointed(backend, |backend| {
        paint_profile_row_custom(
            backend, rect, profile, copy, visuals, rtl, selected, focused,
        )
    }) {
        Ok(true) => true,
        Ok(false) => paint_profile_row_checkpointed(backend, |backend| {
            paint_profile_row_fallback(backend, rect, accessible_text, rtl, selected, focused)
        })
        .is_ok_and(|painted| painted),
        Err(_) => false,
    }
}

/// The function does not use floating-point numbers or external state.
///
/// The `item` must be the currently provided live listbox item for the `WM_DRAWITEM` message.
/// `profile` , `copy` , `accessible_text` are read-only copies of the owned usage, and `visuals` is
/// a snapshot copied from the dialog source. The function only proceeds with rendering progress if
/// a typed usage pair exists, and does not parse strings. In case of a custom path failure, the
/// minimum row is redrawn using the full accessibility string.
///
/// # Safety
///
/// `item.hDC` and `item.rcItem` must be valid for the current Windows draw callback. The caller
/// must end all Rust borrows of the dialog state and resource objects before making synchronous GDI
/// calls. Each custom and fallback draw attempt has its own `SaveDC` /`RestoreDC` boundary. If
/// restoring the device context fails, no further drawing is attempted on that HDC.
unsafe fn draw_profile_row(
    item: &DRAWITEMSTRUCT,
    profile: &UsageProfileView,
    copy: &ProfileManagerRowText,
    accessible_text: &str,
    visuals: ProfileRowPaintResources,
    rtl: bool,
) -> io::Result<()> {
    if item.hDC.0.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid profile row drawing target",
        ));
    }
    let mut backend = WindowsProfileRowPaintBackend::new(item.hDC);
    let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
    let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
    if paint_profile_row_with_fallback(
        &mut backend,
        item.rcItem,
        profile,
        copy,
        accessible_text,
        visuals,
        rtl,
        selected,
        focused,
    ) {
        Ok(())
    } else {
        Err(io::Error::other(
            "profile row custom and fallback painting both failed",
        ))
    }
}

/// The function does not use floating-point numbers or external state.
///
/// Test backends observe path and result mappings without opening a Win32 UI, while product
/// backends call the existing centered `MessageBoxW` boundary.
trait ProfileMessagePresenter {
    fn present(
        &mut self,
        route: ProfileMessageRoute,
        owner: HWND,
        message: &str,
        title: &str,
        style: MESSAGEBOX_STYLE,
    ) -> io::Result<MESSAGEBOX_RESULT>;
}

struct CenteredProfileMessagePresenter(Language);

impl ProfileMessagePresenter for CenteredProfileMessagePresenter {
    fn present(
        &mut self,
        route: ProfileMessageRoute,
        owner: HWND,
        message: &str,
        title: &str,
        style: MESSAGEBOX_STYLE,
    ) -> io::Result<MESSAGEBOX_RESULT> {
        // SAFETY: Production callers pass a live modal owner or a zero handle as before. The
        // presenter copies the input strings into owned UTF-16 buffers at the shared entry point.
        unsafe { show_profile_message(route, owner, message, title, style, self.0) }
    }
}

struct ModalWindowGuard {
    dialog: HWND,
    owner: HWND,
    lifecycle: ModalDialogLifecycle,
}

impl ModalWindowGuard {
    unsafe fn new(dialog: HWND, owner: HWND) -> Self {
        let owner_present = owner != HWND::default() && IsWindow(Some(owner)).as_bool();
        let owner_was_enabled = owner_present && IsWindowEnabled(owner).as_bool();
        let mut lifecycle = ModalDialogLifecycle::new(owner_present, owner_was_enabled);
        lifecycle.window_created();
        Self {
            dialog,
            owner,
            lifecycle,
        }
    }

    unsafe fn disable_owner(&mut self) {
        if self.lifecycle.should_disable_owner() {
            let _ = EnableWindow(self.owner, false);
            self.lifecycle.owner_disabled();
        }
    }
}

impl Drop for ModalWindowGuard {
    fn drop(&mut self) {
        unsafe {
            if !IsWindow(Some(self.dialog)).as_bool() {
                self.lifecycle.window_destroyed();
            }
            for action in self.lifecycle.cleanup_actions() {
                match action {
                    ModalCleanupAction::ClearWindowState => {
                        SetWindowLongPtrW(self.dialog, GWLP_USERDATA, 0);
                    }
                    ModalCleanupAction::DestroyWindow => {
                        let _ = DestroyWindow(self.dialog);
                    }
                    ModalCleanupAction::RestoreOwner => {
                        let _ = EnableWindow(self.owner, true);
                        let _ = SetForegroundWindow(self.owner);
                    }
                }
            }
        }
    }
}

thread_local! {
    /// The current UI thread consumes the work area for the next `MessageBoxW` profile, named
    /// "CenteredMessageBoxRequest".
    static CENTERED_MESSAGE_BOX_REQUEST: RefCell<CenteredMessageBoxRequestState> =
        RefCell::new(CenteredMessageBoxRequestState::default());
}

/// This is a current thread CBT hook, applicable only to a single `MessageBoxW` call for a profile.
///
/// Upon creation, it stores the previous thread's local request as a value, and restores that
/// request regardless of the hook's deallocation; this prevents lost state even with nested calls.
trait CenteredMessageBoxHookBackend {
    type Hook;

    /// Installs the current self and returns a handle representing the hook's ownership.
    fn install(&mut self) -> Option<Self::Hook>;

    /// This hook must be unhooked exactly once by the caller.
    fn unhook(&mut self, hook: Self::Hook);
}

struct WindowsCenteredMessageBoxHookBackend;

impl CenteredMessageBoxHookBackend for WindowsCenteredMessageBoxHookBackend {
    type Hook = HHOOK;

    fn install(&mut self) -> Option<Self::Hook> {
        // SAFETY: The static callback is attached only to the calling thread. No cross-module hook
        // is installed.
        unsafe {
            SetWindowsHookExW(
                WH_CBT,
                Some(centered_message_box_hook),
                None,
                GetCurrentThreadId(),
            )
            .ok()
        }
    }

    fn unhook(&mut self, hook: Self::Hook) {
        // SAFETY: `hook` is the handle this backend successfully installed and passed to the guard.
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
    }
}

struct CenteredMessageBoxHookGuard<
    B: CenteredMessageBoxHookBackend = WindowsCenteredMessageBoxHookBackend,
> {
    hook: Option<B::Hook>,
    backend: B,
    previous_request: Option<CenteredMessageBoxRequest>,
}

impl CenteredMessageBoxHookGuard<WindowsCenteredMessageBoxHookBackend> {
    /// Installs the interpreted work area and connects the current thread to the CBT hook.
    ///
    /// If hook installation or thread local access fails, it does not leave a request and returns
    /// `None` . The caller must maintain the default Windows behavior in this case, calling
    /// `MessageBoxW` .
    fn install(work_area: DialogWorkArea) -> Option<Self> {
        Self::install_with_backend(work_area, WindowsCenteredMessageBoxHookBackend)
    }
}

impl<B: CenteredMessageBoxHookBackend> CenteredMessageBoxHookGuard<B> {
    /// Bundles the work area request and the injected backend into a single RAII lifetime.
    ///
    /// If the backend installation fails, it immediately restores the previous thread's local value
    /// without leaving a new request.
    fn install_with_backend(work_area: DialogWorkArea, mut backend: B) -> Option<Self> {
        let request = CenteredMessageBoxRequest::new(work_area);
        let previous_request = CENTERED_MESSAGE_BOX_REQUEST.with(|state| {
            state
                .try_borrow_mut()
                .ok()
                .map(|mut state| state.install(request))
        })?;

        let hook = match backend.install() {
            Some(hook) => hook,
            None => {
                CENTERED_MESSAGE_BOX_REQUEST.with(|state| {
                    state.borrow_mut().restore(previous_request);
                });
                return None;
            }
        };

        Some(Self {
            hook: Some(hook),
            backend,
            previous_request,
        })
    }
}

impl<B: CenteredMessageBoxHookBackend> Drop for CenteredMessageBoxHookGuard<B> {
    fn drop(&mut self) {
        if let Some(hook) = self.hook.take() {
            self.backend.unhook(hook);
        }
        CENTERED_MESSAGE_BOX_REQUEST.with(|state| {
            state.borrow_mut().restore(self.previous_request);
        });
    }
}

/// Consumes the first `HCBT_ACTIVATE` request on the current thread to center the profile message
/// box.
///
/// # Safety
///
/// Windows must call this function according to the `WH_CBT` hook contract. The callback catches
/// panics before they unwind across the FFI boundary and calls the next hook on every code path.
unsafe extern "system" fn centered_message_box_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if code != HCBT_ACTIVATE as i32 {
            return;
        }
        let request = consume_centered_message_box_request();
        if let Some(request) = request {
            // SAFETY: For `HCBT_ACTIVATE` , `wparam` contains the HWND of the window being
            // activated. The request has already been consumed by value, so no Rust references are
            // held across a nested message loop.
            unsafe {
                center_window_in_work_area(HWND(wparam.0 as *mut c_void), request.work_area);
            }
        }
    }));

    // SAFETY: The Win32 hook contract requires passing the original arguments to the next hook,
    // whether or not this hook handled the message.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Consumes the exact single value of the centered message box request on the current thread.
///
/// The hook callback and the testable RAII lifecycle use the same thread local transition, and if
/// re-entered with already built state, the window move is abandoned and `None` is returned.
fn consume_centered_message_box_request() -> Option<CenteredMessageBoxRequest> {
    CENTERED_MESSAGE_BOX_REQUEST.with(|state| {
        state
            .try_borrow_mut()
            .ok()
            .and_then(|mut state| state.consume())
    })
}

/// Centers the window to the center of the specified monitor work area.
///
/// If the placement requires a Win32 query or move fails, the window retains its original default
/// position. Only once after a DPI change, the window is adjusted, and window size or Z order are
/// not changed.
///
/// # Safety
///
/// `dialog` must be a valid top-level window throughout the call. The function does not own or
/// destroy the window handle and does not report failures to the caller.
unsafe fn center_window(dialog: HWND, anchor: DialogMonitorAnchor) {
    let Some(work_area) = dialog_work_area(anchor) else {
        return;
    };
    center_window_in_work_area(dialog, work_area);
}

/// Centers the interpreted work area to the center of the work area, correcting for DPI changes
/// that may have altered the size.
///
/// # Safety
///
/// `dialog` must be a valid top-level window when called. If querying or moving the window fails,
/// the current position is preserved and the failure is not reported to the caller.
unsafe fn center_window_in_work_area(dialog: HWND, work_area: DialogWorkArea) {
    let Some(initial_size) = live_window_size(dialog) else {
        return;
    };

    move_window_to_center(dialog, work_area, initial_size);

    if let Some(current_size) = live_window_size(dialog) {
        if current_size != initial_size {
            move_window_to_center(dialog, work_area, current_size);
        }
    }
}

/// Reads the center of the actual monitor work area safely according to the criteria.
///
/// If the criteria is no longer valid, the cursor monitor is used, and if the monitor information
/// cannot be read, `None` is returned to allow the caller to maintain the original window position.
unsafe fn dialog_work_area(anchor: DialogMonitorAnchor) -> Option<DialogWorkArea> {
    let monitor = match anchor {
        DialogMonitorAnchor::Cursor => cursor_monitor(),
        DialogMonitorAnchor::Owner(owner) => {
            if live_window_size(owner).is_some() {
                let monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
                if monitor != Default::default() {
                    monitor
                } else {
                    cursor_monitor()
                }
            } else {
                cursor_monitor()
            }
        }
    };
    if monitor == Default::default() {
        return None;
    }

    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return None;
    }
    Some(DialogWorkArea::new(
        info.rcWork.left,
        info.rcWork.top,
        info.rcWork.right,
        info.rcWork.bottom,
    ))
}

/// Returns the actual destination monitor's work area where the current window is located.
///
/// When DPI suggestion RECT is applied, the target is the monitor of the window itself, rather than
/// the cursor or owner, as determined by the applied RECT. Failure to retrieve the information
/// safely returns `None` .
unsafe fn dialog_window_work_area(dialog: HWND) -> Option<DialogWorkArea> {
    let monitor = MonitorFromWindow(dialog, MONITOR_DEFAULTTONEAREST);
    if monitor == Default::default() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return None;
    }
    Some(DialogWorkArea::new(
        info.rcWork.left,
        info.rcWork.top,
        info.rcWork.right,
        info.rcWork.bottom,
    ))
}

/// Finds the nearest monitor to the current cursor position and, if retrieval fails, uses the
/// default monitor.
unsafe fn cursor_monitor() -> windows::Win32::Graphics::Gdi::HMONITOR {
    let mut point = POINT::default();
    if GetCursorPos(&mut point).is_ok() {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        if monitor != Default::default() {
            return monitor;
        }
    }
    MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
}

/// Reads the current outer size of the window to verify if it can be used for layout.
///
/// If an invalid handle, retrieval failure, or a size less than or equal to zero is encountered,
/// the value is converted to `None` to ensure safe handling based on the cursor criteria.
unsafe fn live_window_size(window: HWND) -> Option<DialogWindowSize> {
    if window == HWND::default() || !IsWindow(Some(window)).as_bool() {
        return None;
    }

    let mut rect = RECT::default();
    GetWindowRect(window, &mut rect).ok()?;
    let width = i64::from(rect.right) - i64::from(rect.left);
    let height = i64::from(rect.bottom) - i64::from(rect.top);
    if width <= 0 || height <= 0 {
        return None;
    }
    Some(DialogWindowSize::new(
        width.min(i64::from(i32::MAX)) as i32,
        height.min(i64::from(i32::MAX)) as i32,
    ))
}

/// Determines the monitor work area that the profile message box should use before calling.
///
/// Only valid owner windows with a visible size select their owner monitor, while failures such as
/// hidden windows, zero handles, invalid windows, or retrieval failures are handled by using the
/// cursor monitor policy. A failure in the final monitor information returns `None` .
unsafe fn profile_message_work_area(owner: HWND) -> Option<DialogWorkArea> {
    let owner_size = if owner != HWND::default() && IsWindowVisible(owner).as_bool() {
        live_window_size(owner)
    } else {
        None
    };
    dialog_work_area(add_profile_dialog_monitor_anchor(owner, owner_size))
}

/// Preserves the current outer size while moving the window's top-left corner to the center of the
/// work area.
///
/// Ignores `SetWindowPos` failures, preventing window creation or profile operations from being
/// interrupted.
unsafe fn move_window_to_center(
    dialog: HWND,
    work_area: DialogWorkArea,
    window_size: DialogWindowSize,
) {
    let origin = centered_dialog_origin(work_area, window_size);
    let _ = SetWindowPos(
        dialog,
        None,
        origin.x,
        origin.y,
        0,
        0,
        SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
    );
}

pub(super) fn show_profile_manager(
    profiles: &[UsageProfileView],
    mutation_pending: bool,
    language: Language,
) -> io::Result<Option<ProfileDialogAction>> {
    unsafe {
        show_profile_manager_owned(HWND::default(), profiles, mutation_pending, language, None)
    }
}

pub(super) unsafe fn show_profile_manager_owned(
    owner: HWND,
    profiles: &[UsageProfileView],
    mutation_pending: bool,
    language: Language,
    mut refresh: Option<&mut dyn FnMut() -> (Vec<UsageProfileView>, bool)>,
) -> io::Result<Option<ProfileDialogAction>> {
    let module = GetModuleHandleW(None).map_err(win_error)?;
    let instance = HINSTANCE(module.0);
    register_dialog_class(instance)?;
    let dialog_theme = current_dialog_theme();

    let mut state = Box::new(DialogState {
        controller: ProfileDialogController::new(profiles, mutation_pending),
        interaction: ProfileManagerDialogState::new(),
        language,
        list: HWND::default(),
        name_label: HWND::default(),
        edit: HWND::default(),
        add_tooltip: HWND::default(),
        add_tooltip_text: Vec::new(),
        resources: DialogVisualResources::new(96, dialog_theme),
    });
    let state_pointer = (&mut *state as *mut DialogState).cast::<c_void>();
    let title = wide(localized_text(
        LocalizationKey::MenuManageUsageProfiles,
        language,
    ));
    let parent = (owner != HWND::default()).then_some(owner);
    let anchor = profile_manager_dialog_monitor_anchor();
    let work_area = dialog_work_area(anchor);
    let (initial_x, initial_y) = work_area
        .map(|area| (area.left, area.top))
        .unwrap_or((CW_USEDEFAULT, CW_USEDEFAULT));
    let dialog = CreateWindowExW(
        dialog_root_ex_style(language),
        DIALOG_CLASS,
        PCWSTR(title.as_ptr()),
        dialog_window_style(),
        initial_x,
        initial_y,
        1,
        1,
        parent,
        None,
        Some(instance),
        Some(state_pointer.cast_const()),
    )
    .map_err(win_error)?;
    let mut window_guard = ModalWindowGuard::new(dialog, owner);

    setup_controls(dialog, instance, profiles, &mut state)?;
    rebuild_dialog_visuals(dialog, std::ptr::addr_of_mut!(state.resources));
    let requested_width =
        requested_client_width_for_work_area(work_area, state.resources.dpi, language);
    relayout_manager_dialog(dialog, &mut *state, requested_width, work_area)?;
    if let Some(work_area) = work_area {
        center_window_in_work_area(dialog, work_area);
    } else {
        center_window(dialog, anchor);
    }

    window_guard.disable_owner();
    let _ = ShowWindow(dialog, SW_SHOW);
    let _ = SetForegroundWindow(dialog);
    let _ = SetFocus(Some(state.edit));

    if refresh.is_some()
        && SetTimer(
            Some(dialog),
            PROFILE_REFRESH_TIMER_ID,
            PROFILE_REFRESH_INTERVAL_MS,
            None,
        ) == 0
    {
        return Err(io::Error::last_os_error());
    }
    let loop_result = run_modal_message_loop(dialog, |message| {
        if message.hwnd == dialog
            && message.message == WM_TIMER
            && message.wParam.0 == PROFILE_REFRESH_TIMER_ID
        {
            if let Some(refresh) = refresh.as_mut() {
                let (profiles, mutation_pending) = refresh();
                refresh_profile_manager(dialog, &mut state, &profiles, mutation_pending);
            }
            true
        } else {
            false
        }
    });
    if refresh.is_some() {
        let _ = KillTimer(Some(dialog), PROFILE_REFRESH_TIMER_ID);
    }
    loop_result?;
    Ok(state.interaction.take_result())
}

/// Uses the active profile manager as the owner to display the profile name input prompt.
///
/// If `can_add` is false, the window is not created and `None` is returned. The caller must provide
/// a valid manager HWND, and the return operation should only validate the UI intent, not perform
/// file, settings, or login I/O.
pub(super) unsafe fn show_add_profile_prompt_owned(
    owner: HWND,
    can_add: bool,
    language: Language,
) -> io::Result<Option<ProfileDialogAction>> {
    if !can_add {
        return Ok(None);
    }
    if owner == HWND::default() || !IsWindow(Some(owner)).as_bool() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "add-profile prompt requires a live owner",
        ));
    }

    let module = GetModuleHandleW(None).map_err(win_error)?;
    let instance = HINSTANCE(module.0);
    register_add_dialog_class(instance)?;
    let dialog_theme = current_dialog_theme();

    let mut state = Box::new(AddDialogState {
        name_label: HWND::default(),
        edit: HWND::default(),
        language,
        result: None,
        interaction: AddProfilePromptState::new(),
        resources: DialogVisualResources::new(96, dialog_theme),
    });
    let state_pointer = (&mut *state as *mut AddDialogState).cast::<c_void>();
    let title = wide(localized_text(
        LocalizationKey::MenuAddUsageProfile,
        language,
    ));
    let anchor = add_profile_dialog_monitor_anchor(owner, live_window_size(owner));
    let work_area = dialog_work_area(anchor);
    let (initial_x, initial_y) = work_area
        .map(|area| (area.left, area.top))
        .unwrap_or((CW_USEDEFAULT, CW_USEDEFAULT));
    let dialog = CreateWindowExW(
        dialog_root_ex_style(language),
        ADD_DIALOG_CLASS,
        PCWSTR(title.as_ptr()),
        dialog_window_style(),
        initial_x,
        initial_y,
        1,
        1,
        Some(owner),
        None,
        Some(instance),
        Some(state_pointer.cast_const()),
    )
    .map_err(win_error)?;
    let mut window_guard = ModalWindowGuard::new(dialog, owner);

    setup_add_dialog_controls(dialog, instance, &mut state)?;
    rebuild_dialog_visuals(dialog, std::ptr::addr_of_mut!(state.resources));
    let requested_width =
        requested_client_width_for_work_area(work_area, state.resources.dpi, language);
    relayout_add_dialog(dialog, &mut *state, requested_width, work_area)?;
    if let Some(work_area) = work_area {
        center_window_in_work_area(dialog, work_area);
    } else {
        center_window(dialog, anchor);
    }

    window_guard.disable_owner();
    let _ = ShowWindow(dialog, SW_SHOW);
    let _ = SetForegroundWindow(dialog);
    let _ = SetFocus(Some(state.edit));

    run_modal_message_loop(dialog, |_| false)?;
    Ok(state.result.take())
}

/// Runs the message loop, including standard modal keyboard conversion, while the designated window
/// is alive.
///
/// If a thread termination message is consumed, the outer message loop is re-posted to ensure that
/// the same exit code can be received by the outer loop. Window and owner lifetime are handled by
/// the `ModalWindowGuard` held by the caller.
unsafe fn run_modal_message_loop<F>(dialog: HWND, mut intercept: F) -> io::Result<()>
where
    F: FnMut(&MSG) -> bool,
{
    let mut quit_code = None;
    while IsWindow(Some(dialog)).as_bool() {
        let mut message = MSG::default();
        let status = GetMessageW(&mut message, None, 0, 0);
        if status.0 == -1 {
            return Err(io::Error::last_os_error());
        }
        if status.0 == 0 {
            quit_code = Some(message.wParam.0 as i32);
            break;
        }
        if intercept(&message) {
            continue;
        }
        if !IsDialogMessageW(dialog, &message).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    if let Some(code) = quit_code {
        PostQuitMessage(code);
    }
    Ok(())
}

pub(super) fn confirm_profile_login(language: Language) -> io::Result<bool> {
    unsafe {
        confirm_profile_login_owned(
            HWND::default(),
            localized_text(LocalizationKey::UsageProfileDisplayed, language),
            language,
        )
    }
}

pub(super) fn confirm_profile_delete(label: &str, language: Language) -> io::Result<bool> {
    unsafe { confirm_profile_delete_owned(HWND::default(), label, language) }
}

unsafe fn register_dialog_class(instance: HINSTANCE) -> io::Result<()> {
    let cursor = LoadCursorW(None, IDC_ARROW).map_err(win_error)?;
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(dialog_proc),
        hInstance: instance,
        hCursor: cursor,
        lpszClassName: DIALOG_CLASS,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Registers the Win32 class for the add dialog once in the current module.
///
/// Handles the case where the same class is already registered normally, and returns any
/// registration failure as an operating system error.
unsafe fn register_add_dialog_class(instance: HINSTANCE) -> io::Result<()> {
    let cursor = LoadCursorW(None, IDC_ARROW).map_err(win_error)?;
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(add_dialog_proc),
        hInstance: instance,
        hCursor: cursor,
        lpszClassName: ADD_DIALOG_CLASS,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

unsafe fn setup_controls(
    dialog: HWND,
    instance: HINSTANCE,
    profiles: &[UsageProfileView],
    state: &mut DialogState,
) -> io::Result<()> {
    let child_ex_style = dialog_child_text_ex_style(state.language);
    state.list = create_control(
        dialog,
        instance,
        w!("LISTBOX"),
        "",
        PROFILE_LIST_ID,
        0,
        0,
        1,
        1,
        WS_CHILD
            | WS_VISIBLE
            | WS_BORDER
            | WS_VSCROLL
            | WS_TABSTOP
            | WINDOW_STYLE(
                (LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
            ),
        child_ex_style,
    )?;
    let row_height = state.resources.profile_row_height();
    if SendMessageW(
        state.list,
        LB_SETITEMHEIGHT,
        Some(WPARAM(0)),
        Some(LPARAM(row_height as isize)),
    )
    .0 < 0
    {
        return Err(io::Error::other(
            "profile list row height could not be applied",
        ));
    }

    let name_label = localized_text(LocalizationKey::UsageProfileName, state.language);
    state.name_label = create_control(
        dialog,
        instance,
        w!("STATIC"),
        name_label,
        0,
        0,
        0,
        1,
        1,
        WS_CHILD | WS_VISIBLE,
        child_ex_style,
    )?;
    state.edit = create_control(
        dialog,
        instance,
        w!("EDIT"),
        "",
        PROFILE_NAME_ID,
        0,
        0,
        1,
        1,
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP,
        child_ex_style,
    )?;
    let _ = SendMessageW(
        state.edit,
        EM_SETLIMITTEXT,
        Some(WPARAM(PROFILE_LABEL_MAX_UTF16_UNITS)),
        None,
    );

    let labels = profile_dialog_button_labels(state.language);
    for control in PROFILE_MANAGER_CONTROLS {
        let (text, description) = match control {
            ProfileManagerControl::AddBelowList => ("+", Some(labels[4])),
            ProfileManagerControl::Rename => (labels[0], None),
            ProfileManagerControl::Login => (labels[1], None),
            ProfileManagerControl::Logout => (labels[2], None),
            ProfileManagerControl::Delete => (labels[3], None),
        };
        let control_window = create_control(
            dialog,
            instance,
            w!("BUTTON"),
            text,
            manager_control_id(control),
            0,
            0,
            1,
            1,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            child_ex_style,
        )?;
        if let Some(description) = description {
            create_add_control_tooltip(dialog, instance, control_window, description, state)?;
        }
    }

    for profile in profiles {
        let line = profile_manager_accessible_row_text(profile, state.language);
        let line = wide(&line);
        let result = SendMessageW(
            state.list,
            LB_ADDSTRING,
            None,
            Some(LPARAM(line.as_ptr() as isize)),
        );
        if result.0 < 0 {
            return Err(io::Error::other("profile list item could not be displayed"));
        }
    }
    if let Some(index) = profiles
        .iter()
        .position(|profile| profile.selected)
        .or_else(|| (!profiles.is_empty()).then_some(0))
    {
        let _ = SendMessageW(state.list, LB_SETCURSEL, Some(WPARAM(index)), None);
    }
    update_controls(dialog, state);
    Ok(())
}

/// Connects the manager control ID to the existing Win32 command IDs.
///
/// The location and size are not returned, and only the `profile_manager_layout` result is used for
/// all inputs.
fn manager_control_id(control: ProfileManagerControl) -> i32 {
    match control {
        ProfileManagerControl::AddBelowList => OPEN_ADD_ID,
        ProfileManagerControl::Rename => RENAME_ID,
        ProfileManagerControl::Login => LOGIN_ID,
        ProfileManagerControl::Logout => LOGOUT_ID,
        ProfileManagerControl::Delete => DELETE_ID,
    }
}

/// Attach a localized explanatory tooltip to the `+` control below the list.
///
/// The tooltip control is owned by the manager window, so it is cleaned up along with the manager.
/// The text is stored in the `DialogState` to prevent it from being moved during `TTM_ADDTOOLW`
/// referencing the current HWND and to ensure automatic subclassing flags are maintained. If
/// registration fails, the immediately destroyed tooltip and the caller's modal guard cleans up the
/// remaining creation state.
unsafe fn create_add_control_tooltip(
    dialog: HWND,
    instance: HINSTANCE,
    control: HWND,
    description: &str,
    state: &mut DialogState,
) -> io::Result<()> {
    let tooltip = CreateWindowExW(
        WS_EX_TOOLWINDOW,
        TOOLTIPS_CLASSW,
        PCWSTR::null(),
        WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        Some(dialog),
        None,
        Some(instance),
        None,
    )
    .map_err(win_error)?;
    state.add_tooltip = tooltip;
    state.add_tooltip_text = wide(description);
    let tool = TTTOOLINFOW {
        cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
        uFlags: add_control_tooltip_flags(state.language),
        hwnd: dialog,
        uId: control.0 as usize,
        hinst: instance,
        lpszText: PWSTR(state.add_tooltip_text.as_mut_ptr()),
        ..Default::default()
    };
    let added = SendMessageW(
        tooltip,
        TTM_ADDTOOLW,
        Some(WPARAM(0)),
        Some(LPARAM((&tool as *const TTTOOLINFOW) as isize)),
    );
    if added.0 == 0 {
        let _ = DestroyWindow(tooltip);
        state.add_tooltip = HWND::default();
        state.add_tooltip_text.clear();
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Selects the direction and connection flags for the additional control tooltip.
///
/// For Arabic, `TTF_RTLREADING` is added to the Windows tooltip to make it read from right to left,
/// while other languages maintain the existing HWND identifier and automatic subclassing flags.
fn add_control_tooltip_flags(language: Language) -> windows::Win32::UI::Controls::TOOLTIP_FLAGS {
    let flags = TTF_IDISHWND | TTF_SUBCLASS;
    if language == Language::Arabic {
        flags | TTF_RTLREADING
    } else {
        flags
    }
}

/// Creates the name field and explicit add/cancel buttons for the additional input dialog.
///
/// If some control creation fails, an error is returned, and the caller's modal guard cleans up any
/// already created children and the window.
unsafe fn setup_add_dialog_controls(
    dialog: HWND,
    instance: HINSTANCE,
    state: &mut AddDialogState,
) -> io::Result<()> {
    let child_ex_style = dialog_child_text_ex_style(state.language);
    state.name_label = create_control(
        dialog,
        instance,
        w!("STATIC"),
        localized_text(LocalizationKey::UsageProfileName, state.language),
        0,
        0,
        0,
        1,
        1,
        WS_CHILD | WS_VISIBLE,
        child_ex_style,
    )?;
    state.edit = create_control(
        dialog,
        instance,
        w!("EDIT"),
        "",
        ADD_PROFILE_NAME_ID,
        0,
        0,
        1,
        1,
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP,
        child_ex_style,
    )?;
    let _ = SendMessageW(
        state.edit,
        EM_SETLIMITTEXT,
        Some(WPARAM(PROFILE_LABEL_MAX_UTF16_UNITS)),
        None,
    );

    let labels = profile_dialog_button_labels(state.language);
    for (id, text, extra_style) in [
        (IDOK.0, labels[4], WINDOW_STYLE(BS_DEFPUSHBUTTON as u32)),
        (IDCANCEL.0, labels[5], WINDOW_STYLE(0)),
    ] {
        let _ = create_control(
            dialog,
            instance,
            w!("BUTTON"),
            text,
            id,
            0,
            0,
            1,
            1,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | extra_style,
            child_ex_style,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn create_control(
    parent: HWND,
    instance: HINSTANCE,
    class: PCWSTR,
    text: &str,
    id: i32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
) -> io::Result<HWND> {
    let text = wide(text);
    CreateWindowExW(
        ex_style,
        class,
        PCWSTR(text.as_ptr()),
        style,
        x,
        y,
        width,
        height,
        Some(parent),
        (id != 0).then_some(HMENU(id as usize as *mut c_void)),
        Some(instance),
        None,
    )
    .map_err(win_error)
}

unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        // SAFETY: WM_NCCREATE guarantees the CREATESTRUCTW pointer supplied by CreateWindowExW.
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
    if message == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    if state.is_null() {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    match message {
        WM_DPICHANGED => {
            if lparam.0 != 0 {
                let suggested = *(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            let requested_dpi = ((wparam.0 >> 16) & 0xffff) as u32;
            rebuild_dialog_visuals_for_dpi(
                hwnd,
                std::ptr::addr_of_mut!((*state).resources),
                requested_dpi,
            );
            let committed_dpi = (*state).resources.dpi;
            let work_area = dialog_window_work_area(hwnd);
            let requested_width =
                requested_client_width_for_work_area(work_area, committed_dpi, (*state).language);
            let _ = relayout_manager_dialog(hwnd, state, requested_width, work_area);
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            rebuild_dialog_visuals(hwnd, std::ptr::addr_of_mut!((*state).resources));
            let committed_dpi = (*state).resources.dpi;
            let work_area = dialog_window_work_area(hwnd);
            let requested_width =
                requested_client_width_for_work_area(work_area, committed_dpi, (*state).language);
            let _ = relayout_manager_dialog(hwnd, state, requested_width, work_area);
            LRESULT(0)
        }
        WM_ERASEBKGND => {
            if erase_dialog_background(hwnd, &(*state).resources, wparam) {
                LRESULT(1)
            } else {
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
        WM_DRAWITEM => handle_profile_row_draw(state, lparam),
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            dialog_control_color(&(*state).resources, message, wparam)
        }
        WM_NOTIFY => {
            let (label, font, palette, rtl) = {
                let state = &*state;
                (
                    profile_dialog_button_labels(state.language)[1],
                    state.resources.body_font,
                    state.resources.palette,
                    state.language == Language::Arabic,
                )
            };
            draw_primary_button_notification(lparam, LOGIN_ID, label, font, palette, rtl)
        }
        WM_COMMAND => {
            if manager_accepts_commands(hwnd, state) {
                // SAFETY: Only a raw pointer is passed. No reference is held across the nested
                // message loop.
                handle_command(hwnd, state, wparam);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if manager_accepts_commands(hwnd, state) {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

/// This function connects the item identity from `WM_DRAWITEM` to the model and handles owner-draw
/// rows.
///
/// # Safety
///
/// `state` must point to the live `DialogState` for the current manager HWND, and `lparam` must
/// identify the `DRAWITEMSTRUCT` supplied by Windows. The code copies the profile, strings,
/// palette, font, and DPI before ending the state borrow, so the synchronous GDI calls cannot
/// reenter while the dialog state is borrowed.
unsafe fn handle_profile_row_draw(state: *mut DialogState, lparam: LPARAM) -> LRESULT {
    if lparam.0 == 0 {
        return LRESULT(0);
    }
    let item = *(lparam.0 as *const DRAWITEMSTRUCT);
    if item.CtlType != ODT_LISTBOX
        || item.CtlID != PROFILE_LIST_ID as u32
        || item.itemID == u32::MAX
    {
        return LRESULT(0);
    }

    let Some((profile, copy, accessible_text, visuals, rtl, list)) = (|| {
        let state = &*state;
        let profile = state.controller.profile_at(item.itemID as usize)?.clone();
        let copy = profile_manager_row_text(&profile, state.language);
        let accessible_text = profile_manager_accessible_row_text(&profile, state.language);
        Some((
            profile,
            copy,
            accessible_text,
            state.resources.profile_row_snapshot(),
            state.language == Language::Arabic,
            state.list,
        ))
    })() else {
        return LRESULT(0);
    };
    if item.hwndItem != list {
        return LRESULT(0);
    }

    if draw_profile_row(&item, &profile, &copy, &accessible_text, visuals, rtl).is_ok() {
        LRESULT(1)
    } else {
        LRESULT(0)
    }
}

/// This function verifies that the current window handle accepts commands and that all nested state
/// calls allow user commands.
///
/// If a child modal or message box disables the owner or a new input transition is in progress,
/// commands are rejected. The `state` must be the live manager state read from `GWLP_USERDATA` .
/// The temporary shared reference is discarded before returning, preventing overlap with subsequent
/// message loops.
unsafe fn manager_accepts_commands(hwnd: HWND, state: *mut DialogState) -> bool {
    IsWindowEnabled(hwnd).as_bool() && (*state).interaction.accepts_manager_commands()
}

/// This function executes an add dialog accepts commands with a single child transition and manages
/// the result for the manager.
///
/// The `state` must be the live modal state pointed to by `GWLP_USERDATA` . References created
/// within the function are immediately dropped, so they do not overlap with subsequent warning
/// message box nested message loops.
unsafe fn add_dialog_accepts_commands(hwnd: HWND, state: *mut AddDialogState) -> bool {
    IsWindowEnabled(hwnd).as_bool() && (*state).interaction.accepts_commands()
}

unsafe extern "system" fn add_dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        // SAFETY: WM_NCCREATE guarantees the CREATESTRUCTW pointer supplied by CreateWindowExW.
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AddDialogState;
    if message == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    if state.is_null() {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    match message {
        WM_DPICHANGED => {
            if lparam.0 != 0 {
                let suggested = *(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            let requested_dpi = ((wparam.0 >> 16) & 0xffff) as u32;
            rebuild_dialog_visuals_for_dpi(
                hwnd,
                std::ptr::addr_of_mut!((*state).resources),
                requested_dpi,
            );
            let committed_dpi = (*state).resources.dpi;
            let work_area = dialog_window_work_area(hwnd);
            let requested_width =
                requested_client_width_for_work_area(work_area, committed_dpi, (*state).language);
            let _ = relayout_add_dialog(hwnd, state, requested_width, work_area);
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            rebuild_dialog_visuals(hwnd, std::ptr::addr_of_mut!((*state).resources));
            let committed_dpi = (*state).resources.dpi;
            let work_area = dialog_window_work_area(hwnd);
            let requested_width =
                requested_client_width_for_work_area(work_area, committed_dpi, (*state).language);
            let _ = relayout_add_dialog(hwnd, state, requested_width, work_area);
            LRESULT(0)
        }
        WM_ERASEBKGND => {
            if erase_dialog_background(hwnd, &(*state).resources, wparam) {
                LRESULT(1)
            } else {
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            dialog_control_color(&(*state).resources, message, wparam)
        }
        WM_NOTIFY => {
            let (label, font, palette, rtl) = {
                let state = &*state;
                (
                    profile_dialog_button_labels(state.language)[4],
                    state.resources.body_font,
                    state.resources.palette,
                    state.language == Language::Arabic,
                )
            };
            draw_primary_button_notification(lparam, IDOK.0, label, font, palette, rtl)
        }
        WM_COMMAND => {
            if add_dialog_accepts_commands(hwnd, state) {
                // SAFETY: Only a raw pointer is passed. No Rust reference is held across the nested
                // warning dialog.
                handle_add_dialog_command(hwnd, state, wparam);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if add_dialog_accepts_commands(hwnd, state) {
                // SAFETY: The modal call's Box keeps the state pointer valid until WM_NCDESTROY.
                cancel_add_dialog(hwnd, state);
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

/// This function processes manager commands without retaining Rust references across nested modal
/// calls.
///
/// `state` points to the modal manager call's `Box<DialogState>` . Call only on the same UI thread
/// and before `GWLP_USERDATA` is cleared. Copy the needed values before nested calls and create
/// fresh references afterward so no `&mut DialogState` that could be aliased remains live during
/// reentry.
unsafe fn handle_command(hwnd: HWND, state: *mut DialogState, wparam: WPARAM) {
    let control_id = (wparam.0 & 0xffff) as i32;
    let notification = ((wparam.0 >> 16) & 0xffff) as u32;
    let keyboard_command = if control_id == IDCANCEL.0 {
        Some(ProfileDialogKeyboardCommand::Cancel)
    } else if control_id == IDOK.0 {
        Some(ProfileDialogKeyboardCommand::Accept)
    } else {
        None
    };
    if let Some(command) = keyboard_command {
        if profile_dialog_keyboard_result(command)
            == ProfileDialogKeyboardResult::CloseWithoutAction
        {
            let _ = DestroyWindow(hwnd);
        }
        return;
    }
    if control_id == PROFILE_LIST_ID && notification == LBN_SELCHANGE {
        let list = (*state).list;
        let selected = SendMessageW(list, LB_GETCURSEL, None, None).0;
        if selected >= 0 {
            let state = &mut *state;
            if state.controller.select(selected as usize) {
                update_controls(hwnd, state);
            }
        }
        return;
    }

    let action = match control_id {
        OPEN_ADD_ID => {
            open_add_profile_prompt(hwnd, state);
            return;
        }
        RENAME_ID => submit_rename_label(hwnd, state),
        LOGIN_ID => Ok((*state)
            .controller
            .confirmed_command(ProfileDialogCommand::Login, true)),
        LOGOUT_ID => Ok((*state)
            .controller
            .confirmed_command(ProfileDialogCommand::Logout, true)),
        DELETE_ID => submit_delete(hwnd, state),
        _ => return,
    };

    match action {
        Ok(Some(action)) => {
            if (*state).interaction.close_with_action(action) {
                let _ = DestroyWindow(hwnd);
            }
        }
        Ok(None) => {}
        Err(_) => {
            let language = (*state).language;
            show_safe_error(hwnd, language);
        }
    }
}

/// This function executes an add profile prompt with a single child transition and manages the
/// result for the manager.
///
/// The state is first transitioned to `AddPromptActive` , all Rust references are discarded, and
/// the message loop enters. Errors and cancellations return to the active manager, and the add
/// result is only applied to the manager's close.
unsafe fn open_add_profile_prompt(hwnd: HWND, state: *mut DialogState) {
    let (can_add, language) = {
        let state = &mut *state;
        let can_add = state.controller.can_add();
        if !state.interaction.begin_add_prompt(can_add) {
            return;
        }
        (can_add, state.language)
    };

    let prompt_result = show_add_profile_prompt_owned(hwnd, can_add, language);
    match prompt_result {
        Ok(result) => {
            let (accepted, close_manager) = {
                let state = &mut *state;
                let accepted = state.interaction.finish_add_prompt(result);
                let close_manager = !state.interaction.accepts_manager_commands();
                (accepted, close_manager)
            };
            if !accepted {
                show_safe_error(hwnd, language);
            } else if close_manager {
                let _ = DestroyWindow(hwnd);
            }
        }
        Err(_) => {
            let _ = (*state).interaction.finish_add_prompt(None);
            show_safe_error(hwnd, language);
        }
    }
}

/// This function validates rename label input without retaining manager state references.
///
/// The `state` pointer must point to a live state pointer of the modal call, and the edit and
/// language values are copied and validated before the validation result is converted to the owner
/// value.
unsafe fn submit_rename_label(
    hwnd: HWND,
    state: *mut DialogState,
) -> Result<Option<ProfileDialogAction>, io::Error> {
    let (edit, language) = {
        let state = &*state;
        (state.edit, state.language)
    };
    let value = read_profile_label(edit)?;
    let action = (*state).controller.submit_rename(&value);
    let mut presenter = CenteredProfileMessagePresenter(language);
    handle_manager_rename_result_with_presenter(action, hwnd, language, &mut presenter)
}

/// This function returns the manager rename result or propagates validation failure to the profile
/// warning path.
///
/// The `action` is a profile validation result already processed by the public profile validation,
/// and only I/O errors are propagated to the presenter.
fn handle_manager_rename_result_with_presenter<P: ProfileMessagePresenter>(
    action: Result<Option<ProfileDialogAction>, ProfileValidationError>,
    owner: HWND,
    language: Language,
    presenter: &mut P,
) -> Result<Option<ProfileDialogAction>, io::Error> {
    match action {
        Ok(action) => Ok(action),
        Err(_) => {
            presenter.present(
                ProfileMessageRoute::ValidationWarning,
                owner,
                localized_text(LocalizationKey::UsageProfileInvalidLabel, language),
                localized_text(LocalizationKey::WindowTitle, language),
                MB_OK | MB_ICONWARNING,
            )?;
            Ok(None)
        }
    }
}

/// This function does not retain manager state references and applies the confirmation result to
/// the current selection.
///
/// The `state` pointer must point to a live state pointer of the modal call. Before confirmation,
/// only the name and language are copied, and the reference is discarded after the nested message
/// loop is closed, so a new reference is created to re-check command availability.
unsafe fn submit_delete(
    hwnd: HWND,
    state: *mut DialogState,
) -> Result<Option<ProfileDialogAction>, io::Error> {
    let (label, language) = {
        let state = &*state;
        let Some(profile) = state.controller.selected_profile() else {
            return Ok(None);
        };
        (profile.label.clone(), state.language)
    };
    let confirmed = confirm_profile_delete_owned(hwnd, &label, language)?;
    Ok((*state)
        .controller
        .confirmed_command(ProfileDialogCommand::Delete, confirmed))
}

/// This function handles the add dialog command with a single child transition and manages the
/// result for the manager.
///
/// `state` must point to the modal call's `Box<AddDialogState>` . Each handler reserves the command
/// in pure state first and copies only the HWND and language before showing a nested warning. No
/// `&mut` reference that could be aliased during reentry is held across the message loop.
unsafe fn handle_add_dialog_command(hwnd: HWND, state: *mut AddDialogState, wparam: WPARAM) {
    let control_id = (wparam.0 & 0xffff) as i32;
    match control_id {
        id if id == IDOK.0 => submit_add_dialog(hwnd, state),
        id if id == IDCANCEL.0 => cancel_add_dialog(hwnd, state),
        _ => {}
    }
}

/// This function reads the name once and validates it to confirm the result or recovers the active
/// input state after a warning.
///
/// Text handling and validation are performed in the `Handling` state, and if a warning is needed,
/// only the language and message type are copied before discarding the reference. The successful
/// result is only stored once when the transition to `Closed` is successful.
unsafe fn submit_add_dialog(hwnd: HWND, state: *mut AddDialogState) {
    let edit = {
        let state = &mut *state;
        if !state.interaction.begin_command() {
            return;
        }
        state.edit
    };
    let value = match read_profile_label(edit) {
        Ok(value) => value,
        Err(_) => {
            show_add_dialog_warning(
                hwnd,
                state,
                LocalizationKey::UsageProfileOperationFailed,
                MB_OK | MB_ICONERROR,
            );
            return;
        }
    };
    let result = add_profile_prompt_result(&value, AddProfilePromptCommand::Submit);
    let mut presenter = CenteredProfileMessagePresenter((*state).language);
    handle_add_profile_prompt_result_with_presenter(hwnd, state, result, &mut presenter);
}

/// Applies the additional name validation result either as a close or a warning state transition.
///
/// # Safety
///
/// `state` must point to a live `AddDialogState` in the processing phase and must not alias another
/// mutable reference. The result is saved and the window closed only on success. Failures are
/// displayed through the injected presenter.
unsafe fn handle_add_profile_prompt_result_with_presenter<P: ProfileMessagePresenter>(
    hwnd: HWND,
    state: *mut AddDialogState,
    result: Result<Option<ProfileDialogAction>, ProfileValidationError>,
    presenter: &mut P,
) {
    match result {
        Ok(Some(action)) => {
            let should_close = {
                let state = &mut *state;
                if state.interaction.finish_close() {
                    state.result = Some(action);
                    true
                } else {
                    false
                }
            };
            if should_close {
                let _ = DestroyWindow(hwnd);
            }
        }
        Ok(None) => {
            show_add_dialog_warning_with_presenter(
                hwnd,
                state,
                LocalizationKey::UsageProfileOperationFailed,
                MB_OK | MB_ICONERROR,
                presenter,
            );
        }
        Err(_) => {
            show_add_dialog_warning_with_presenter(
                hwnd,
                state,
                LocalizationKey::UsageProfileInvalidLabel,
                MB_OK | MB_ICONWARNING,
                presenter,
            );
        }
    }
}

/// Applies the cancellation contract to modify the add dialog without changing the operation state.
unsafe fn cancel_add_dialog(hwnd: HWND, state: *mut AddDialogState) {
    let should_close = {
        let state = &mut *state;
        if !state.interaction.begin_command() {
            return;
        }
        let Ok(result) = add_profile_prompt_result("", AddProfilePromptCommand::Cancel) else {
            return;
        };
        if state.interaction.finish_close() {
            state.result = result;
            true
        } else {
            false
        }
    };
    if should_close {
        let _ = DestroyWindow(hwnd);
    }
}

/// Transitions the add dialog state to a warning stage, displays localization messages, and then
/// re-enables it.
///
/// The `MessageBoxW` function executes nested message loops, so only copy the language before
/// calling and discard all Rust references. The `Warning` stage and HWND validation reject nested
/// submit, cancel, and close operations, and only create a new mutable reference after the return
/// to restore the `Live` state.
unsafe fn show_add_dialog_warning(
    hwnd: HWND,
    state: *mut AddDialogState,
    message_key: LocalizationKey,
    style: MESSAGEBOX_STYLE,
) {
    let mut presenter = CenteredProfileMessagePresenter((*state).language);
    show_add_dialog_warning_with_presenter(hwnd, state, message_key, style, &mut presenter);
}

/// Executes a testable boundary case of the warning state transition and message path selection
/// with the presenter.
///
/// # Safety
///
/// `state` must point to a live `AddDialogState` throughout the call and must not alias another
/// mutable reference. Short-lived references are created only before and after calling the
/// presenter. None is held across the nested message loop.
unsafe fn show_add_dialog_warning_with_presenter<P: ProfileMessagePresenter>(
    hwnd: HWND,
    state: *mut AddDialogState,
    message_key: LocalizationKey,
    style: MESSAGEBOX_STYLE,
    presenter: &mut P,
) {
    let language = {
        let state = &mut *state;
        if !state.interaction.begin_warning() {
            return;
        }
        state.language
    };
    let route = if message_key == LocalizationKey::UsageProfileInvalidLabel {
        ProfileMessageRoute::ValidationWarning
    } else {
        ProfileMessageRoute::AddPromptSafeError
    };
    let _ = presenter.present(
        route,
        hwnd,
        localized_text(message_key, language),
        localized_text(LocalizationKey::WindowTitle, language),
        style,
    );
    let _ = (*state).interaction.finish_warning();
}

/// Reads the UTF-16 display name of the limited edit control once to convert it to a Rust string.
fn read_profile_label(edit: HWND) -> io::Result<String> {
    let mut buffer = [0_u16; PROFILE_LABEL_MAX_UTF16_UNITS + 1];
    // SAFETY: The buffer includes space for the NUL terminator, and edit is a live child control of
    // the current modal dialog.
    let length = unsafe { GetWindowTextW(edit, &mut buffer) };
    let length = usize::try_from(length)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid profile label length"))?;
    String::from_utf16(&buffer[..length])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid profile label"))
}

unsafe fn update_controls(hwnd: HWND, state: &DialogState) {
    update_control_enablement(hwnd, state);
    update_selected_profile_label(state);
}

/// Reflects the latest profile and button state in the opened manager after backend work
/// completion.
///
/// When the profile row does not change, does not overwrite the name being edited. If the row does
/// change, maintains the display name of the same profile, preserves the edit content, and
/// synchronizes the edit control only when the target or name actually changes.
unsafe fn refresh_profile_manager(
    hwnd: HWND,
    state: &mut DialogState,
    profiles: &[UsageProfileView],
    mutation_pending: bool,
) {
    let previous_selection = state
        .controller
        .selected_profile()
        .map(|profile| (profile.id, profile.label.clone()));
    let profiles_changed = state.controller.refresh(profiles, mutation_pending);
    update_control_enablement(hwnd, state);
    if !profiles_changed {
        return;
    }

    let _ = SendMessageW(state.list, LB_RESETCONTENT, None, None);
    for profile in profiles {
        let line = wide(&profile_manager_accessible_row_text(
            profile,
            state.language,
        ));
        if SendMessageW(
            state.list,
            LB_ADDSTRING,
            None,
            Some(LPARAM(line.as_ptr() as isize)),
        )
        .0 < 0
        {
            break;
        }
    }
    if let Some(selected) = state.controller.selected_profile() {
        if let Some(index) = profiles
            .iter()
            .position(|profile| profile.id == selected.id)
        {
            let _ = SendMessageW(state.list, LB_SETCURSEL, Some(WPARAM(index)), None);
        }
    }
    let current_selection = state
        .controller
        .selected_profile()
        .map(|profile| (profile.id, profile.label.clone()));
    if current_selection != previous_selection {
        update_selected_profile_label(state);
    }
    let _ = InvalidateRect(Some(state.list), None, true);
}

unsafe fn update_control_enablement(hwnd: HWND, state: &DialogState) {
    for control in PROFILE_MANAGER_CONTROLS {
        set_enabled(
            hwnd,
            manager_control_id(control),
            profile_manager_control_enabled(&state.controller, control),
        );
    }
}

unsafe fn update_selected_profile_label(state: &DialogState) {
    if let Some(profile) = state.controller.selected_profile() {
        let label = wide(&profile.label);
        let _ = SetWindowTextW(state.edit, PCWSTR(label.as_ptr()));
    }
}

unsafe fn set_enabled(hwnd: HWND, id: i32, enabled: bool) {
    if let Ok(control) = GetDlgItem(Some(hwnd), id) {
        let _ = EnableWindow(control, enabled);
    }
}

pub(super) unsafe fn confirm_profile_login_owned(
    owner: HWND,
    label: &str,
    language: Language,
) -> io::Result<bool> {
    let mut presenter = CenteredProfileMessagePresenter(language);
    confirm_profile_login_with_presenter(owner, label, language, &mut presenter)
}

/// Displays the login confirmation message on the profile login path and returns existing OK/cancel
/// mappings.
fn confirm_profile_login_with_presenter<P: ProfileMessagePresenter>(
    owner: HWND,
    label: &str,
    language: Language,
    presenter: &mut P,
) -> io::Result<bool> {
    let message = profile_login_confirmation(label, language);
    let title = localized_text(LocalizationKey::UsageProfileLogin, language);
    presenter
        .present(
            ProfileMessageRoute::LoginConfirmation,
            owner,
            &message,
            title,
            MB_OKCANCEL | MB_ICONWARNING,
        )
        .map(|result| result == IDOK)
}

unsafe fn confirm_profile_delete_owned(
    owner: HWND,
    label: &str,
    language: Language,
) -> io::Result<bool> {
    let mut presenter = CenteredProfileMessagePresenter(language);
    confirm_profile_delete_with_presenter(owner, label, language, &mut presenter)
}

/// Displays the delete confirmation message on the profile delete path and returns existing Yes/No
/// mappings.
fn confirm_profile_delete_with_presenter<P: ProfileMessagePresenter>(
    owner: HWND,
    label: &str,
    language: Language,
    presenter: &mut P,
) -> io::Result<bool> {
    let message = profile_delete_confirmation(label, language);
    let title = localized_text(LocalizationKey::UsageProfileDelete, language);
    presenter
        .present(
            ProfileMessageRoute::DeleteConfirmation,
            owner,
            &message,
            title,
            MB_YESNO | MB_ICONWARNING,
        )
        .map(|result| result == IDYES)
}

unsafe fn show_safe_error(owner: HWND, language: Language) {
    let mut presenter = CenteredProfileMessagePresenter(language);
    show_safe_error_with_presenter(owner, language, &mut presenter);
}

/// Displays a safe error message with the presenter on the manager error path.
fn show_safe_error_with_presenter<P: ProfileMessagePresenter>(
    owner: HWND,
    language: Language,
    presenter: &mut P,
) {
    let _ = presenter.present(
        ProfileMessageRoute::ManagerSafeError,
        owner,
        localized_text(LocalizationKey::UsageProfileOperationFailed, language),
        localized_text(LocalizationKey::WindowTitle, language),
        MB_OK | MB_ICONERROR,
    );
}

pub(super) unsafe fn show_centered_profile_message(
    owner: HWND,
    message: &str,
    title: &str,
    style: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE,
    language: Language,
) -> io::Result<windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_RESULT> {
    let work_area = profile_message_work_area(owner);
    let message = wide(message);
    let title = wide(title);
    let parent = (owner != HWND::default()).then_some(owner);
    let centering_guard = work_area.and_then(CenteredMessageBoxHookGuard::install);
    let result = crate::windows::native::localized_message_box(
        parent,
        PCWSTR(message.as_ptr()),
        PCWSTR(title.as_ptr()),
        style,
        language,
    );
    let error = (result.0 == 0).then(io::Error::last_os_error);
    drop(centering_guard);
    if let Some(error) = error {
        Err(error)
    } else {
        Ok(result)
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn win_error(error: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(error.code().0)
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        collections::VecDeque,
        ffi::c_void,
        io,
        rc::Rc,
        thread,
        time::{Duration, Instant},
    };

    use windows::Win32::{
        Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM},
        Graphics::Gdi::{
            BACKGROUND_MODE, CLR_INVALID, DRAW_TEXT_FORMAT, DT_END_ELLIPSIS, DT_RIGHT,
            DT_RTLREADING, HBRUSH, HFONT, HGDIOBJ,
        },
        UI::Controls::{CDIS_DEFAULT, CDIS_FOCUS, TTF_IDISHWND, TTF_RTLREADING, TTF_SUBCLASS},
        UI::Input::KeyboardAndMouse::IsWindowEnabled,
        UI::WindowsAndMessaging::{
            FindWindowW, GetDlgItem, PostMessageW, IDCANCEL, IDOK, IDYES, MB_ICONERROR,
            MB_ICONWARNING, MB_OK, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, WM_CLOSE,
        },
    };

    use crate::{
        windows::{
            design::{DialogColor, DialogPalette, DialogTheme},
            ProfileUsageStatus,
        },
        Language, LocalizationKey, UsageProfileId,
    };

    use super::{
        add_control_tooltip_flags, add_profile_prompt_result, bound_dialog_outer_rect,
        composite_dialog_color, confirm_profile_delete_with_presenter,
        confirm_profile_login_with_presenter, consume_centered_message_box_request,
        dialog_child_setpos_rect, erase_dialog_background_with, fill_primary_button_rect,
        fit_manager_layout_to_client_height, handle_add_profile_prompt_result_with_presenter,
        handle_manager_rename_result_with_presenter, paint_primary_button,
        paint_profile_row_with_fallback, primary_button_paint_state, profile_row_content_padding,
        profile_row_first_line_layout, profile_row_surface_color, profile_row_visual_state,
        show_add_dialog_warning_with_presenter, show_profile_manager_owned,
        show_safe_error_with_presenter, update_dialog_visual_resources, AddDialogState,
        AddProfilePromptCommand, CenteredMessageBoxHookBackend, CenteredMessageBoxHookGuard,
        DialogFontFace, DialogResourceBackend, DialogVisualResources, DialogVisualUpdateOutcome,
        DialogWindowSize, DialogWorkArea, PrimaryButtonBrushBackend, PrimaryButtonCue,
        PrimaryButtonPaintBackend, PrimaryButtonPaintStage, ProfileDialogController,
        ProfileMessagePresenter, ProfileMessageRoute, ProfileRowFillStage, ProfileRowPaintBackend,
        ProfileRowPaintResources, ProfileRowSurfaceRole, ProfileRowTextStage, UsageProfileView,
        DELETE_ID, DIALOG_CLASS, LOGIN_ID, LOGOUT_ID, RENAME_ID,
    };

    fn mirrored_parent_physical_rect(
        rect: crate::windows::design::LogicalRect,
        width: i32,
    ) -> crate::windows::design::LogicalRect {
        crate::windows::design::LogicalRect::new(
            width - rect.right,
            rect.top,
            width - rect.left,
            rect.bottom,
        )
    }

    #[test]
    #[ignore = "requires a live Windows desktop"]
    fn russian_delete_confirmation_renders_full_profile_name_and_buttons() {
        use std::cell::Cell;
        use windows::Win32::UI::{
            Input::KeyboardAndMouse::GetActiveWindow,
            WindowsAndMessaging::{
                GetWindowRect, GetWindowTextW, KillTimer, SendMessageW, SetTimer, IDNO,
                PRF_CHILDREN, PRF_CLIENT, PRF_ERASEBKGND, PRF_NONCLIENT, WM_COMMAND, WM_PRINT,
            },
        };

        thread_local! {
            static VERIFIED: Cell<bool> = const { Cell::new(false) };
        }

        unsafe extern "system" fn capture_dialog(_: HWND, _: u32, timer: usize, _: u32) {
            let dialog = GetActiveWindow();
            if GetDlgItem(Some(dialog), IDNO.0).is_err() {
                return;
            }
            let _ = KillTimer(None, timer);
            let _ = PostMessageW(Some(dialog), WM_COMMAND, WPARAM(IDNO.0 as usize), LPARAM(0));
            let outcome = std::panic::catch_unwind(|| {
                for (id, expected) in [(IDYES, "&Да"), (IDNO, "&Нет")] {
                    let button = GetDlgItem(Some(dialog), id.0).unwrap();
                    let mut text = [0; 32];
                    let length = GetWindowTextW(button, &mut text) as usize;
                    assert_eq!(String::from_utf16_lossy(&text[..length]), expected);
                }
                let mut bounds = RECT::default();
                GetWindowRect(dialog, &mut bounds).unwrap();
                crate::windows::test_render::surface(
                    "profile-delete-Russian",
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                    |dc| {
                        SendMessageW(
                            dialog,
                            WM_PRINT,
                            Some(WPARAM(dc.0 as usize)),
                            Some(LPARAM(
                                (PRF_CLIENT | PRF_CHILDREN | PRF_ERASEBKGND | PRF_NONCLIENT)
                                    as isize,
                            )),
                        );
                    },
                );
            });
            VERIFIED.with(|verified| verified.set(outcome.is_ok()));
        }

        let name = "Длинное имя рабочего профиля отдела №123";
        // SAFETY: the timer and fake confirmation are confined to this test's UI thread.
        unsafe {
            let timer = SetTimer(None, 0, 150, Some(capture_dialog));
            assert_ne!(timer, 0);
            let confirmed =
                super::confirm_profile_delete_owned(HWND::default(), name, Language::Russian);
            let _ = KillTimer(None, timer);
            assert!(!confirmed.unwrap());
        }
        assert!(VERIFIED.with(Cell::get));
    }

    #[test]
    #[ignore = "requires a live Windows desktop"]
    fn live_manager_reenables_native_profile_buttons_after_pending_refresh() {
        let profile = UsageProfileView {
            account_email: None,
            id: UsageProfileId::Managed(1),
            label: "Work".to_string(),
            summary: "Weekly allowance · 72% remaining".into(),
            details: "5h: 84% remaining · reset at 18:30".into(),
            selected: true,
            login_required: false,
            used_percent: Some(28),
            usage_status: Some(ProfileUsageStatus::Healthy),
            managed: true,
        };
        let observer = thread::spawn(|| {
            // Does not send test commands to other CodexPeek windows that are running.
            let find_test_dialog = || {
                let dialog =
                    unsafe { FindWindowW(DIALOG_CLASS, windows::core::PCWSTR::null()) }.ok()?;
                let mut process_id = 0;
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                        dialog,
                        Some(&mut process_id),
                    );
                }
                (process_id == std::process::id()).then_some(dialog)
            };
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut saw_disabled = false;
            loop {
                if let Some(dialog) = find_test_dialog() {
                    let enabled =
                        [RENAME_ID, LOGIN_ID, LOGOUT_ID, DELETE_ID]
                            .into_iter()
                            .all(|id| {
                                unsafe { GetDlgItem(Some(dialog), id) }
                                    .map(|control| unsafe { IsWindowEnabled(control).as_bool() })
                                    .unwrap_or(false)
                            });
                    if enabled {
                        if std::env::var_os("CODEX_PEEK_RENDER_DIR").is_some() {
                            use windows::Win32::UI::WindowsAndMessaging::{
                                GetWindowRect, SendMessageW, PRF_CHILDREN, PRF_CLIENT,
                                PRF_ERASEBKGND, PRF_NONCLIENT, WM_PRINT,
                            };
                            let mut client = RECT::default();
                            unsafe {
                                GetWindowRect(dialog, &mut client).unwrap();
                            }
                            crate::windows::test_render::surface(
                                "profile-manager-native",
                                client.right - client.left,
                                client.bottom - client.top,
                                |dc| unsafe {
                                    SendMessageW(
                                        dialog,
                                        WM_PRINT,
                                        Some(WPARAM(dc.0 as usize)),
                                        Some(LPARAM(
                                            (PRF_CLIENT
                                                | PRF_CHILDREN
                                                | PRF_ERASEBKGND
                                                | PRF_NONCLIENT)
                                                as isize,
                                        )),
                                    );
                                },
                            );
                        }
                        let _ =
                            unsafe { PostMessageW(Some(dialog), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                        return saw_disabled
                            .then_some(())
                            .ok_or("profile buttons never exposed their pending disabled state");
                    }
                    saw_disabled = true;
                }
                if Instant::now() >= deadline {
                    if let Some(dialog) = find_test_dialog() {
                        let _ =
                            unsafe { PostMessageW(Some(dialog), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                    }
                    return Err("profile buttons were not re-enabled before the timeout");
                }
                thread::sleep(Duration::from_millis(25));
            }
        });

        let refreshed_profile = profile.clone();
        let mut refresh_count = 0;
        let mut refresh = || {
            refresh_count += 1;
            (vec![refreshed_profile.clone()], refresh_count < 4)
        };
        let result = unsafe {
            show_profile_manager_owned(
                HWND::default(),
                std::slice::from_ref(&profile),
                true,
                Language::English,
                Some(&mut refresh),
            )
        };

        assert_eq!(result.unwrap(), None);
        observer.join().unwrap().unwrap();
        assert!(refresh_count >= 4);
    }

    #[test]
    fn rtl_child_setpos_coordinates_produce_the_pure_layout_physical_rectangles_once() {
        let layout = crate::windows::design::profile_manager_layout(
            crate::windows::design::DialogLayoutInput::new(620, 144, true, [160, 120, 140, 100]),
        );

        for desired in [
            layout.add_control,
            layout.name_edit,
            layout.action_buttons[0],
            layout.action_buttons[1],
            layout.action_buttons[2],
            layout.action_buttons[3],
        ] {
            let setpos = dialog_child_setpos_rect(desired, layout.client.width(), true);
            assert_eq!(
                mirrored_parent_physical_rect(setpos, layout.client.width()),
                desired,
            );
        }
    }

    #[test]
    fn constrained_manager_height_reduces_only_the_list_to_whole_rows() {
        for (dpi, expected_rows) in [(144, 2), (192, 1)] {
            let layout = crate::windows::design::profile_manager_layout(
                crate::windows::design::DialogLayoutInput::new(
                    620,
                    dpi,
                    false,
                    [160, 120, 140, 100],
                ),
            );
            let row_height =
                crate::windows::design::scale_logical(crate::windows::design::ROW_HEIGHT, dpi);
            let fixed_height = layout.client.height() - layout.list.height();
            let maximum_height = fixed_height + row_height * expected_rows;

            let fitted = fit_manager_layout_to_client_height(layout, maximum_height, dpi);

            assert_eq!(fitted.client.height(), maximum_height);
            assert_eq!(fitted.list.height(), row_height * expected_rows);
            assert_eq!(fitted.add_control.height(), layout.add_control.height());
            assert_eq!(fitted.name_edit.height(), layout.name_edit.height());
            assert!(fitted
                .action_buttons
                .iter()
                .zip(layout.action_buttons)
                .all(|(actual, original)| actual.height() == original.height()));
            assert!(fitted.list.bottom <= fitted.add_control.top);
            assert!(fitted
                .action_buttons
                .iter()
                .all(|rect| rect.bottom <= fitted.client.bottom));
        }
    }

    #[test]
    fn destination_work_area_bounds_and_repositions_the_outer_window_on_both_axes() {
        let work_area = DialogWorkArea::new(-1280, 0, 0, 720);
        let suggested = RECT {
            left: -900,
            top: 300,
            right: 500,
            bottom: 1200,
        };

        assert_eq!(
            bound_dialog_outer_rect(suggested, DialogWindowSize::new(1400, 900), work_area,),
            RECT {
                left: -1280,
                top: 0,
                right: 0,
                bottom: 720,
            }
        );

        assert_eq!(
            bound_dialog_outer_rect(suggested, DialogWindowSize::new(900, 600), work_area,),
            RECT {
                left: -900,
                top: 120,
                right: 0,
                bottom: 720,
            }
        );
    }

    #[test]
    fn primary_button_default_state_has_a_distinct_default_border_cue() {
        let focused = primary_button_paint_state(CDIS_FOCUS, true).unwrap();
        let defaulted = primary_button_paint_state(CDIS_DEFAULT, true).unwrap();

        assert_eq!(focused.cue, PrimaryButtonCue::Focus);
        assert_eq!(defaulted.cue, PrimaryButtonCue::DefaultBorder);
        assert_ne!(focused.cue, defaulted.cue);
    }

    #[test]
    fn add_control_tooltip_uses_rtl_reading_only_for_arabic() {
        assert_eq!(
            add_control_tooltip_flags(Language::English),
            TTF_IDISHWND | TTF_SUBCLASS
        );
        assert_eq!(
            add_control_tooltip_flags(Language::Arabic),
            TTF_IDISHWND | TTF_SUBCLASS | TTF_RTLREADING
        );
    }

    struct RecordingPrimaryButtonBrushBackend {
        color_results: VecDeque<COLORREF>,
        set_colors: Vec<COLORREF>,
        fill_calls: usize,
        fail_fill: bool,
    }

    impl PrimaryButtonBrushBackend for RecordingPrimaryButtonBrushBackend {
        fn set_brush_color(&mut self, color: COLORREF) -> COLORREF {
            self.set_colors.push(color);
            self.color_results.pop_front().unwrap()
        }

        fn fill_rect(&mut self, _rect: &RECT) -> io::Result<()> {
            self.fill_calls += 1;
            if self.fail_fill {
                Err(io::Error::other("injected FillRect failure"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn concrete_primary_fill_rejects_brush_color_apply_failure_before_fill() {
        let mut backend = RecordingPrimaryButtonBrushBackend {
            color_results: VecDeque::from([COLORREF(CLR_INVALID)]),
            set_colors: Vec::new(),
            fill_calls: 0,
            fail_fill: false,
        };
        let rect = RECT {
            left: 0,
            top: 0,
            right: 80,
            bottom: 32,
        };

        assert!(fill_primary_button_rect(&mut backend, &rect, 0x0012_3456).is_err());
        assert_eq!(backend.set_colors, [COLORREF(0x0012_3456)]);
        assert_eq!(backend.fill_calls, 0);
    }

    #[test]
    fn concrete_primary_fill_propagates_restore_failure_and_restores_after_fill_failure() {
        let rect = RECT {
            left: 0,
            top: 0,
            right: 80,
            bottom: 32,
        };
        let previous = COLORREF(0x0065_4321);
        let requested = 0x0012_3456;
        let mut restore_failure = RecordingPrimaryButtonBrushBackend {
            color_results: VecDeque::from([previous, COLORREF(CLR_INVALID)]),
            set_colors: Vec::new(),
            fill_calls: 0,
            fail_fill: false,
        };

        assert!(fill_primary_button_rect(&mut restore_failure, &rect, requested).is_err());
        assert_eq!(restore_failure.set_colors, [COLORREF(requested), previous]);
        assert_eq!(restore_failure.fill_calls, 1);

        let mut fill_failure = RecordingPrimaryButtonBrushBackend {
            color_results: VecDeque::from([previous, COLORREF(requested)]),
            set_colors: Vec::new(),
            fill_calls: 0,
            fail_fill: true,
        };
        assert!(fill_primary_button_rect(&mut fill_failure, &rect, requested).is_err());
        assert_eq!(fill_failure.set_colors, [COLORREF(requested), previous]);
        assert_eq!(fill_failure.fill_calls, 1);
    }

    #[derive(Default)]
    struct FailingPrimaryPaintBackend {
        failure: Option<InjectedPrimaryPaintFailure>,
        acquired: usize,
        restore_attempts: usize,
        text_colors: Vec<COLORREF>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum InjectedPrimaryPaintFailure {
        DefaultBorder,
        Border,
        Surface,
        SelectFont,
        SetBackground,
        SetTextColor,
        Text,
        Focus,
        RestoreTextColor,
        RestoreBackground,
        RestoreFont,
    }

    impl PrimaryButtonPaintBackend for FailingPrimaryPaintBackend {
        fn fill_rect(
            &mut self,
            stage: PrimaryButtonPaintStage,
            _rect: &RECT,
            _color: u32,
        ) -> io::Result<()> {
            self.complete(match stage {
                PrimaryButtonPaintStage::DefaultBorder => {
                    InjectedPrimaryPaintFailure::DefaultBorder
                }
                PrimaryButtonPaintStage::Border => InjectedPrimaryPaintFailure::Border,
                PrimaryButtonPaintStage::Surface => InjectedPrimaryPaintFailure::Surface,
            })
        }

        fn select_font(&mut self, _font: HFONT) -> io::Result<HGDIOBJ> {
            self.complete(InjectedPrimaryPaintFailure::SelectFont)?;
            self.acquired += 1;
            Ok(HGDIOBJ(11_usize as _))
        }

        fn set_transparent_background(&mut self) -> io::Result<BACKGROUND_MODE> {
            self.complete(InjectedPrimaryPaintFailure::SetBackground)?;
            self.acquired += 1;
            Ok(BACKGROUND_MODE(1))
        }

        fn set_text_color(&mut self, _color: COLORREF) -> io::Result<COLORREF> {
            self.complete(InjectedPrimaryPaintFailure::SetTextColor)?;
            self.text_colors.push(_color);
            self.acquired += 1;
            Ok(COLORREF(0x0011_2233))
        }

        fn draw_text(&mut self, _text: &str, _rect: &mut RECT, _rtl: bool) -> io::Result<()> {
            self.complete(InjectedPrimaryPaintFailure::Text)
        }

        fn draw_focus(&mut self, _rect: &RECT) -> io::Result<()> {
            self.complete(InjectedPrimaryPaintFailure::Focus)
        }

        fn restore_font(&mut self, _font: HGDIOBJ) -> io::Result<()> {
            self.restore_attempts += 1;
            self.complete(InjectedPrimaryPaintFailure::RestoreFont)
        }

        fn restore_background(&mut self, _mode: BACKGROUND_MODE) -> io::Result<()> {
            self.restore_attempts += 1;
            self.complete(InjectedPrimaryPaintFailure::RestoreBackground)
        }

        fn restore_text_color(&mut self, _color: COLORREF) -> io::Result<()> {
            self.restore_attempts += 1;
            self.complete(InjectedPrimaryPaintFailure::RestoreTextColor)
        }
    }

    impl FailingPrimaryPaintBackend {
        fn complete(&self, stage: InjectedPrimaryPaintFailure) -> io::Result<()> {
            if self.failure == Some(stage) {
                Err(io::Error::other("injected primary paint failure"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn primary_button_paint_failure_at_every_required_stage_restores_and_uses_native_fallback() {
        let state = primary_button_paint_state(CDIS_DEFAULT | CDIS_FOCUS, true).unwrap();
        let rect = RECT {
            left: 0,
            top: 0,
            right: 120,
            bottom: 40,
        };
        for failure in [
            InjectedPrimaryPaintFailure::DefaultBorder,
            InjectedPrimaryPaintFailure::Border,
            InjectedPrimaryPaintFailure::Surface,
            InjectedPrimaryPaintFailure::SelectFont,
            InjectedPrimaryPaintFailure::SetBackground,
            InjectedPrimaryPaintFailure::SetTextColor,
            InjectedPrimaryPaintFailure::Text,
            InjectedPrimaryPaintFailure::Focus,
            InjectedPrimaryPaintFailure::RestoreTextColor,
            InjectedPrimaryPaintFailure::RestoreBackground,
            InjectedPrimaryPaintFailure::RestoreFont,
        ] {
            let mut backend = FailingPrimaryPaintBackend {
                failure: Some(failure),
                ..Default::default()
            };

            assert!(!paint_primary_button(
                &mut backend,
                rect,
                "Add",
                font_handle(1),
                DialogPalette::for_theme(DialogTheme::Light),
                false,
                state,
            ));
            assert_eq!(backend.restore_attempts, backend.acquired, "{failure:?}");
        }
    }

    #[test]
    fn primary_button_paint_uses_the_semantic_contrasting_text_token() {
        let palette = DialogPalette::for_theme(DialogTheme::Light);
        let state = primary_button_paint_state(Default::default(), true).unwrap();
        let mut backend = FailingPrimaryPaintBackend::default();

        assert!(paint_primary_button(
            &mut backend,
            RECT {
                left: 0,
                top: 0,
                right: 120,
                bottom: 40,
            },
            "Login",
            font_handle(1),
            palette,
            false,
            state,
        ));
        assert_eq!(
            backend.text_colors,
            [COLORREF(palette.primary_text.colorref)]
        );
    }

    #[test]
    fn profile_row_content_padding_matches_shared_outer_padding() {
        for dpi in [96, 120, 144, 168, 192] {
            assert_eq!(
                profile_row_content_padding(dpi),
                crate::windows::design::scale_logical(crate::windows::design::OUTER_PADDING, dpi,)
            );
        }
    }

    #[test]
    fn long_profile_names_reserve_a_non_overlapping_trailing_marker_region_at_every_dpi() {
        for dpi in [96, 120, 144, 168, 192] {
            let width = crate::windows::design::scale_logical(190, dpi);
            let marker_width = crate::windows::design::scale_logical(112, dpi);
            let line = crate::windows::design::LogicalRect::new(
                0,
                0,
                width,
                crate::windows::design::scale_logical(19, dpi),
            );

            for rtl in [false, true] {
                let layout = profile_row_first_line_layout(line, marker_width, dpi, rtl);
                let markers = layout
                    .markers
                    .expect("role markers must have a reserved region");
                assert_eq!(markers.width(), marker_width);
                assert!(!layout.name.intersects(markers));
                if rtl {
                    assert_eq!(markers.left, line.left);
                    assert_eq!(layout.name.right, line.right);
                } else {
                    assert_eq!(markers.right, line.right);
                    assert_eq!(layout.name.left, line.left);
                }
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum InjectedProfileRowPaintFailure {
        Apply,
        Fill,
        Text,
        Focus,
    }

    #[derive(Clone, Debug, PartialEq)]
    enum ProfileRowPaintEvent {
        SaveCheckpoint(i32),
        RestoreCheckpoint(i32),
        Apply,
        Fill(ProfileRowFillStage),
        RestoreFill,
        FallbackFill,
        DefaultFont,
        SelectFont(usize),
        SetBackground,
        SetText(COLORREF),
        Measure(String),
        Draw(ProfileRowTextStage, String, RECT, u32),
        Focus,
        RestoreText,
        RestoreBackground,
        RestoreFont,
    }

    struct RecordingProfileRowPaintBackend {
        failure: Option<InjectedProfileRowPaintFailure>,
        fail_fallback: bool,
        fail_save_checkpoint: Option<i32>,
        fail_restore_checkpoint: Option<i32>,
        next_checkpoint: i32,
        marker_width: i32,
        fallback_started: bool,
        events: Vec<ProfileRowPaintEvent>,
    }

    impl RecordingProfileRowPaintBackend {
        fn new(failure: Option<InjectedProfileRowPaintFailure>, marker_width: i32) -> Self {
            Self {
                failure,
                fail_fallback: false,
                fail_save_checkpoint: None,
                fail_restore_checkpoint: None,
                next_checkpoint: 1,
                marker_width,
                fallback_started: false,
                events: Vec::new(),
            }
        }

        fn custom_fails(&self, failure: InjectedProfileRowPaintFailure) -> bool {
            !self.fallback_started && self.failure == Some(failure)
        }
    }

    impl ProfileRowPaintBackend for RecordingProfileRowPaintBackend {
        fn save_dc_checkpoint(&mut self) -> io::Result<i32> {
            let checkpoint = self.next_checkpoint;
            self.events
                .push(ProfileRowPaintEvent::SaveCheckpoint(checkpoint));
            if self.fail_save_checkpoint == Some(checkpoint) {
                Err(io::Error::other("injected SaveDC failure"))
            } else {
                self.next_checkpoint += 1;
                Ok(checkpoint)
            }
        }

        fn restore_dc_checkpoint(&mut self, checkpoint: i32) -> io::Result<()> {
            self.events
                .push(ProfileRowPaintEvent::RestoreCheckpoint(checkpoint));
            if self.fail_restore_checkpoint == Some(checkpoint) {
                Err(io::Error::other("injected RestoreDC failure"))
            } else {
                Ok(())
            }
        }

        fn apply_fill_color(&mut self, _color: COLORREF) -> io::Result<COLORREF> {
            self.events.push(ProfileRowPaintEvent::Apply);
            if self.custom_fails(InjectedProfileRowPaintFailure::Apply) {
                Err(io::Error::other("injected row brush apply failure"))
            } else {
                Ok(COLORREF(0x0011_2233))
            }
        }

        fn fill_custom_rect(&mut self, stage: ProfileRowFillStage, _rect: &RECT) -> io::Result<()> {
            self.events.push(ProfileRowPaintEvent::Fill(stage));
            if self.custom_fails(InjectedProfileRowPaintFailure::Fill) {
                Err(io::Error::other("injected row FillRect failure"))
            } else {
                Ok(())
            }
        }

        fn restore_fill_color(&mut self, _color: COLORREF) -> io::Result<()> {
            self.events.push(ProfileRowPaintEvent::RestoreFill);
            Ok(())
        }

        fn fill_system_rect(&mut self, _rect: &RECT, _selected: bool) -> io::Result<COLORREF> {
            self.fallback_started = true;
            self.events.push(ProfileRowPaintEvent::FallbackFill);
            if self.fail_fallback {
                Err(io::Error::other("injected system brush failure"))
            } else {
                Ok(COLORREF(0x00aa_bbcc))
            }
        }

        fn default_gui_font(&mut self) -> io::Result<HFONT> {
            self.events.push(ProfileRowPaintEvent::DefaultFont);
            Ok(font_handle(99))
        }

        fn select_font(&mut self, font: HFONT) -> io::Result<HGDIOBJ> {
            self.events
                .push(ProfileRowPaintEvent::SelectFont(font.0 as usize));
            Ok(HGDIOBJ(77_usize as _))
        }

        fn set_transparent_background(&mut self) -> io::Result<BACKGROUND_MODE> {
            self.events.push(ProfileRowPaintEvent::SetBackground);
            Ok(BACKGROUND_MODE(1))
        }

        fn set_text_color(&mut self, color: COLORREF) -> io::Result<COLORREF> {
            self.events.push(ProfileRowPaintEvent::SetText(color));
            Ok(COLORREF(0x0033_2211))
        }

        fn measure_text_width(&mut self, text: &str) -> io::Result<i32> {
            self.events
                .push(ProfileRowPaintEvent::Measure(text.to_string()));
            Ok(self.marker_width)
        }

        fn draw_text(
            &mut self,
            stage: ProfileRowTextStage,
            text: &str,
            rect: &mut RECT,
            format: DRAW_TEXT_FORMAT,
        ) -> io::Result<()> {
            self.events.push(ProfileRowPaintEvent::Draw(
                stage,
                text.to_string(),
                *rect,
                format.0,
            ));
            if stage == ProfileRowTextStage::Name
                && self.custom_fails(InjectedProfileRowPaintFailure::Text)
            {
                Err(io::Error::other("injected row DrawText failure"))
            } else {
                Ok(())
            }
        }

        fn draw_focus(&mut self, _rect: &RECT) -> io::Result<()> {
            self.events.push(ProfileRowPaintEvent::Focus);
            if self.custom_fails(InjectedProfileRowPaintFailure::Focus) {
                Err(io::Error::other("injected row focus failure"))
            } else {
                Ok(())
            }
        }

        fn restore_font(&mut self, _font: HGDIOBJ) -> io::Result<()> {
            self.events.push(ProfileRowPaintEvent::RestoreFont);
            Ok(())
        }

        fn restore_background(&mut self, _mode: BACKGROUND_MODE) -> io::Result<()> {
            self.events.push(ProfileRowPaintEvent::RestoreBackground);
            Ok(())
        }

        fn restore_text_color(&mut self, _color: COLORREF) -> io::Result<()> {
            self.events.push(ProfileRowPaintEvent::RestoreText);
            Ok(())
        }
    }

    fn row_paint_fixture() -> (UsageProfileView, super::ProfileManagerRowText, String) {
        let profile = UsageProfileView {
            account_email: crate::AccountEmail::new("work@example.invalid".to_owned()),
            id: UsageProfileId::System,
            label: "W".repeat(super::PROFILE_LABEL_MAX_UTF16_UNITS),
            summary: "72% remaining".to_string(),
            details: "Reset coupons: 2".to_string(),
            selected: true,
            login_required: false,
            used_percent: Some(28),
            usage_status: Some(ProfileUsageStatus::Healthy),
            managed: false,
        };
        let copy = super::profile_manager_row_text(&profile, Language::English);
        let accessible = super::profile_manager_accessible_row_text(&profile, Language::English);
        (profile, copy, accessible)
    }

    #[test]
    fn native_profile_rows_render_names_states_and_focus_with_real_fonts() {
        for theme in [DialogTheme::Light, DialogTheme::Dark] {
            for dpi in [96, 120, 144, 192] {
                let resources = DialogVisualResources::new(dpi, theme);
                let width = crate::windows::design::scale_logical(588, dpi);
                let height = resources.profile_row_height();
                crate::windows::test_render::surface(
                    &format!("profiles-{theme:?}-{dpi}"),
                    width,
                    height * 3,
                    |dc| {
                        for (index, (label, percent, selected)) in [
                            ("개인 프로필", 28, true),
                            ("개발 프로젝트", 78, false),
                            ("테스트 계정", 95, false),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            let (mut profile, _, _) = row_paint_fixture();
                            profile.label = label.to_owned();
                            profile.used_percent = Some(percent);
                            profile.usage_status =
                                Some(ProfileUsageStatus::from_used_percent(f64::from(percent)));
                            profile.summary = format!("주간 한도 · {}% 남음", 100 - percent);
                            profile.details = "5시간 한도 84% 남음 · 초기화 오늘 18:30".into();
                            profile.selected = selected;
                            let copy = super::profile_manager_row_text(&profile, Language::Korean);
                            let accessible = super::profile_manager_accessible_row_text(
                                &profile,
                                Language::Korean,
                            );
                            // SAFETY: The DC is borrowed from a test bitmap. No real accounts or UI
                            // actions are involved.
                            let mut backend =
                                unsafe { super::WindowsProfileRowPaintBackend::new(dc) };
                            assert!(paint_profile_row_with_fallback(
                                &mut backend,
                                RECT {
                                    left: 0,
                                    top: index as i32 * height,
                                    right: width,
                                    bottom: (index as i32 + 1) * height,
                                },
                                &profile,
                                &copy,
                                &accessible,
                                resources.profile_row_snapshot(),
                                false,
                                selected,
                                selected
                            ));
                        }
                    },
                );
            }
        }
    }

    fn paint_profile_row_fixture(backend: &mut RecordingProfileRowPaintBackend) -> bool {
        let (profile, copy, accessible) = row_paint_fixture();
        paint_profile_row_with_fallback(
            backend,
            RECT {
                left: 0,
                top: 0,
                right: 220,
                bottom: crate::windows::design::ROW_HEIGHT,
            },
            &profile,
            &copy,
            &accessible,
            ProfileRowPaintResources {
                dpi: 96,
                palette: DialogPalette::for_theme(DialogTheme::Light),
                body_font: font_handle(1),
                heading_font: font_handle(2),
            },
            false,
            false,
            false,
        )
    }

    fn profile_row_checkpoint_events(
        backend: &RecordingProfileRowPaintBackend,
    ) -> Vec<ProfileRowPaintEvent> {
        backend
            .events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    ProfileRowPaintEvent::SaveCheckpoint(_)
                        | ProfileRowPaintEvent::RestoreCheckpoint(_)
                )
            })
            .cloned()
            .collect()
    }

    #[test]
    fn profile_row_dc_checkpoint_custom_failure_restores_before_fallback_success() {
        let mut backend =
            RecordingProfileRowPaintBackend::new(Some(InjectedProfileRowPaintFailure::Apply), 84);

        assert!(paint_profile_row_fixture(&mut backend));
        assert_eq!(
            profile_row_checkpoint_events(&backend),
            [
                ProfileRowPaintEvent::SaveCheckpoint(1),
                ProfileRowPaintEvent::RestoreCheckpoint(1),
                ProfileRowPaintEvent::SaveCheckpoint(2),
                ProfileRowPaintEvent::RestoreCheckpoint(2),
            ]
        );
        let custom_restore = backend
            .events
            .iter()
            .position(|event| *event == ProfileRowPaintEvent::RestoreCheckpoint(1))
            .unwrap();
        let fallback_start = backend
            .events
            .iter()
            .position(|event| *event == ProfileRowPaintEvent::SaveCheckpoint(2))
            .unwrap();
        assert!(custom_restore < fallback_start);
    }

    #[test]
    fn profile_row_dc_checkpoint_custom_restore_failure_prevents_fallback() {
        let mut backend =
            RecordingProfileRowPaintBackend::new(Some(InjectedProfileRowPaintFailure::Apply), 84);
        backend.fail_restore_checkpoint = Some(1);

        assert!(!paint_profile_row_fixture(&mut backend));
        assert_eq!(
            profile_row_checkpoint_events(&backend),
            [
                ProfileRowPaintEvent::SaveCheckpoint(1),
                ProfileRowPaintEvent::RestoreCheckpoint(1),
            ]
        );
        assert!(!backend.events.contains(&ProfileRowPaintEvent::FallbackFill));
    }

    #[test]
    fn profile_row_dc_checkpoint_fallback_restore_failure_is_not_handled() {
        let mut backend =
            RecordingProfileRowPaintBackend::new(Some(InjectedProfileRowPaintFailure::Apply), 84);
        backend.fail_restore_checkpoint = Some(2);

        assert!(!paint_profile_row_fixture(&mut backend));
        assert_eq!(
            profile_row_checkpoint_events(&backend),
            [
                ProfileRowPaintEvent::SaveCheckpoint(1),
                ProfileRowPaintEvent::RestoreCheckpoint(1),
                ProfileRowPaintEvent::SaveCheckpoint(2),
                ProfileRowPaintEvent::RestoreCheckpoint(2),
            ]
        );
        assert!(backend.events.iter().any(|event| matches!(
            event,
            ProfileRowPaintEvent::Draw(ProfileRowTextStage::Fallback, _, _, _)
        )));
    }

    #[test]
    fn profile_row_dc_checkpoint_save_failure_is_not_handled() {
        let mut backend = RecordingProfileRowPaintBackend::new(None, 84);
        backend.fail_save_checkpoint = Some(1);

        assert!(!paint_profile_row_fixture(&mut backend));
        assert_eq!(
            profile_row_checkpoint_events(&backend),
            [ProfileRowPaintEvent::SaveCheckpoint(1)]
        );
        assert!(!backend.events.iter().any(|event| matches!(
            event,
            ProfileRowPaintEvent::Apply | ProfileRowPaintEvent::FallbackFill
        )));
    }

    #[test]
    fn profile_row_dc_checkpoint_success_restores_once_without_fallback() {
        let mut backend = RecordingProfileRowPaintBackend::new(None, 84);

        assert!(paint_profile_row_fixture(&mut backend));
        assert_eq!(
            profile_row_checkpoint_events(&backend),
            [
                ProfileRowPaintEvent::SaveCheckpoint(1),
                ProfileRowPaintEvent::RestoreCheckpoint(1),
            ]
        );
        assert!(!backend.events.contains(&ProfileRowPaintEvent::FallbackFill));
    }

    #[test]
    fn profile_row_custom_apply_fill_text_and_focus_failures_restore_before_stock_fallback() {
        let (profile, copy, accessible) = row_paint_fixture();
        for failure in [
            InjectedProfileRowPaintFailure::Apply,
            InjectedProfileRowPaintFailure::Fill,
            InjectedProfileRowPaintFailure::Text,
            InjectedProfileRowPaintFailure::Focus,
        ] {
            let mut backend = RecordingProfileRowPaintBackend::new(Some(failure), 84);

            assert!(paint_profile_row_with_fallback(
                &mut backend,
                RECT {
                    left: 0,
                    top: 0,
                    right: 220,
                    bottom: 56,
                },
                &profile,
                &copy,
                &accessible,
                ProfileRowPaintResources {
                    dpi: 96,
                    palette: DialogPalette::for_theme(DialogTheme::Light),
                    body_font: font_handle(1),
                    heading_font: font_handle(2),
                },
                false,
                true,
                true,
            ));

            let fallback = backend
                .events
                .iter()
                .position(|event| *event == ProfileRowPaintEvent::FallbackFill)
                .expect("custom failure must enter stock fallback");
            let before_fallback = &backend.events[..fallback];
            assert_eq!(
                backend.events.get(fallback + 1),
                Some(&ProfileRowPaintEvent::DefaultFont)
            );
            assert_eq!(
                backend.events.get(fallback + 2),
                Some(&ProfileRowPaintEvent::SelectFont(99))
            );
            if matches!(
                failure,
                InjectedProfileRowPaintFailure::Text | InjectedProfileRowPaintFailure::Focus
            ) {
                assert!(before_fallback.ends_with(&[
                    ProfileRowPaintEvent::RestoreText,
                    ProfileRowPaintEvent::RestoreBackground,
                    ProfileRowPaintEvent::RestoreFont,
                    ProfileRowPaintEvent::RestoreCheckpoint(1),
                    ProfileRowPaintEvent::SaveCheckpoint(2),
                ]));
            }
            if failure == InjectedProfileRowPaintFailure::Fill {
                assert!(before_fallback.ends_with(&[
                    ProfileRowPaintEvent::RestoreFill,
                    ProfileRowPaintEvent::RestoreCheckpoint(1),
                    ProfileRowPaintEvent::SaveCheckpoint(2),
                ]));
            }
            assert!(backend.events.iter().any(|event| matches!(
                event,
                ProfileRowPaintEvent::Draw(ProfileRowTextStage::Fallback, text, _, _)
                    if text == &accessible
            )));
        }
    }

    #[test]
    fn profile_row_is_not_handled_when_custom_and_stock_fallback_both_fail() {
        let (profile, copy, accessible) = row_paint_fixture();
        let mut backend =
            RecordingProfileRowPaintBackend::new(Some(InjectedProfileRowPaintFailure::Apply), 84);
        backend.fail_fallback = true;

        assert!(!paint_profile_row_with_fallback(
            &mut backend,
            RECT {
                left: 0,
                top: 0,
                right: 220,
                bottom: 56,
            },
            &profile,
            &copy,
            &accessible,
            ProfileRowPaintResources {
                dpi: 96,
                palette: DialogPalette::for_theme(DialogTheme::Light),
                body_font: font_handle(1),
                heading_font: font_handle(2),
            },
            false,
            false,
            false,
        ));
    }

    #[test]
    fn max_length_ltr_and_arabic_rows_draw_markers_separately_without_ellipsis() {
        let (profile, copy, accessible) = row_paint_fixture();
        for dpi in [96, 120, 144, 168, 192] {
            for rtl in [false, true] {
                let marker_width = crate::windows::design::scale_logical(92, dpi);
                let mut backend = RecordingProfileRowPaintBackend::new(None, marker_width);
                let row_width = crate::windows::design::scale_logical(190, dpi);
                assert!(paint_profile_row_with_fallback(
                    &mut backend,
                    RECT {
                        left: 0,
                        top: 0,
                        right: row_width,
                        bottom: crate::windows::design::scale_logical(
                            crate::windows::design::ROW_HEIGHT,
                            dpi,
                        ),
                    },
                    &profile,
                    &copy,
                    &accessible,
                    ProfileRowPaintResources {
                        dpi,
                        palette: DialogPalette::for_theme(DialogTheme::Light),
                        body_font: font_handle(1),
                        heading_font: font_handle(2),
                    },
                    rtl,
                    false,
                    false,
                ));

                let draws = backend
                    .events
                    .iter()
                    .filter_map(|event| match event {
                        ProfileRowPaintEvent::Draw(stage, _, rect, format) => {
                            Some((*stage, *rect, *format))
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                let (_, name, name_format) = draws
                    .iter()
                    .find(|(stage, _, _)| *stage == ProfileRowTextStage::Name)
                    .copied()
                    .unwrap();
                let (_, markers, marker_format) = draws
                    .iter()
                    .find(|(stage, _, _)| *stage == ProfileRowTextStage::Markers)
                    .copied()
                    .unwrap();
                assert!(name.right <= markers.left || markers.right <= name.left);
                assert_ne!(name_format & DT_END_ELLIPSIS.0, 0);
                assert_eq!(marker_format & DT_END_ELLIPSIS.0, 0);
                let (_, email_rect, email_format) = draws
                    .iter()
                    .find(|(stage, _, _)| *stage == ProfileRowTextStage::Email)
                    .copied()
                    .unwrap();
                let (_, summary_rect, _) = draws
                    .iter()
                    .find(|(stage, _, _)| *stage == ProfileRowTextStage::Summary)
                    .copied()
                    .unwrap();
                assert!(email_rect.top >= name.bottom);
                assert!(email_rect.bottom <= summary_rect.top);
                assert_eq!(email_format & DT_RTLREADING.0, 0);
                assert!(accessible.contains("work@example.invalid"));
                assert!(!format!("{copy:?}").contains("work@example.invalid"));
                assert!(backend.events.iter().any(|event| matches!(event,
                    ProfileRowPaintEvent::Draw(ProfileRowTextStage::Email, text, _, _)
                        if text == "work@example.invalid"
                )));
                assert!(backend.events.iter().any(|event| matches!(
                    event,
                    ProfileRowPaintEvent::Draw(ProfileRowTextStage::Details, text, _, _)
                        if text == "Reset coupons: 2"
                )));
                if rtl {
                    assert_eq!(markers.left, crate::windows::design::scale_logical(16, dpi));
                    assert_ne!(marker_format & (DT_RTLREADING | DT_RIGHT).0, 0);
                } else {
                    assert!(markers.right > name.right);
                    assert_eq!(marker_format & (DT_RTLREADING | DT_RIGHT).0, 0);
                }
            }
        }
    }

    #[test]
    fn profile_row_visual_state_uses_native_selection_and_focus() {
        let profile = UsageProfileView {
            account_email: None,
            id: UsageProfileId::Managed(1),
            label: "Work".to_string(),
            summary: "Ready".to_string(),
            details: String::new(),
            selected: false,
            login_required: false,
            used_percent: Some(42),
            usage_status: Some(ProfileUsageStatus::Healthy),
            managed: true,
        };

        let neutral = profile_row_visual_state(&profile, false, false);
        assert_eq!(neutral.surface, ProfileRowSurfaceRole::Neutral);
        assert!(!neutral.focused);

        let selected = profile_row_visual_state(&profile, true, true);
        assert_eq!(selected.surface, ProfileRowSurfaceRole::Selected);
        assert!(selected.focused);
    }

    #[test]
    fn profile_row_visual_state_preserves_typed_status_and_clamps_percent() {
        for (percent, status, expected_percent) in [
            (24, ProfileUsageStatus::Healthy, 24),
            (81, ProfileUsageStatus::Warning, 81),
            (255, ProfileUsageStatus::Critical, 100),
        ] {
            let profile = UsageProfileView {
                account_email: None,
                id: UsageProfileId::Managed(1),
                label: "Work".to_string(),
                summary: "Ready".to_string(),
                details: String::new(),
                selected: false,
                login_required: false,
                used_percent: Some(percent),
                usage_status: Some(status),
                managed: true,
            };

            assert_eq!(
                profile_row_visual_state(&profile, false, false).progress,
                Some((expected_percent, status))
            );
        }
    }

    #[test]
    fn profile_row_visual_state_requires_complete_usage_and_exposes_text_marker_flags() {
        let profile = UsageProfileView {
            account_email: None,
            id: UsageProfileId::System,
            label: "Main".to_string(),
            summary: "Login required".to_string(),
            details: String::new(),
            selected: true,
            login_required: true,
            used_percent: None,
            usage_status: None,
            managed: false,
        };

        let visual = profile_row_visual_state(&profile, false, false);
        assert_eq!(visual.progress, None);
        assert!(visual.system_marker);
        assert!(visual.current_marker);

        let incomplete_usage = UsageProfileView {
            account_email: None,
            login_required: false,
            used_percent: Some(0),
            ..profile
        };
        assert_eq!(
            profile_row_visual_state(&incomplete_usage, false, false).progress,
            None
        );
    }

    #[test]
    fn profile_row_translucent_track_composites_over_row_surface() {
        assert_eq!(
            composite_dialog_color(
                DialogColor::translucent(0x0000_0000, 36),
                DialogColor::opaque(0x00ff_ffff)
            ),
            0x00db_dbdb
        );
    }

    #[test]
    fn profile_row_selection_uses_neutral_paper_on_both_themes() {
        let light = DialogPalette::for_theme(DialogTheme::Light);
        assert_eq!(
            profile_row_surface_color(light, ProfileRowSurfaceRole::Neutral),
            light.background.colorref
        );
        assert_eq!(
            profile_row_surface_color(light, ProfileRowSurfaceRole::Selected),
            light.elevated_surface.colorref
        );

        let dark = DialogPalette::for_theme(DialogTheme::Dark);
        assert_eq!(
            profile_row_surface_color(dark, ProfileRowSurfaceRole::Neutral),
            dark.background.colorref
        );
        assert_eq!(
            profile_row_surface_color(dark, ProfileRowSurfaceRole::Selected),
            dark.elevated_surface.colorref
        );
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ResourceEvent {
        Created(usize),
        Applied {
            body_font: usize,
            heading_font: usize,
        },
        Deleted(usize),
    }

    #[derive(Default)]
    struct ResourceCalls {
        font_faces: Vec<DialogFontFace>,
        deleted: Vec<usize>,
        events: Vec<ResourceEvent>,
    }

    struct RecordingResourceBackend {
        calls: Rc<RefCell<ResourceCalls>>,
        fonts: VecDeque<usize>,
        brushes: VecDeque<usize>,
        stock_font: usize,
    }

    impl DialogResourceBackend for RecordingResourceBackend {
        fn create_font(&mut self, _dpi: u32, _heading: bool, face: DialogFontFace) -> HFONT {
            self.calls.borrow_mut().font_faces.push(face);
            let handle = self.fonts.pop_front().unwrap_or_default();
            self.calls
                .borrow_mut()
                .events
                .push(ResourceEvent::Created(handle));
            font_handle(handle)
        }

        fn stock_font(&mut self) -> HFONT {
            font_handle(self.stock_font)
        }

        fn create_brush(&mut self, _colorref: u32) -> HBRUSH {
            let handle = self.brushes.pop_front().unwrap_or_default();
            self.calls
                .borrow_mut()
                .events
                .push(ResourceEvent::Created(handle));
            brush_handle(handle)
        }

        fn delete_object(&mut self, object: HGDIOBJ) {
            let handle = object.0 as usize;
            let mut calls = self.calls.borrow_mut();
            calls.deleted.push(handle);
            calls.events.push(ResourceEvent::Deleted(handle));
        }
    }

    fn font_handle(value: usize) -> HFONT {
        HFONT(value as *mut c_void)
    }

    fn brush_handle(value: usize) -> HBRUSH {
        HBRUSH(value as *mut c_void)
    }

    fn test_visual_resources() -> DialogVisualResources {
        DialogVisualResources::new_with_backend(
            96,
            DialogTheme::Dark,
            Box::new(RecordingResourceBackend {
                calls: Rc::new(RefCell::new(ResourceCalls::default())),
                fonts: VecDeque::new(),
                brushes: VecDeque::new(),
                stock_font: 99,
            }),
        )
    }

    #[test]
    fn font_creation_retries_segoe_ui_before_using_stock_font() {
        let calls = Rc::new(RefCell::new(ResourceCalls::default()));
        let backend = RecordingResourceBackend {
            calls: Rc::clone(&calls),
            fonts: VecDeque::from([0, 0, 0, 0]),
            brushes: VecDeque::from([21, 22]),
            stock_font: 99,
        };

        let resources =
            DialogVisualResources::new_with_backend(96, DialogTheme::Dark, Box::new(backend));
        drop(resources);

        assert_eq!(
            calls.borrow().font_faces,
            [
                DialogFontFace::SegoeUiVariable,
                DialogFontFace::SegoeUi,
                DialogFontFace::SegoeUiVariable,
                DialogFontFace::SegoeUi,
            ]
        );
        assert!(!calls.borrow().deleted.contains(&99));
    }

    #[test]
    fn initial_null_brushes_are_unowned_and_leave_background_erase_to_windows() {
        let calls = Rc::new(RefCell::new(ResourceCalls::default()));
        let backend = RecordingResourceBackend {
            calls: Rc::clone(&calls),
            fonts: VecDeque::from([11, 12]),
            brushes: VecDeque::from([0, 0]),
            stock_font: 99,
        };
        let resources =
            DialogVisualResources::new_with_backend(96, DialogTheme::Dark, Box::new(backend));

        assert!(resources.background_brush.0.is_null());
        assert!(resources.surface_brush.0.is_null());
        assert!(!resources.owns_background_brush);
        assert!(!resources.owns_surface_brush);
        assert!(!erase_dialog_background_with(&resources, |_| {
            panic!("a null brush must not reach FillRect")
        }));

        drop(resources);
        assert_eq!(calls.borrow().deleted, [11, 12]);
        assert!(!calls.borrow().deleted.contains(&0));
    }

    #[test]
    fn incomplete_rebuild_brushes_are_released_without_discarding_valid_active_resources() {
        let calls = Rc::new(RefCell::new(ResourceCalls::default()));
        let backend = RecordingResourceBackend {
            calls: Rc::clone(&calls),
            fonts: VecDeque::from([11, 12, 31, 32]),
            brushes: VecDeque::from([21, 22, 41, 0]),
            stock_font: 99,
        };
        let mut resources =
            DialogVisualResources::new_with_backend(96, DialogTheme::Dark, Box::new(backend));
        calls.borrow_mut().events.clear();

        unsafe {
            update_dialog_visual_resources(
                std::ptr::addr_of_mut!(resources),
                144,
                DialogTheme::Light,
                |visual| {
                    calls.borrow_mut().events.push(ResourceEvent::Applied {
                        body_font: visual.body_font.0 as usize,
                        heading_font: visual.heading_font.0 as usize,
                    });
                },
            );
        }

        assert_eq!(resources.dpi, 96);
        assert_eq!(resources.body_font.0 as usize, 11);
        assert_eq!(resources.heading_font.0 as usize, 12);
        assert_eq!(resources.background_brush.0 as usize, 21);
        assert_eq!(resources.surface_brush.0 as usize, 22);
        assert_eq!(
            calls.borrow().events,
            [
                ResourceEvent::Created(31),
                ResourceEvent::Created(32),
                ResourceEvent::Created(41),
                ResourceEvent::Created(0),
                ResourceEvent::Deleted(31),
                ResourceEvent::Deleted(32),
                ResourceEvent::Deleted(41),
                ResourceEvent::Applied {
                    body_font: 11,
                    heading_font: 12,
                },
            ]
        );
        assert!(!calls.borrow().deleted.contains(&0));

        drop(resources);
        let mut deleted = calls.borrow().deleted.clone();
        deleted.sort_unstable();
        assert_eq!(deleted, [11, 12, 21, 22, 31, 32, 41]);
    }

    #[test]
    fn background_erase_is_handled_only_when_fill_succeeds() {
        let calls = Rc::new(RefCell::new(ResourceCalls::default()));
        let backend = RecordingResourceBackend {
            calls,
            fonts: VecDeque::from([11, 12]),
            brushes: VecDeque::from([21, 22]),
            stock_font: 99,
        };
        let resources =
            DialogVisualResources::new_with_backend(96, DialogTheme::Dark, Box::new(backend));

        assert!(!erase_dialog_background_with(&resources, |_| {
            Err(io::Error::other("injected FillRect failure"))
        }));
        assert!(erase_dialog_background_with(&resources, |_| Ok(())));
    }

    #[test]
    fn rebuild_and_teardown_delete_each_owned_handle_once() {
        let calls = Rc::new(RefCell::new(ResourceCalls::default()));
        let backend = RecordingResourceBackend {
            calls: Rc::clone(&calls),
            fonts: VecDeque::from([11, 0, 0, 31, 32]),
            brushes: VecDeque::from([21, 22, 41, 42]),
            stock_font: 99,
        };
        let mut resources =
            DialogVisualResources::new_with_backend(96, DialogTheme::Dark, Box::new(backend));

        unsafe {
            update_dialog_visual_resources(
                std::ptr::addr_of_mut!(resources),
                144,
                DialogTheme::Light,
                |_| {},
            );
        }
        drop(resources);

        let mut deleted = calls.borrow().deleted.clone();
        deleted.sort_unstable();
        assert_eq!(deleted, [11, 21, 22, 31, 32, 41, 42]);
        assert!(!deleted.contains(&99));
    }

    #[test]
    fn rebuild_applies_staged_fonts_before_deleting_old_handles() {
        let calls = Rc::new(RefCell::new(ResourceCalls::default()));
        let backend = RecordingResourceBackend {
            calls: Rc::clone(&calls),
            fonts: VecDeque::from([11, 12, 31, 32]),
            brushes: VecDeque::from([21, 22, 41, 42]),
            stock_font: 99,
        };
        let mut resources =
            DialogVisualResources::new_with_backend(96, DialogTheme::Dark, Box::new(backend));
        calls.borrow_mut().events.clear();

        let outcome = unsafe {
            update_dialog_visual_resources(
                std::ptr::addr_of_mut!(resources),
                144,
                DialogTheme::Light,
                |visual| {
                    calls.borrow_mut().events.push(ResourceEvent::Applied {
                        body_font: visual.body_font.0 as usize,
                        heading_font: visual.heading_font.0 as usize,
                    });
                },
            )
        };

        assert_eq!(outcome, DialogVisualUpdateOutcome::Applied);
        assert_eq!(
            calls.borrow().events,
            [
                ResourceEvent::Created(31),
                ResourceEvent::Created(32),
                ResourceEvent::Created(41),
                ResourceEvent::Created(42),
                ResourceEvent::Applied {
                    body_font: 31,
                    heading_font: 32,
                },
                ResourceEvent::Deleted(11),
                ResourceEvent::Deleted(12),
                ResourceEvent::Deleted(21),
                ResourceEvent::Deleted(22),
            ]
        );
    }

    #[test]
    fn reentrant_visual_update_is_coalesced_to_the_latest_safe_state() {
        let calls = Rc::new(RefCell::new(ResourceCalls::default()));
        let backend = RecordingResourceBackend {
            calls: Rc::clone(&calls),
            fonts: VecDeque::from([11, 12, 31, 32, 51, 52]),
            brushes: VecDeque::from([21, 22, 41, 42, 61, 62]),
            stock_font: 99,
        };
        let mut resources =
            DialogVisualResources::new_with_backend(96, DialogTheme::Dark, Box::new(backend));
        let resources_pointer = std::ptr::addr_of_mut!(resources);
        let applied = Rc::new(RefCell::new(Vec::new()));
        let nested_outcomes = Rc::new(RefCell::new(Vec::new()));

        let outcome = unsafe {
            update_dialog_visual_resources(resources_pointer, 144, DialogTheme::Light, |visual| {
                applied
                    .borrow_mut()
                    .push((visual.body_font.0 as usize, visual.heading_font.0 as usize));
                if applied.borrow().len() == 1 {
                    nested_outcomes
                        .borrow_mut()
                        .push(update_dialog_visual_resources(
                            resources_pointer,
                            192,
                            DialogTheme::Dark,
                            |_| panic!("coalesced update must not apply inside the nested call"),
                        ));
                }
            })
        };

        assert_eq!(outcome, DialogVisualUpdateOutcome::Applied);
        assert_eq!(
            nested_outcomes.borrow().as_slice(),
            [DialogVisualUpdateOutcome::Coalesced]
        );
        assert_eq!(applied.borrow().as_slice(), [(31, 32), (51, 52)]);
        assert_eq!(resources.dpi, 192);
        assert_eq!(
            resources.palette,
            DialogPalette::for_theme(DialogTheme::Dark)
        );
        assert_eq!(resources.body_font.0 as usize, 51);
        assert_eq!(resources.heading_font.0 as usize, 52);
        assert_eq!(resources.profile_row_height(), 188);
        assert!(!resources.update_in_progress);
        assert!(resources.pending_update.is_none());
    }

    #[derive(Debug, PartialEq, Eq)]
    struct PresentedProfileMessage {
        route: ProfileMessageRoute,
        owner: HWND,
        message: String,
        style: MESSAGEBOX_STYLE,
    }

    struct RecordingProfileMessagePresenter {
        messages: Vec<PresentedProfileMessage>,
        result: MESSAGEBOX_RESULT,
    }

    impl RecordingProfileMessagePresenter {
        fn returning(result: MESSAGEBOX_RESULT) -> Self {
            Self {
                messages: Vec::new(),
                result,
            }
        }
    }

    impl ProfileMessagePresenter for RecordingProfileMessagePresenter {
        fn present(
            &mut self,
            route: ProfileMessageRoute,
            owner: HWND,
            message: &str,
            _title: &str,
            style: MESSAGEBOX_STYLE,
        ) -> io::Result<MESSAGEBOX_RESULT> {
            self.messages.push(PresentedProfileMessage {
                route,
                owner,
                message: message.to_string(),
                style,
            });
            Ok(self.result)
        }
    }

    #[test]
    fn manager_validation_path_presents_the_validation_route() {
        let profile = UsageProfileView {
            account_email: None,
            id: UsageProfileId::Managed(7),
            label: "Work".to_string(),
            summary: "Ready".to_string(),
            details: String::new(),
            selected: true,
            login_required: false,
            used_percent: None,
            usage_status: None,
            managed: true,
        };
        let controller = ProfileDialogController::new(&[profile], false);
        let invalid_submission = controller.submit_rename("   ");
        let owner = HWND(101_usize as _);
        let mut presenter = RecordingProfileMessagePresenter::returning(IDOK);

        let result = handle_manager_rename_result_with_presenter(
            invalid_submission,
            owner,
            Language::English,
            &mut presenter,
        );

        assert_eq!(result.unwrap(), None);
        assert_eq!(presenter.messages.len(), 1);
        assert_eq!(
            presenter.messages[0].route,
            ProfileMessageRoute::ValidationWarning
        );
        assert_eq!(presenter.messages[0].owner, owner);
        assert_eq!(presenter.messages[0].style, MB_OK | MB_ICONWARNING);
    }

    #[test]
    fn add_validation_path_presents_the_validation_route_and_restores_commands() {
        let owner = HWND(102_usize as _);
        let mut state = AddDialogState {
            name_label: HWND::default(),
            edit: HWND::default(),
            language: Language::English,
            result: None,
            interaction: Default::default(),
            resources: test_visual_resources(),
        };
        assert!(state.interaction.begin_command());
        let mut presenter = RecordingProfileMessagePresenter::returning(IDOK);
        let result = add_profile_prompt_result("   ", AddProfilePromptCommand::Submit);

        unsafe {
            handle_add_profile_prompt_result_with_presenter(
                owner,
                &mut state,
                result,
                &mut presenter,
            );
        }

        assert!(state.interaction.accepts_commands());
        assert_eq!(presenter.messages.len(), 1);
        assert_eq!(
            presenter.messages[0].route,
            ProfileMessageRoute::ValidationWarning
        );
        assert_eq!(presenter.messages[0].owner, owner);
    }

    #[test]
    fn add_safe_error_path_presents_the_add_prompt_route() {
        let owner = HWND(103_usize as _);
        let mut state = AddDialogState {
            name_label: HWND::default(),
            edit: HWND::default(),
            language: Language::English,
            result: None,
            interaction: Default::default(),
            resources: test_visual_resources(),
        };
        assert!(state.interaction.begin_command());
        let mut presenter = RecordingProfileMessagePresenter::returning(IDOK);

        unsafe {
            show_add_dialog_warning_with_presenter(
                owner,
                &mut state,
                LocalizationKey::UsageProfileOperationFailed,
                MB_OK | MB_ICONERROR,
                &mut presenter,
            );
        }

        assert_eq!(presenter.messages.len(), 1);
        assert_eq!(
            presenter.messages[0].route,
            ProfileMessageRoute::AddPromptSafeError
        );
    }

    #[test]
    fn login_confirmation_path_presents_the_login_route_and_maps_ok() {
        let owner = HWND(104_usize as _);
        let mut presenter = RecordingProfileMessagePresenter::returning(IDOK);

        let confirmed =
            confirm_profile_login_with_presenter(owner, "Work", Language::English, &mut presenter)
                .unwrap();

        assert!(confirmed);
        assert_eq!(presenter.messages.len(), 1);
        assert_eq!(
            presenter.messages[0].route,
            ProfileMessageRoute::LoginConfirmation
        );
        assert!(presenter.messages[0].message.contains("Work"));
    }

    #[test]
    fn delete_confirmation_path_presents_the_delete_route_and_maps_yes() {
        let owner = HWND(105_usize as _);
        let mut presenter = RecordingProfileMessagePresenter::returning(IDYES);

        let confirmed =
            confirm_profile_delete_with_presenter(owner, "Work", Language::English, &mut presenter)
                .unwrap();

        assert!(confirmed);
        assert_eq!(presenter.messages.len(), 1);
        assert_eq!(
            presenter.messages[0].route,
            ProfileMessageRoute::DeleteConfirmation
        );
        assert!(presenter.messages[0].message.contains("Work"));
    }

    #[test]
    fn manager_safe_error_path_presents_the_manager_route() {
        let owner = HWND(106_usize as _);
        let mut presenter = RecordingProfileMessagePresenter::returning(IDCANCEL);

        show_safe_error_with_presenter(owner, Language::English, &mut presenter);

        assert_eq!(presenter.messages.len(), 1);
        assert_eq!(
            presenter.messages[0].route,
            ProfileMessageRoute::ManagerSafeError
        );
        assert_eq!(presenter.messages[0].style, MB_OK | MB_ICONERROR);
    }

    #[derive(Default)]
    struct HookCalls {
        installs: usize,
        unhooked: Vec<usize>,
    }

    struct RecordingHookBackend {
        calls: Rc<RefCell<HookCalls>>,
        install_result: Option<usize>,
    }

    impl RecordingHookBackend {
        fn succeeding(calls: Rc<RefCell<HookCalls>>, hook: usize) -> Self {
            Self {
                calls,
                install_result: Some(hook),
            }
        }

        fn failing(calls: Rc<RefCell<HookCalls>>) -> Self {
            Self {
                calls,
                install_result: None,
            }
        }
    }

    impl CenteredMessageBoxHookBackend for RecordingHookBackend {
        type Hook = usize;

        fn install(&mut self) -> Option<Self::Hook> {
            self.calls.borrow_mut().installs += 1;
            self.install_result
        }

        fn unhook(&mut self, hook: Self::Hook) {
            self.calls.borrow_mut().unhooked.push(hook);
        }
    }

    fn on_fresh_thread(test: impl FnOnce() + Send + 'static) {
        thread::spawn(test).join().unwrap();
    }

    #[test]
    fn hook_guard_installs_consumes_once_and_unhooks_on_drop() {
        on_fresh_thread(|| {
            let calls = Rc::new(RefCell::new(HookCalls::default()));
            let work_area = DialogWorkArea::new(-1600, 40, 0, 1040);
            let Some(guard) = CenteredMessageBoxHookGuard::install_with_backend(
                work_area,
                RecordingHookBackend::succeeding(Rc::clone(&calls), 41),
            ) else {
                panic!("recording hook should install");
            };

            assert_eq!(calls.borrow().installs, 1);
            assert_eq!(
                consume_centered_message_box_request(),
                Some(super::CenteredMessageBoxRequest::new(work_area))
            );
            assert_eq!(consume_centered_message_box_request(), None);

            drop(guard);

            assert_eq!(calls.borrow().unhooked, vec![41]);
            assert_eq!(consume_centered_message_box_request(), None);
        });
    }

    #[test]
    fn hook_install_failure_restores_the_outer_thread_local_request() {
        on_fresh_thread(|| {
            let outer_calls = Rc::new(RefCell::new(HookCalls::default()));
            let failed_calls = Rc::new(RefCell::new(HookCalls::default()));
            let outer_area = DialogWorkArea::new(0, 0, 1920, 1040);
            let inner_area = DialogWorkArea::new(1920, 0, 3520, 900);
            let Some(outer) = CenteredMessageBoxHookGuard::install_with_backend(
                outer_area,
                RecordingHookBackend::succeeding(Rc::clone(&outer_calls), 51),
            ) else {
                panic!("outer recording hook should install");
            };

            let failed = CenteredMessageBoxHookGuard::install_with_backend(
                inner_area,
                RecordingHookBackend::failing(Rc::clone(&failed_calls)),
            );

            assert!(failed.is_none());
            assert_eq!(failed_calls.borrow().installs, 1);
            assert!(failed_calls.borrow().unhooked.is_empty());
            assert_eq!(
                consume_centered_message_box_request(),
                Some(super::CenteredMessageBoxRequest::new(outer_area))
            );
            drop(outer);
            assert_eq!(outer_calls.borrow().unhooked, vec![51]);
        });
    }

    #[test]
    fn nested_hook_guard_drop_restores_outer_request_and_unhooks_each_hook() {
        on_fresh_thread(|| {
            let calls = Rc::new(RefCell::new(HookCalls::default()));
            let outer_area = DialogWorkArea::new(-1920, 0, 0, 1040);
            let inner_area = DialogWorkArea::new(0, -900, 1600, 0);
            let Some(outer) = CenteredMessageBoxHookGuard::install_with_backend(
                outer_area,
                RecordingHookBackend::succeeding(Rc::clone(&calls), 61),
            ) else {
                panic!("outer recording hook should install");
            };
            let Some(inner) = CenteredMessageBoxHookGuard::install_with_backend(
                inner_area,
                RecordingHookBackend::succeeding(Rc::clone(&calls), 62),
            ) else {
                panic!("inner recording hook should install");
            };

            assert_eq!(
                consume_centered_message_box_request(),
                Some(super::CenteredMessageBoxRequest::new(inner_area))
            );
            drop(inner);
            assert_eq!(
                consume_centered_message_box_request(),
                Some(super::CenteredMessageBoxRequest::new(outer_area))
            );
            drop(outer);

            assert_eq!(calls.borrow().unhooked, vec![62, 61]);
            assert_eq!(consume_centered_message_box_request(), None);
        });
    }
}
