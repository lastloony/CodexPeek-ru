use std::{
    io,
    pin::Pin,
    sync::{
        mpsc::{self, SyncSender},
        Arc, Mutex,
    },
    thread,
};

use windows::{
    core::{w, PCWSTR, PWSTR},
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::{
            CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetDC,
            GetTextExtentPoint32W, MonitorFromPoint, ReleaseDC, SelectObject, SetBkMode,
            SetTextColor, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_END_ELLIPSIS,
            DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_RTLREADING, DT_SINGLELINE, DT_VCENTER, FF_SWISS,
            FW_NORMAL, HBRUSH, HGDIOBJ, MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS,
            PROOF_QUALITY, TRANSPARENT,
        },
        UI::{
            Controls::{
                DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_GRAYED, ODS_SELECTED, ODT_MENU,
            },
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Shell::{
                Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreateIcon, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
                InsertMenuItemW, PostMessageW, SetForegroundWindow, SetMenuInfo, TrackPopupMenu,
                HICON, HMENU, MENUINFO, MENUITEMINFOW, MFS_CHECKED, MFS_DISABLED, MFS_GRAYED,
                MFT_OWNERDRAW, MF_CHECKED, MF_DISABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
                MF_STRING, MIIM_DATA, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU,
                MIM_BACKGROUND, MIM_STYLE, MNS_CHECKORBMP, TPM_NONOTIFY, TPM_RETURNCMD,
                TPM_RIGHTBUTTON, WM_APP, WM_NULL,
            },
        },
    },
};

use super::{
    super::{
        popup::{menu_item_height, menu_item_width, popup_palette, MenuItemKind, PopupPalette},
        theme,
        widget::logical_to_physical,
        UiAction, UiSettings,
    },
    TrayMenuEntry,
};
use crate::diagnostics::{DiagnosticLogger, SafeDiagnostic};

pub(crate) const TRAY_CALLBACK: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;

struct MenuItemVisual {
    text: Vec<u16>,
    kind: MenuItemKind,
    checked: bool,
    disabled: bool,
    palette: PopupPalette,
    dpi: u32,
    rtl: bool,
    glyph: &'static str,
}

struct MenuRenderState {
    items: Vec<Pin<Box<MenuItemVisual>>>,
    background: HBRUSH,
    palette: PopupPalette,
    dpi: u32,
    rtl: bool,
}

impl MenuRenderState {
    unsafe fn new(light: bool, dpi: u32, rtl: bool) -> Self {
        let palette = popup_palette(light);
        Self {
            items: Vec::new(),
            background: CreateSolidBrush(COLORREF(palette.background)),
            palette,
            dpi,
            rtl,
        }
    }
}

impl Drop for MenuRenderState {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.background.0));
        }
    }
}

/// A worker that serializes shell commands and combines pending commands with the latest value.
struct CoalescingWorker<C> {
    pending: Arc<Mutex<C>>,
    trigger: SyncSender<()>,
    shutdown: Arc<Mutex<Option<SyncSender<()>>>>,
}

impl<C: Clone + Send + 'static> CoalescingWorker<C> {
    /// Executes a single command in a dedicated worker to prevent slowdowns.
    ///
    /// The `submit` method does not wait for the command to complete. Multiple pending commands are
    /// combined with the last value, and no additional worker threads are created even if the
    /// external call terminates.
    fn spawn<H>(
        initial: C,
        handler_factory: impl FnOnce() -> H + Send + 'static,
    ) -> io::Result<Self>
    where
        H: FnMut(C) + 'static,
    {
        let pending = Arc::new(Mutex::new(initial));
        let worker_pending = Arc::clone(&pending);
        let shutdown = Arc::new(Mutex::new(None::<SyncSender<()>>));
        let worker_shutdown = Arc::clone(&shutdown);
        let (trigger, commands) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("tray-shell".to_string())
            .spawn(move || {
                let mut handler = Some(handler_factory());
                while commands.recv().is_ok() {
                    if let Some(completion) = worker_shutdown
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .take()
                    {
                        drop(handler.take());
                        let _ = completion.send(());
                        break;
                    }
                    let command = worker_pending
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clone();
                    handler.as_mut().expect("handler exists before shutdown")(command);
                }
            })?;
        Ok(Self {
            pending,
            trigger,
            shutdown,
        })
    }

    fn submit(&self, command: C) {
        *self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = command;
        let _ = self.trigger.try_send(());
    }

    /// Returns a completion signal when the current shell call ends and the worker releases its
    /// resources.
    fn begin_shutdown(&self) -> mpsc::Receiver<()> {
        let (completion, receiver) = mpsc::sync_channel(1);
        *self
            .shutdown
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(completion);
        let _ = self.trigger.try_send(());
        receiver
    }
}

/// A tray update command to be passed to the tray worker.
#[derive(Clone)]
struct TrayUpdate {
    percent: Option<f64>,
    tip: String,
    restore: bool,
}

/// An asynchronous tray icon that separates Explorer shell calls and UI message handling.
pub(crate) struct AsyncTrayIcon {
    worker: CoalescingWorker<TrayUpdate>,
}

impl AsyncTrayIcon {
    /// Creates a tray icon that calls the Explorer shell exclusively from a worker. The icon is
    /// created in the foreground.
    ///
    /// The `owner` is the UI window that receives tray callbacks. Shell creation, update, restore,
    /// and shutdown calls do not block the UI thread, and the last command is waited for if
    /// Explorer is unresponsive.
    pub(crate) fn new(owner: HWND, percent: Option<f64>, tip: &str) -> io::Result<Self> {
        let initial = TrayUpdate {
            percent,
            tip: tip.to_string(),
            restore: true,
        };
        let owner_value = owner.0 as usize;
        let worker = CoalescingWorker::spawn(initial.clone(), move || {
            let owner = HWND(owner_value as *mut _);
            let mut tray: Option<TrayIcon> = None;
            move |update: TrayUpdate| unsafe {
                let result = match tray.as_mut() {
                    Some(tray) if update.restore => tray.restore(update.percent, &update.tip),
                    Some(tray) => tray
                        .update(update.percent, &update.tip)
                        .or_else(|_| tray.restore(update.percent, &update.tip)),
                    None => TrayIcon::new(owner, update.percent, &update.tip).map(|created| {
                        tray = Some(created);
                    }),
                };
                let _ = result;
            }
        })?;
        worker.submit(initial);
        Ok(Self { worker })
    }

    /// Reserves the tray icon update to the latest state and immediately returns.
    pub(crate) fn update(&self, percent: Option<f64>, tip: &str) {
        self.submit(percent, tip, false);
    }

    /// Reserves the tray icon restore after Explorer restart and immediately returns.
    pub(crate) fn restore(&self, percent: Option<f64>, tip: &str) {
        self.submit(percent, tip, true);
    }

    /// Completes the icon deletion in the worker and notifies the receiver.
    ///
    /// The receiver only receives a value when the `TrayIcon` 's drop is complete. The caller must
    /// verify this signal before destroying the owner window.
    pub(crate) fn begin_shutdown(&self) -> mpsc::Receiver<()> {
        self.worker.begin_shutdown()
    }

    fn submit(&self, percent: Option<f64>, tip: &str, restore: bool) {
        self.worker.submit(TrayUpdate {
            percent,
            tip: tip.to_string(),
            restore,
        });
    }
}

/// The owner of the tray icon and dynamic meter icon.
pub(crate) struct TrayIcon {
    owner: HWND,
    icon: HICON,
    added: bool,
}

impl TrayIcon {
    pub(crate) unsafe fn new(owner: HWND, percent: Option<f64>, tip: &str) -> io::Result<Self> {
        let icon = meter_icon(percent)?;
        let mut tray = Self {
            owner,
            icon,
            added: false,
        };
        tray.add(tip)?;
        Ok(tray)
    }

    pub(crate) unsafe fn restore(&mut self, percent: Option<f64>, tip: &str) -> io::Result<()> {
        self.added = false;
        self.replace_icon(percent)?;
        self.add(tip)
    }

    pub(crate) unsafe fn update(&mut self, percent: Option<f64>, tip: &str) -> io::Result<()> {
        self.replace_icon(percent)?;
        let data = notify_data(self.owner, self.icon, tip);
        if Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(crate) unsafe fn show_menu(
        owner: HWND,
        settings: &UiSettings,
        reset_credits_text: Option<&str>,
        fluent_style: bool,
    ) -> Option<UiAction> {
        let mut point = POINT::default();
        GetCursorPos(&mut point).ok()?;
        let model = super::tray_menu_model(settings);
        let mut menu = CreatePopupMenu().ok()?;
        let mut render_state = fluent_style.then(|| {
            MenuRenderState::new(
                theme::system_uses_light_theme(),
                menu_dpi(point),
                matches!(settings.resolved_language, crate::Language::Arabic),
            )
        });
        let fluent_ready = render_state.as_mut().is_some_and(|render| {
            populate_owner_draw_menu(menu, &model.entries, reset_credits_text, render).is_some()
        });
        if !fluent_ready {
            if fluent_style {
                let _ = DiagnosticLogger::new().record_safe(SafeDiagnostic::PopupRender {
                    surface: "tray_menu",
                    stage: "build",
                    error_code: None,
                });
            }
            let _ = DestroyMenu(menu);
            render_state = None;
            menu = CreatePopupMenu().ok()?;
            populate_native_menu(menu, &model.entries, reset_credits_text)?;
        }
        let result = {
            let _ = SetForegroundWindow(owner);
            let command = TrackPopupMenu(
                menu,
                TPM_NONOTIFY | TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                None,
                owner,
                None,
            );
            (command.0 > 0)
                .then(|| model.action(command.0 as u16))
                .flatten()
        };
        let _ = PostMessageW(Some(owner), WM_NULL, Default::default(), Default::default());
        let _ = DestroyMenu(menu);
        drop(render_state);
        result
    }

    /// Provides the DPI-aware size for the owner-draw menu item in the `WM_MEASUREITEM` message.
    ///
    /// The `lparam` must be a pointer to the `MEASUREITEMSTRUCT` passed by Windows. If the app did
    /// not create the menu, return `false` and do not modify the structure.
    pub(crate) unsafe fn measure_menu_item(lparam: LPARAM) -> bool {
        if lparam.0 == 0 {
            return false;
        }
        let item = &mut *(lparam.0 as *mut MEASUREITEMSTRUCT);
        if item.CtlType != ODT_MENU || item.itemData == 0 {
            return false;
        }
        let visual = &*(item.itemData as *const MenuItemVisual);
        item.itemHeight = logical_to_physical(menu_item_height(visual.kind), visual.dpi) as u32;
        item.itemWidth = measure_menu_width(visual) as u32;
        true
    }

    /// Draws the menu item on the screen with a palette and clipped selection area in the
    /// `WM_DRAWITEM` message.
    ///
    /// The `lparam` must be a pointer to the `DRAWITEMSTRUCT` passed by Windows. If the item data
    /// is not from the app's rendering model, return `false` to allow default processing to
    /// continue.
    pub(crate) unsafe fn draw_menu_item(lparam: LPARAM) -> bool {
        if lparam.0 == 0 {
            return false;
        }
        let item = &*(lparam.0 as *const DRAWITEMSTRUCT);
        if item.CtlType != ODT_MENU || item.itemData == 0 {
            return false;
        }
        draw_owner_item(item, &*(item.itemData as *const MenuItemVisual));
        true
    }

    unsafe fn add(&mut self, tip: &str) -> io::Result<()> {
        let mut data = notify_data(self.owner, self.icon, tip);
        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            return Err(io::Error::last_os_error());
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
        self.added = true;
        Ok(())
    }

    unsafe fn replace_icon(&mut self, percent: Option<f64>) -> io::Result<()> {
        let next = meter_icon(percent)?;
        let previous = std::mem::replace(&mut self.icon, next);
        let _ = DestroyIcon(previous);
        Ok(())
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        unsafe {
            if self.added {
                let data = notify_data(self.owner, self.icon, "");
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            }
            let _ = DestroyIcon(self.icon);
        }
    }
}

fn notify_data(owner: HWND, icon: HICON, tip: &str) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: owner,
        uID: ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: TRAY_CALLBACK,
        hIcon: icon,
        ..Default::default()
    };
    for (target, source) in data.szTip.iter_mut().take(127).zip(tip.encode_utf16()) {
        *target = source;
    }
    data
}

unsafe fn meter_icon(percent: Option<f64>) -> io::Result<HICON> {
    const WIDTH: usize = 16;
    const HEIGHT: usize = 16;
    const BYTES_PER_ROW: usize = 2;
    let mut xor = [0_u8; HEIGHT * BYTES_PER_ROW];
    let and = [0_u8; HEIGHT * BYTES_PER_ROW];
    let percent = percent.filter(|value| value.is_finite()).unwrap_or(0.0);
    let fill = ((percent.clamp(0.0, 100.0) / 100.0) * 12.0).round() as usize;
    for y in 1..15 {
        for x in 2..14 {
            let border = x == 2 || x == 13 || y == 1 || y == 14;
            let filled = y >= 14_usize.saturating_sub(fill);
            if border || filled {
                xor[y * BYTES_PER_ROW + x / 8] |= 1 << (7 - x % 8);
            }
        }
    }
    CreateIcon(
        None,
        WIDTH as i32,
        HEIGHT as i32,
        1,
        1,
        and.as_ptr(),
        xor.as_ptr(),
    )
    .map_err(|_| io::Error::last_os_error())
}

/// Recursively adds a validated native menu tree to the specified Win32 popup menu.
///
/// The `menu` must be a valid popup menu owned by the caller. Ownership of successfully connected
/// submenus is transferred to the `menu` , and submenus that failed to connect before this function
/// cleans them up.
unsafe fn populate_native_menu(
    menu: HMENU,
    entries: &[TrayMenuEntry],
    reset_credits_text: Option<&str>,
) -> Option<()> {
    add_info_banner(menu, crate::localization::APP_VERSION_LABEL)?;
    if let Some(text) = reset_credits_text {
        add_info_banner(menu, text)?;
    }
    separator(menu)?;
    append_entries(menu, entries)
}

unsafe fn populate_owner_draw_menu(
    menu: HMENU,
    entries: &[TrayMenuEntry],
    reset_credits_text: Option<&str>,
    render: &mut MenuRenderState,
) -> Option<()> {
    configure_owner_draw_menu(menu, render)?;
    add_owner_item(
        menu,
        0,
        crate::localization::APP_VERSION_LABEL,
        MenuItemKind::Info,
        false,
        true,
        None,
        render,
    )?;
    if let Some(text) = reset_credits_text {
        add_owner_item(menu, 0, text, MenuItemKind::Info, false, true, None, render)?;
    }
    add_owner_item(
        menu,
        0,
        "",
        MenuItemKind::Separator,
        false,
        true,
        None,
        render,
    )?;
    append_owner_entries(menu, entries, render)
}

unsafe fn configure_owner_draw_menu(menu: HMENU, render: &MenuRenderState) -> Option<()> {
    let info = MENUINFO {
        cbSize: std::mem::size_of::<MENUINFO>() as u32,
        fMask: MIM_BACKGROUND | MIM_STYLE,
        dwStyle: MNS_CHECKORBMP,
        hbrBack: render.background,
        ..Default::default()
    };
    SetMenuInfo(menu, &info).ok().map(|_| ())
}

unsafe fn append_owner_entries(
    menu: HMENU,
    entries: &[TrayMenuEntry],
    render: &mut MenuRenderState,
) -> Option<()> {
    for entry in entries {
        match entry {
            TrayMenuEntry::Command(command) => add_owner_item(
                menu,
                command.id,
                &command.label,
                MenuItemKind::Command,
                command.checked,
                false,
                None,
                render,
            )?,
            TrayMenuEntry::Submenu(submenu) => {
                let child = CreatePopupMenu().ok()?;
                if configure_owner_draw_menu(child, render).is_none()
                    || append_owner_entries(child, &submenu.entries, render).is_none()
                    || add_owner_item(
                        menu,
                        0,
                        &submenu.label,
                        MenuItemKind::Submenu,
                        false,
                        false,
                        Some(child),
                        render,
                    )
                    .is_none()
                {
                    let _ = DestroyMenu(child);
                    return None;
                }
            }
            TrayMenuEntry::Separator => add_owner_item(
                menu,
                0,
                "",
                MenuItemKind::Separator,
                false,
                true,
                None,
                render,
            )?,
        }
    }
    Some(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn add_owner_item(
    menu: HMENU,
    id: u16,
    text: &str,
    kind: MenuItemKind,
    checked: bool,
    disabled: bool,
    submenu: Option<HMENU>,
    render: &mut MenuRenderState,
) -> Option<()> {
    let glyph = match kind {
        MenuItemKind::Info => "\u{E946}",
        MenuItemKind::Submenu => "\u{E712}",
        MenuItemKind::Command => command_glyph(id, checked),
        MenuItemKind::Separator => "",
    };
    let mut visual = Box::pin(MenuItemVisual {
        text: text.encode_utf16().chain(Some(0)).collect(),
        kind,
        checked,
        disabled,
        palette: render.palette,
        dpi: render.dpi,
        rtl: render.rtl,
        glyph,
    });
    let state = if disabled {
        MFS_DISABLED | MFS_GRAYED
    } else if checked {
        MFS_CHECKED
    } else {
        Default::default()
    };
    let mut mask = MIIM_FTYPE | MIIM_ID | MIIM_STATE | MIIM_DATA | MIIM_STRING;
    if submenu.is_some() {
        mask |= MIIM_SUBMENU;
    }
    let info = MENUITEMINFOW {
        cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
        fMask: mask,
        fType: if kind == MenuItemKind::Separator {
            MFT_OWNERDRAW | windows::Win32::UI::WindowsAndMessaging::MFT_SEPARATOR
        } else {
            MFT_OWNERDRAW
        },
        fState: state,
        wID: u32::from(id),
        hSubMenu: submenu.unwrap_or_default(),
        dwItemData: (visual.as_ref().get_ref() as *const MenuItemVisual) as usize,
        dwTypeData: PWSTR(visual.as_mut().get_mut().text.as_mut_ptr()),
        cch: visual.text.len().saturating_sub(1) as u32,
        ..Default::default()
    };
    InsertMenuItemW(menu, u32::MAX, true, &info).ok()?;
    render.items.push(visual);
    Some(())
}

const fn command_glyph(id: u16, checked: bool) -> &'static str {
    if checked {
        return "\u{E73E}";
    }
    match id {
        crate::windows::MENU_REFRESH | crate::windows::MENU_AUTH_REFRESH => "\u{E72C}",
        crate::windows::MENU_MANAGE_USAGE_PROFILES | crate::windows::MENU_LOGIN => "\u{E77B}",
        crate::windows::MENU_DIAGNOSTICS => "\u{E9D9}",
        crate::windows::MENU_UPDATE_CHECK => "\u{E895}",
        crate::windows::MENU_EXIT => "\u{E8BB}",
        _ => "\u{E8B8}",
    }
}

unsafe fn draw_owner_item(item: &DRAWITEMSTRUCT, visual: &MenuItemVisual) {
    let rect = item.rcItem;
    let selected = has_item_state(item, ODS_SELECTED)
        && !has_item_state(item, ODS_DISABLED)
        && !has_item_state(item, ODS_GRAYED);
    fill_menu_rect(item.hDC, rect, visual.palette.background);
    if visual.kind == MenuItemKind::Separator {
        let inset = logical_to_physical(16, visual.dpi);
        let top = (rect.top + rect.bottom) / 2;
        fill_menu_rect(
            item.hDC,
            RECT {
                left: rect.left + inset,
                right: rect.right - inset,
                top,
                bottom: top + logical_to_physical(1, visual.dpi).max(1),
            },
            visual.palette.separator,
        );
        return;
    }
    if selected {
        let inset = logical_to_physical(4, visual.dpi);
        fill_menu_rect(
            item.hDC,
            RECT {
                left: rect.left + inset,
                right: rect.right - inset,
                top: rect.top + logical_to_physical(2, visual.dpi),
                bottom: rect.bottom - logical_to_physical(2, visual.dpi),
            },
            visual.palette.selection,
        );
    } else if visual.kind == MenuItemKind::Info {
        fill_menu_rect(item.hDC, rect, visual.palette.surface);
    }
    let icon_inset = logical_to_physical(12, visual.dpi);
    let text_inset = logical_to_physical(44, visual.dpi);
    let trailing = logical_to_physical(28, visual.dpi);
    let text_rect = if visual.rtl {
        RECT {
            left: rect.left + trailing,
            top: rect.top,
            right: rect.right - text_inset,
            bottom: rect.bottom,
        }
    } else {
        RECT {
            left: rect.left + text_inset,
            top: rect.top,
            right: rect.right - trailing,
            bottom: rect.bottom,
        }
    };
    let icon_rect = if visual.rtl {
        RECT {
            left: rect.right - icon_inset - logical_to_physical(20, visual.dpi),
            right: rect.right - icon_inset,
            top: rect.top,
            bottom: rect.bottom,
        }
    } else {
        RECT {
            left: rect.left + icon_inset,
            right: rect.left + icon_inset + logical_to_physical(20, visual.dpi),
            top: rect.top,
            bottom: rect.bottom,
        }
    };
    let disabled =
        visual.disabled || has_item_state(item, ODS_DISABLED) || has_item_state(item, ODS_GRAYED);
    draw_menu_glyph(
        item.hDC,
        visual.glyph,
        icon_rect,
        if visual.checked {
            visual.palette.accent
        } else if disabled {
            visual.palette.secondary_text
        } else {
            visual.palette.text
        },
        visual.dpi,
        false,
    );
    let mut label = visual.text[..visual.text.len().saturating_sub(1)].to_vec();
    draw_menu_label(
        item.hDC,
        &mut label,
        text_rect,
        if disabled {
            visual.palette.secondary_text
        } else {
            visual.palette.text
        },
        visual.dpi,
        visual.rtl,
    );
    if matches!(visual.kind, MenuItemKind::Submenu) {
        let arrow = if visual.rtl { "\u{E76B}" } else { "\u{E76C}" };
        let arrow_rect = if visual.rtl {
            RECT {
                left: rect.left + icon_inset,
                right: rect.left + icon_inset + trailing,
                top: rect.top,
                bottom: rect.bottom,
            }
        } else {
            RECT {
                left: rect.right - trailing,
                right: rect.right - icon_inset,
                top: rect.top,
                bottom: rect.bottom,
            }
        };
        draw_menu_glyph(
            item.hDC,
            arrow,
            arrow_rect,
            visual.palette.secondary_text,
            visual.dpi,
            visual.rtl,
        );
    }
}

fn has_item_state(item: &DRAWITEMSTRUCT, state: windows::Win32::UI::Controls::ODS_FLAGS) -> bool {
    item.itemState.0 & state.0 != 0
}

/// Measures the width of the translated string in the specified menu visual, including the
/// character-spacing and arrow padding.
///
/// The screen DC and temporary font are cleaned up within the call, and a conservative estimate is
/// used as a fallback if measurement fails.
unsafe fn measure_menu_width(visual: &MenuItemVisual) -> i32 {
    let scale = |value| logical_to_physical(value, visual.dpi);
    if visual.kind == MenuItemKind::Separator {
        return scale(220);
    }
    let text = &visual.text[..visual.text.len().saturating_sub(1)];
    let fallback = scale(menu_item_width(text.len()));
    let dc = GetDC(None);
    if dc.is_invalid() {
        return fallback;
    }
    let font = menu_font(13, visual.dpi, w!("Segoe UI"));
    if font.is_invalid() {
        let _ = ReleaseDC(None, dc);
        return fallback;
    }
    let previous = SelectObject(dc, HGDIOBJ(font.0));
    let mut size = windows::Win32::Foundation::SIZE::default();
    let measured = GetTextExtentPoint32W(dc, text, &mut size).as_bool();
    SelectObject(dc, previous);
    let _ = DeleteObject(HGDIOBJ(font.0));
    let _ = ReleaseDC(None, dc);
    if measured {
        (size.cx + scale(80)).clamp(scale(220), scale(520))
    } else {
        fallback
    }
}

unsafe fn fill_menu_rect(dc: windows::Win32::Graphics::Gdi::HDC, rect: RECT, color: u32) {
    let brush = CreateSolidBrush(COLORREF(color));
    FillRect(dc, &rect, brush);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn draw_menu_label(
    dc: windows::Win32::Graphics::Gdi::HDC,
    text: &mut [u16],
    mut rect: RECT,
    color: u32,
    dpi: u32,
    rtl: bool,
) {
    let font = menu_font(13, dpi, w!("Segoe UI"));
    let old_font = SelectObject(dc, HGDIOBJ(font.0));
    let _ = SetBkMode(dc, TRANSPARENT);
    let _ = SetTextColor(dc, COLORREF(color));
    let alignment = if rtl {
        DT_RIGHT | DT_RTLREADING
    } else {
        DT_LEFT
    };
    let _ = DrawTextW(
        dc,
        text,
        &mut rect,
        alignment | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    SelectObject(dc, old_font);
    let _ = DeleteObject(HGDIOBJ(font.0));
}

unsafe fn draw_menu_glyph(
    dc: windows::Win32::Graphics::Gdi::HDC,
    glyph: &str,
    mut rect: RECT,
    color: u32,
    dpi: u32,
    rtl: bool,
) {
    let font = menu_font(14, dpi, w!("Segoe MDL2 Assets"));
    let old_font = SelectObject(dc, HGDIOBJ(font.0));
    let _ = SetBkMode(dc, TRANSPARENT);
    let _ = SetTextColor(dc, COLORREF(color));
    let mut glyph: Vec<u16> = glyph.encode_utf16().collect();
    let alignment = if rtl {
        DT_RIGHT | DT_RTLREADING
    } else {
        DT_LEFT
    };
    let _ = DrawTextW(
        dc,
        &mut glyph,
        &mut rect,
        alignment | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
    );
    SelectObject(dc, old_font);
    let _ = DeleteObject(HGDIOBJ(font.0));
}

unsafe fn menu_font(size: i32, dpi: u32, face: PCWSTR) -> windows::Win32::Graphics::Gdi::HFONT {
    CreateFontW(
        -logical_to_physical(size, dpi),
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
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

unsafe fn menu_dpi(point: POINT) -> u32 {
    let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
    let mut dpi_x = 96_u32;
    let mut dpi_y = 96_u32;
    let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
    dpi_x.max(96)
}

unsafe fn append_entries(menu: HMENU, entries: &[TrayMenuEntry]) -> Option<()> {
    for entry in entries {
        match entry {
            TrayMenuEntry::Command(command) => {
                add(menu, command.id, &command.label, command.checked)?;
            }
            TrayMenuEntry::Submenu(submenu) => {
                add_submenu(menu, &submenu.label, &submenu.entries)?;
            }
            TrayMenuEntry::Separator => separator(menu)?,
        }
    }
    Some(())
}

unsafe fn add_submenu(parent: HMENU, text: &str, entries: &[TrayMenuEntry]) -> Option<()> {
    let submenu = CreatePopupMenu().ok()?;
    if append_entries(submenu, entries).is_none() {
        let _ = DestroyMenu(submenu);
        return None;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    if AppendMenuW(
        parent,
        MF_STRING | MF_POPUP,
        submenu.0 as usize,
        PCWSTR(wide.as_ptr()),
    )
    .is_err()
    {
        let _ = DestroyMenu(submenu);
        return None;
    }
    Some(())
}

unsafe fn add(menu: HMENU, id: u16, text: &str, checked: bool) -> Option<()> {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let flags = MF_STRING
        | if checked {
            MF_CHECKED
        } else {
            Default::default()
        };
    AppendMenuW(menu, flags, usize::from(id), PCWSTR(wide.as_ptr()))
        .ok()
        .map(|_| ())
}

unsafe fn separator(menu: HMENU) -> Option<()> {
    AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())
        .ok()
        .map(|_| ())
}

/// Adds an information banner item to the menu that is not clickable.
///
/// Uses 0 as the command identifier, so no action occurs when selected.
unsafe fn add_info_banner(menu: HMENU, text: &str) -> Option<()> {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    AppendMenuW(
        menu,
        MF_STRING | MF_DISABLED | MF_GRAYED,
        0,
        PCWSTR(wide.as_ptr()),
    )
    .ok()
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    use super::CoalescingWorker;

    #[test]
    fn native_menu_measures_localized_labels_and_renders_native_items() {
        use super::*;
        for light in [true, false] {
            for rtl in [false, true] {
                // SAFETY: The menu and rendering data are owned by this test alone. It does not
                // invoke any UI commands.
                unsafe {
                    let menu = CreatePopupMenu().unwrap();
                    let mut render = MenuRenderState::new(light, 96, rtl);
                    populate_owner_draw_menu(menu, &[], Some("Credits: 10"), &mut render).unwrap();
                    assert_eq!(
                        String::from_utf16_lossy(&render.items[0].text).trim_end_matches('\0'),
                        format!("CodexPeek v{}", env!("CARGO_PKG_VERSION"))
                    );
                    assert!(render.items[0].disabled);
                    for (index, (text, kind, checked)) in [
                        ("새로 고침", MenuItemKind::Command, false),
                        ("사용량 프로필", MenuItemKind::Submenu, false),
                        ("", MenuItemKind::Separator, false),
                        ("남은 사용량 표시", MenuItemKind::Command, true),
                        ("시작 시 자동 실행", MenuItemKind::Command, false),
                        ("", MenuItemKind::Separator, false),
                        ("안전 진단", MenuItemKind::Command, false),
                        ("종료", MenuItemKind::Command, false),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        add_owner_item(
                            menu,
                            100 + index as u16,
                            text,
                            kind,
                            checked,
                            kind == MenuItemKind::Separator,
                            None,
                            &mut render,
                        )
                        .unwrap();
                    }
                    let width = render
                        .items
                        .iter()
                        .map(|item| measure_menu_width(item))
                        .max()
                        .unwrap();
                    let height = render
                        .items
                        .iter()
                        .map(|item| menu_item_height(item.kind))
                        .sum();
                    crate::windows::test_render::surface(
                        &format!("menu-{light}-{rtl}"),
                        width,
                        height,
                        |dc| {
                            let mut top = 0;
                            for (index, item) in render.items.iter().enumerate() {
                                let height = menu_item_height(item.kind);
                                let draw = DRAWITEMSTRUCT {
                                    CtlType: ODT_MENU,
                                    hDC: dc,
                                    itemState: if index == 0 {
                                        ODS_SELECTED
                                    } else {
                                        Default::default()
                                    },
                                    rcItem: RECT {
                                        left: 0,
                                        top,
                                        right: width,
                                        bottom: top + height,
                                    },
                                    ..Default::default()
                                };
                                draw_owner_item(&draw, item);
                                top += height;
                            }
                        },
                    );
                    DestroyMenu(menu).unwrap();
                }
            }
        }
    }

    #[test]
    fn tray_worker_submission_never_waits_for_a_blocked_shell_call() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (handled_tx, handled_rx) = mpsc::channel();
        let worker = CoalescingWorker::spawn(0_u32, move || {
            move |value| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                handled_tx.send(value).unwrap();
            }
        })
        .unwrap();

        let delayed_release = release_tx.clone();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            delayed_release.send(()).unwrap();
        });
        let started = Instant::now();
        worker.submit(1);
        assert!(started.elapsed() < Duration::from_millis(100));
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        release.join().unwrap();
        assert_eq!(handled_rx.recv_timeout(Duration::from_secs(1)), Ok(1));

        worker.submit(2);
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        release_tx.send(()).unwrap();
        assert_eq!(handled_rx.recv_timeout(Duration::from_secs(1)), Ok(2));
    }

    #[test]
    fn tray_worker_shutdown_acknowledges_only_after_the_active_shell_call_returns() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = CoalescingWorker::spawn(0_u32, move || {
            move |_| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            }
        })
        .unwrap();

        worker.submit(1);
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let shutdown = worker.begin_shutdown();
        assert!(shutdown.recv_timeout(Duration::from_millis(50)).is_err());

        release_tx.send(()).unwrap();
        shutdown.recv_timeout(Duration::from_secs(1)).unwrap();
    }
}
