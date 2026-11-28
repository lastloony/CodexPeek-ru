//! Windows app tray icon and menu implementation.

#[cfg(windows)]
mod platform;

#[cfg(windows)]
pub(crate) use platform::{AsyncTrayIcon, TrayIcon, TRAY_CALLBACK};

use crate::{Language, LanguagePreference, StartupView, TaskbarDisplayMode};

use super::{
    menu_action, UiAction, UiSettings, MENU_AUTH_REFRESH, MENU_AUTOSTART, MENU_AUTO_AUTH_REFRESH,
    MENU_DIAGNOSTICS, MENU_EXIT, MENU_INTERVAL_1, MENU_INTERVAL_10, MENU_INTERVAL_15,
    MENU_INTERVAL_30, MENU_INTERVAL_5, MENU_LANGUAGE_ARABIC, MENU_LANGUAGE_AUTO,
    MENU_LANGUAGE_ENGLISH, MENU_LANGUAGE_FRENCH, MENU_LANGUAGE_GERMAN, MENU_LANGUAGE_HINDI,
    MENU_LANGUAGE_INDONESIAN, MENU_LANGUAGE_JAPANESE, MENU_LANGUAGE_KOREAN,
    MENU_LANGUAGE_PORTUGUESE_BRAZIL, MENU_LANGUAGE_RUSSIAN, MENU_LANGUAGE_SPANISH,
    MENU_LANGUAGE_TURKISH, MENU_LANGUAGE_VIETNAMESE, MENU_LOGIN, MENU_MANAGE_USAGE_PROFILES,
    MENU_REFRESH, MENU_SHOW_REMAINING, MENU_STARTUP_TRAY, MENU_STARTUP_WIDGET, MENU_TASKBAR_ALL,
    MENU_TASKBAR_PRIMARY, MENU_UPDATE_CHECK, MENU_USAGE_FORECAST_CLEAR_HISTORY,
    MENU_USAGE_FORECAST_TOGGLE, MENU_WIDGET_VISIBLE,
};

const PROFILE_COMMAND_START: u16 = 1000;
const PROFILE_COMMAND_END: u16 = 1007;

/// A pure item model to display in the tray menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayMenuEntry {
    /// A selectable command item.
    Command(TrayMenuCommand),
    /// A submenu to display below it.
    Submenu(TraySubmenu),
    /// A separator to divide menu sections.
    Separator,
}

/// A struct representing the display information for a submenu to be connected to the Win32 popup
/// menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraySubmenu {
    /// The localized string to display in the top-level menu.
    pub label: String,
    /// Displays menu items in order within the submenu.
    pub entries: Vec<TrayMenuEntry>,
}

/// Defines the display information for command items to be added to the Win32 menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayMenuCommand {
    /// Identifies the platform menu command ID.
    pub id: u16,
    /// Specifies the localized string to display to the user.
    pub label: String,
    /// Indicates whether a menu item is checked.
    pub checked: bool,
}

/// Represents the menu tree and a fixed-format action mapping for a previously opened tray popup.
///
/// The `TrayMenuModel` must be created and maintained until the popup is closed, and cannot be
/// recreated with runtime settings that can be changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayMenuModel {
    /// Displays a complete menu tree within the Win32 popup menu.
    pub entries: Vec<TrayMenuEntry>,
    actions: Vec<(u16, UiAction)>,
}

impl TrayMenuModel {
    /// Transforms the command ID returned by the popup menu into an action at the time the model is
    /// created.
    ///
    /// If an unknown identifier is encountered, `None` is returned. The profile list mapping for
    /// this model does not change even if it is subsequently modified.
    pub fn action(&self, id: u16) -> Option<UiAction> {
        self.actions
            .iter()
            .find_map(|(candidate, action)| (*candidate == id).then(|| action.clone()))
    }
}

/// Returns the menu items in order, corresponding to the current settings.
pub fn tray_menu_entries(settings: &UiSettings) -> Vec<TrayMenuEntry> {
    tray_menu_model(settings).entries
}

/// Creates the menu tree and command mapping for a popup with the current settings.
///
/// Profile selection commands are linked sequentially in an eight-character range `1000..=1007` .
/// The returned model must be retained until the `TrackPopupMenu` ends.
pub fn tray_menu_model(settings: &UiSettings) -> TrayMenuModel {
    let language = settings.resolved_language;
    let mut entries = Vec::new();
    let mut actions = Vec::new();
    let mut profile_entries = Vec::new();
    for (offset, profile) in settings.usage_profiles.iter().take(8).enumerate() {
        let id = PROFILE_COMMAND_START + u16::try_from(offset).expect("profile offset is bounded");
        debug_assert!(id <= PROFILE_COMMAND_END);
        push_command(
            &mut profile_entries,
            id,
            profile_menu_label(&profile.label, &profile.summary),
            profile.selected,
        );
        actions.push((id, UiAction::SelectUsageProfile(profile.id)));
    }
    push_command(
        &mut profile_entries,
        MENU_MANAGE_USAGE_PROFILES,
        crate::localized_text(crate::LocalizationKey::MenuManageUsageProfiles, language),
        false,
    );
    if settings.login_required {
        profile_entries.push(TrayMenuEntry::Separator);
        push_command(
            &mut profile_entries,
            MENU_LOGIN,
            crate::localized_text(crate::LocalizationKey::MenuLogin, language),
            false,
        );
    }
    push_submenu(
        &mut entries,
        crate::localized_text(crate::LocalizationKey::MenuUsageProfiles, language),
        profile_entries,
    );

    let mut refresh_entries = Vec::new();
    push_command(
        &mut refresh_entries,
        MENU_REFRESH,
        crate::localized_text(crate::LocalizationKey::MenuRefreshNow, language),
        false,
    );
    for (id, minutes) in [
        (MENU_INTERVAL_1, 1),
        (MENU_INTERVAL_5, 5),
        (MENU_INTERVAL_10, 10),
        (MENU_INTERVAL_15, 15),
        (MENU_INTERVAL_30, 30),
    ] {
        push_command(
            &mut refresh_entries,
            id,
            crate::localization::localized_refresh_interval_choice_text(minutes, language),
            settings.refresh_interval_minutes == minutes,
        );
    }
    refresh_entries.push(TrayMenuEntry::Separator);
    if !settings.login_required {
        push_command(
            &mut refresh_entries,
            MENU_AUTH_REFRESH,
            crate::localized_text(crate::LocalizationKey::MenuAuthRefreshNow, language),
            false,
        );
    }
    push_command(
        &mut refresh_entries,
        MENU_AUTO_AUTH_REFRESH,
        crate::localized_text(crate::LocalizationKey::MenuAuthRefresh, language),
        settings.auto_auth_refresh,
    );
    push_submenu(
        &mut entries,
        crate::localized_text(crate::LocalizationKey::MenuRefresh, language),
        refresh_entries,
    );

    let mut settings_entries = Vec::new();
    let widget_key = if settings.widget_visible {
        crate::LocalizationKey::MenuHideWidget
    } else {
        crate::LocalizationKey::MenuShowWidget
    };
    push_command(
        &mut settings_entries,
        MENU_WIDGET_VISIBLE,
        crate::localized_text(widget_key, language),
        settings.widget_visible,
    );
    let mut widget_placement_entries = Vec::new();
    push_command(
        &mut widget_placement_entries,
        MENU_TASKBAR_ALL,
        crate::localized_text(crate::LocalizationKey::MenuTaskbarAllChoice, language),
        settings.taskbar_display_mode == TaskbarDisplayMode::All,
    );
    push_command(
        &mut widget_placement_entries,
        MENU_TASKBAR_PRIMARY,
        crate::localized_text(crate::LocalizationKey::MenuTaskbarPrimaryChoice, language),
        settings.taskbar_display_mode == TaskbarDisplayMode::Primary,
    );
    push_submenu(
        &mut settings_entries,
        crate::localized_text(crate::LocalizationKey::MenuWidgetPlacement, language),
        widget_placement_entries,
    );
    push_command(
        &mut settings_entries,
        MENU_SHOW_REMAINING,
        usage_mode_menu_text(settings.show_remaining_percent, language),
        false,
    );
    let mut forecast_entries = Vec::new();
    push_command(
        &mut forecast_entries,
        MENU_USAGE_FORECAST_TOGGLE,
        crate::localized_text(crate::LocalizationKey::MenuUsageForecastToggle, language),
        settings.usage_forecast_enabled,
    );
    push_command(
        &mut forecast_entries,
        MENU_USAGE_FORECAST_CLEAR_HISTORY,
        crate::localized_text(
            crate::LocalizationKey::MenuUsageForecastClearHistory,
            language,
        ),
        false,
    );
    push_submenu(
        &mut settings_entries,
        crate::localized_text(crate::LocalizationKey::MenuUsageForecast, language),
        forecast_entries,
    );
    settings_entries.push(TrayMenuEntry::Separator);
    push_command(
        &mut settings_entries,
        MENU_AUTOSTART,
        crate::localized_text(crate::LocalizationKey::MenuAutostart, language),
        settings.start_with_windows,
    );
    let mut startup_view_entries = Vec::new();
    push_command(
        &mut startup_view_entries,
        MENU_STARTUP_WIDGET,
        crate::localized_text(crate::LocalizationKey::MenuStartupWidget, language),
        settings.startup_view == StartupView::Widget,
    );
    push_command(
        &mut startup_view_entries,
        MENU_STARTUP_TRAY,
        crate::localized_text(crate::LocalizationKey::MenuStartupTrayOnly, language),
        settings.startup_view == StartupView::TrayOnly,
    );
    push_submenu(
        &mut settings_entries,
        crate::localized_text(crate::LocalizationKey::MenuStartupView, language),
        startup_view_entries,
    );
    let mut language_entries = Vec::new();
    push_command(
        &mut language_entries,
        MENU_LANGUAGE_AUTO,
        crate::localized_text(
            crate::LocalizationKey::MenuLanguageAutomaticChoice,
            language,
        ),
        settings.language == LanguagePreference::Auto,
    );
    for (id, preference) in LANGUAGE_MENU_OPTIONS {
        push_command(
            &mut language_entries,
            *id,
            language_menu_choice_label(*preference, language),
            settings.language == *preference,
        );
    }
    push_submenu(
        &mut settings_entries,
        crate::localized_text(crate::LocalizationKey::MenuLanguage, language),
        language_entries,
    );
    push_submenu(
        &mut entries,
        crate::localized_text(crate::LocalizationKey::MenuSettings, language),
        settings_entries,
    );
    entries.push(TrayMenuEntry::Separator);
    push_command(
        &mut entries,
        MENU_DIAGNOSTICS,
        crate::localized_text(crate::LocalizationKey::MenuDiagnostics, language),
        false,
    );
    push_command(
        &mut entries,
        MENU_UPDATE_CHECK,
        update_menu_text(settings.update_status, language),
        false,
    );
    entries.push(TrayMenuEntry::Separator);
    push_command(
        &mut entries,
        MENU_EXIT,
        crate::localized_text(crate::LocalizationKey::MenuExit, language),
        false,
    );
    collect_static_actions(&entries, &mut actions);
    TrayMenuModel { entries, actions }
}

fn profile_menu_label(label: &str, summary: &str) -> String {
    if summary.is_empty() {
        label.to_string()
    } else {
        format!("{label}    {summary}")
    }
}

fn collect_static_actions(entries: &[TrayMenuEntry], actions: &mut Vec<(u16, UiAction)>) {
    for entry in entries {
        match entry {
            TrayMenuEntry::Command(command) => {
                if let Some(action) = menu_action(command.id) {
                    actions.push((command.id, action));
                }
            }
            TrayMenuEntry::Submenu(submenu) => collect_static_actions(&submenu.entries, actions),
            TrayMenuEntry::Separator => {}
        }
    }
}

fn push_command(
    entries: &mut Vec<TrayMenuEntry>,
    id: u16,
    label: impl Into<String>,
    checked: bool,
) {
    entries.push(TrayMenuEntry::Command(TrayMenuCommand {
        id,
        label: label.into(),
        checked,
    }));
}

fn push_submenu(
    entries: &mut Vec<TrayMenuEntry>,
    label: impl Into<String>,
    submenu_entries: Vec<TrayMenuEntry>,
) {
    entries.push(TrayMenuEntry::Submenu(TraySubmenu {
        label: label.into(),
        entries: submenu_entries,
    }));
}

/// Returns the tray menu text corresponding to the update check status.
pub fn update_menu_text(
    status: crate::UpdatePresentationStatus,
    language: crate::Language,
) -> &'static str {
    let key = match status {
        crate::UpdatePresentationStatus::Idle => crate::LocalizationKey::MenuUpdateCheck,
        crate::UpdatePresentationStatus::Checking => crate::LocalizationKey::UpdateChecking,
        crate::UpdatePresentationStatus::Available => crate::LocalizationKey::UpdateAvailable,
        crate::UpdatePresentationStatus::Current => crate::LocalizationKey::UpdateCurrent,
        crate::UpdatePresentationStatus::Failed => crate::LocalizationKey::UpdateFailed,
        crate::UpdatePresentationStatus::Downloading => crate::LocalizationKey::UpdateDownloading,
        crate::UpdatePresentationStatus::Installing => crate::LocalizationKey::UpdateInstalling,
    };
    crate::localized_text(key, language)
}

fn usage_mode_menu_text(show_remaining: bool, language: crate::Language) -> &'static str {
    let key = if show_remaining {
        crate::LocalizationKey::MenuShowWeekly
    } else {
        crate::LocalizationKey::MenuShowRemaining
    };
    crate::localized_text(key, language)
}

/// Returns the text for the language selection menu item.
///
/// Each language name is always displayed as the language's unique name (endonym), regardless of
/// the current UI language. For example, the Korean item is displayed as "Korean" even in English
/// mode, and the English item is displayed as "English" even in Korean mode. This allows users who
/// cannot read the current UI language to find and switch to their own language item.
///
/// Prefixes ("Language:" / "Language:") and the "Auto" string follow the current UI language.
///
/// `option` is the language setting represented by the menu item, and `resolved` is the currently
/// applied UI language. Returns the resulting menu text.
pub fn language_menu_label(option: LanguagePreference, resolved: Language) -> String {
    match option {
        LanguagePreference::Auto => auto_language_menu_label(resolved).to_string(),
        LanguagePreference::Korean => language_menu_endonym_label(resolved, "한국어"),
        LanguagePreference::English => language_menu_endonym_label(resolved, "English"),
        LanguagePreference::Spanish => language_menu_endonym_label(resolved, "Español"),
        LanguagePreference::PortugueseBrazil => {
            language_menu_endonym_label(resolved, "Português (Brasil)")
        }
        LanguagePreference::Indonesian => language_menu_endonym_label(resolved, "Bahasa Indonesia"),
        LanguagePreference::Japanese => language_menu_endonym_label(resolved, "日本語"),
        LanguagePreference::Hindi => language_menu_endonym_label(resolved, "हिन्दी"),
        LanguagePreference::German => language_menu_endonym_label(resolved, "Deutsch"),
        LanguagePreference::French => language_menu_endonym_label(resolved, "Français"),
        LanguagePreference::Vietnamese => language_menu_endonym_label(resolved, "Tiếng Việt"),
        LanguagePreference::Turkish => language_menu_endonym_label(resolved, "Türkçe"),
        LanguagePreference::Arabic => language_menu_endonym_label(resolved, "العربية"),
        LanguagePreference::Russian => language_menu_endonym_label(resolved, "Русский"),
    }
}

fn language_menu_choice_label(option: LanguagePreference, resolved: Language) -> &'static str {
    match option {
        LanguagePreference::Auto => crate::localized_text(
            crate::LocalizationKey::MenuLanguageAutomaticChoice,
            resolved,
        ),
        LanguagePreference::Korean => "한국어",
        LanguagePreference::English => "English",
        LanguagePreference::Spanish => "Español",
        LanguagePreference::PortugueseBrazil => "Português (Brasil)",
        LanguagePreference::Indonesian => "Bahasa Indonesia",
        LanguagePreference::Japanese => "日本語",
        LanguagePreference::Hindi => "हिन्दी",
        LanguagePreference::German => "Deutsch",
        LanguagePreference::French => "Français",
        LanguagePreference::Vietnamese => "Tiếng Việt",
        LanguagePreference::Turkish => "Türkçe",
        LanguagePreference::Arabic => "العربية",
        LanguagePreference::Russian => "Русский",
    }
}

const LANGUAGE_MENU_OPTIONS: &[(u16, LanguagePreference)] = &[
    (MENU_LANGUAGE_KOREAN, LanguagePreference::Korean),
    (MENU_LANGUAGE_ENGLISH, LanguagePreference::English),
    (MENU_LANGUAGE_SPANISH, LanguagePreference::Spanish),
    (
        MENU_LANGUAGE_PORTUGUESE_BRAZIL,
        LanguagePreference::PortugueseBrazil,
    ),
    (MENU_LANGUAGE_INDONESIAN, LanguagePreference::Indonesian),
    (MENU_LANGUAGE_JAPANESE, LanguagePreference::Japanese),
    (MENU_LANGUAGE_HINDI, LanguagePreference::Hindi),
    (MENU_LANGUAGE_GERMAN, LanguagePreference::German),
    (MENU_LANGUAGE_FRENCH, LanguagePreference::French),
    (MENU_LANGUAGE_VIETNAMESE, LanguagePreference::Vietnamese),
    (MENU_LANGUAGE_TURKISH, LanguagePreference::Turkish),
    (MENU_LANGUAGE_ARABIC, LanguagePreference::Arabic),
    (MENU_LANGUAGE_RUSSIAN, LanguagePreference::Russian),
];

fn auto_language_menu_label(resolved: Language) -> &'static str {
    match resolved {
        Language::Korean => "언어: 자동",
        Language::English => "Language: automatic",
        Language::Spanish => "Idioma: automático",
        Language::PortugueseBrazil => "Idioma: automático",
        Language::Indonesian => "Bahasa: otomatis",
        Language::Japanese => "言語: 自動",
        Language::Hindi => "भाषा: स्वतः",
        Language::German => "Sprache: automatisch",
        Language::French => "Langue : automatique",
        Language::Vietnamese => "Ngôn ngữ: tự động",
        Language::Turkish => "Dil: otomatik",
        Language::Arabic => "اللغة: تلقائي",
        Language::Russian => "Язык: автоматически",
    }
}

fn language_menu_endonym_label(resolved: Language, endonym: &'static str) -> String {
    format!("{} {endonym}", language_menu_prefix(resolved))
}

fn language_menu_prefix(resolved: Language) -> &'static str {
    match resolved {
        Language::Korean => "언어:",
        Language::English => "Language:",
        Language::Spanish | Language::PortugueseBrazil => "Idioma:",
        Language::Indonesian => "Bahasa:",
        Language::Japanese => "言語:",
        Language::Hindi => "भाषा:",
        Language::German => "Sprache:",
        Language::French => "Langue :",
        Language::Vietnamese => "Ngôn ngữ:",
        Language::Turkish => "Dil:",
        Language::Arabic => "اللغة:",
        Language::Russian => "Язык:",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        language_menu_label, tray_menu_entries, usage_mode_menu_text, TrayMenuEntry,
        LANGUAGE_MENU_OPTIONS,
    };
    use crate::windows::{
        UiSettings, UsageProfileView, MENU_LANGUAGE_ARABIC, MENU_LANGUAGE_AUTO,
        MENU_LANGUAGE_ENGLISH, MENU_LANGUAGE_FRENCH, MENU_LANGUAGE_GERMAN, MENU_LANGUAGE_HINDI,
        MENU_LANGUAGE_INDONESIAN, MENU_LANGUAGE_JAPANESE, MENU_LANGUAGE_KOREAN,
        MENU_LANGUAGE_PORTUGUESE_BRAZIL, MENU_LANGUAGE_RUSSIAN, MENU_LANGUAGE_SPANISH,
        MENU_LANGUAGE_TURKISH, MENU_LANGUAGE_VIETNAMESE,
    };
    use crate::{
        Language, LanguagePreference, StartupView, TaskbarDisplayMode, UpdatePresentationStatus,
        UsageProfileId,
    };

    #[test]
    fn usage_mode_menu_describes_the_available_switch() {
        assert_eq!(
            usage_mode_menu_text(false, Language::Korean),
            "남은 사용량으로 표시"
        );
        assert_eq!(
            usage_mode_menu_text(true, Language::Korean),
            "주간 사용량 표시"
        );
        assert_eq!(
            usage_mode_menu_text(false, Language::English),
            "Show remaining usage"
        );
        assert_eq!(
            usage_mode_menu_text(true, Language::English),
            "Show weekly usage"
        );
    }

    #[test]
    fn language_menu_options_include_all_preferences_once_in_order() {
        let settings = tray_settings(LanguagePreference::Turkish, Language::English);
        let commands = language_commands(&settings);
        let expected = expected_language_options();

        assert_eq!(
            LANGUAGE_MENU_OPTIONS,
            &expected[1..],
            "Auto stays separate and concrete language order stays stable"
        );
        assert_eq!(
            commands.iter().map(|command| command.0).collect::<Vec<_>>(),
            expected.iter().map(|option| option.0).collect::<Vec<_>>()
        );
        assert_eq!(
            commands
                .iter()
                .map(|command| command.1.as_str())
                .collect::<Vec<_>>(),
            [
                "Automatic",
                "한국어",
                "English",
                "Español",
                "Português (Brasil)",
                "Bahasa Indonesia",
                "日本語",
                "हिन्दी",
                "Deutsch",
                "Français",
                "Tiếng Việt",
                "Türkçe",
                "العربية",
                "Русский",
            ]
        );
        assert_eq!(
            commands
                .iter()
                .filter_map(|command| command.2.then_some(command.0))
                .collect::<Vec<_>>(),
            vec![MENU_LANGUAGE_TURKISH]
        );
    }

    #[test]
    fn language_menu_check_state_follows_each_preference() {
        for (id, preference) in expected_language_options() {
            let settings = tray_settings(preference, Language::Korean);
            let checked = language_commands(&settings)
                .into_iter()
                .filter_map(|command| command.2.then_some(command.0))
                .collect::<Vec<_>>();

            assert_eq!(checked, vec![id], "{preference:?}");
        }
    }

    #[test]
    fn auto_language_menu_label_uses_the_resolved_language() {
        let cases = [
            (Language::Korean, "언어: 자동"),
            (Language::English, "Language: automatic"),
            (Language::Spanish, "Idioma: automático"),
            (Language::PortugueseBrazil, "Idioma: automático"),
            (Language::Indonesian, "Bahasa: otomatis"),
            (Language::Japanese, "言語: 自動"),
            (Language::Hindi, "भाषा: स्वतः"),
            (Language::German, "Sprache: automatisch"),
            (Language::French, "Langue : automatique"),
            (Language::Vietnamese, "Ngôn ngữ: tự động"),
            (Language::Turkish, "Dil: otomatik"),
            (Language::Arabic, "اللغة: تلقائي"),
            (Language::Russian, "Язык: автоматически"),
        ];

        for (language, expected) in cases {
            assert_eq!(
                language_menu_label(LanguagePreference::Auto, language),
                expected,
                "{language:?}"
            );
        }
    }

    fn expected_language_options() -> [(u16, LanguagePreference); 14] {
        [
            (MENU_LANGUAGE_AUTO, LanguagePreference::Auto),
            (MENU_LANGUAGE_KOREAN, LanguagePreference::Korean),
            (MENU_LANGUAGE_ENGLISH, LanguagePreference::English),
            (MENU_LANGUAGE_SPANISH, LanguagePreference::Spanish),
            (
                MENU_LANGUAGE_PORTUGUESE_BRAZIL,
                LanguagePreference::PortugueseBrazil,
            ),
            (MENU_LANGUAGE_INDONESIAN, LanguagePreference::Indonesian),
            (MENU_LANGUAGE_JAPANESE, LanguagePreference::Japanese),
            (MENU_LANGUAGE_HINDI, LanguagePreference::Hindi),
            (MENU_LANGUAGE_GERMAN, LanguagePreference::German),
            (MENU_LANGUAGE_FRENCH, LanguagePreference::French),
            (MENU_LANGUAGE_VIETNAMESE, LanguagePreference::Vietnamese),
            (MENU_LANGUAGE_TURKISH, LanguagePreference::Turkish),
            (MENU_LANGUAGE_ARABIC, LanguagePreference::Arabic),
            (MENU_LANGUAGE_RUSSIAN, LanguagePreference::Russian),
        ]
    }

    fn tray_settings(language: LanguagePreference, resolved_language: Language) -> UiSettings {
        UiSettings {
            widget_visible: true,
            refresh_interval_minutes: 15,
            start_with_windows: false,
            startup_view: StartupView::Widget,
            auto_auth_refresh: false,
            language,
            resolved_language,
            taskbar_offset: 0,
            taskbar_display_mode: TaskbarDisplayMode::All,
            update_status: UpdatePresentationStatus::Idle,
            show_remaining_percent: false,
            usage_forecast_enabled: true,
            login_required: false,
            usage_profiles: vec![UsageProfileView {
                account_email: None,
                id: UsageProfileId::System,
                label: crate::localized_text(
                    crate::LocalizationKey::UsageProfileSystem,
                    resolved_language,
                )
                .to_string(),
                summary: crate::localized_text(
                    crate::LocalizationKey::UsageProfileDisplayed,
                    resolved_language,
                )
                .to_string(),
                details: String::new(),
                selected: true,
                login_required: false,
                used_percent: None,
                usage_status: None,
                managed: false,
            }],
            usage_profile_mutation_pending: false,
        }
    }

    fn language_commands(settings: &UiSettings) -> Vec<(u16, String, bool)> {
        let ids = expected_language_options()
            .into_iter()
            .map(|option| option.0)
            .collect::<Vec<_>>();

        fn collect(
            entries: &[TrayMenuEntry],
            ids: &[u16],
            commands: &mut Vec<(u16, String, bool)>,
        ) {
            for entry in entries {
                match entry {
                    TrayMenuEntry::Command(command) if ids.contains(&command.id) => {
                        commands.push((command.id, command.label.clone(), command.checked));
                    }
                    TrayMenuEntry::Submenu(submenu) => {
                        collect(&submenu.entries, ids, commands);
                    }
                    _ => {}
                }
            }
        }

        let entries = tray_menu_entries(settings);
        let mut commands = Vec::new();
        collect(&entries, &ids, &mut commands);
        commands
    }
}
