use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::profiles::UsageProfileCatalog;

const SCHEMA_VERSION: u32 = 2;
const MAX_LOGICAL_COORDINATE: i32 = 2_000_000;
const SETTINGS_DIRECTORY: &str = "CodexPeek";
const LEGACY_SETTINGS_DIRECTORY: &str = "CodexUsageMonitor";
static FILE_NONCE: AtomicU64 = AtomicU64::new(0);
static SETTINGS_GATES: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();

/// Determines the CodexPeek data root under the operating system settings directory and migrates
/// the legacy root.
///
/// The `config_dir` is the user-provided configuration directory provided by the operating system.
/// If a new root does not exist and only the legacy `CodexUsageMonitor` directory exists, the
/// directory itself is atomically moved within the same parent directory. If a new root already
/// exists, it is not overwritten or merged, and in case of a move failure, the legacy root is
/// returned to preserve existing data. The contents of authentication files are not opened or
/// copied.
fn resolve_settings_root(config_dir: &Path) -> PathBuf {
    let current = config_dir.join(SETTINGS_DIRECTORY);
    if fs::symlink_metadata(&current).is_ok() {
        return current;
    }

    let legacy = config_dir.join(LEGACY_SETTINGS_DIRECTORY);
    let legacy_is_directory = fs::symlink_metadata(&legacy)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false);
    if !legacy_is_directory {
        return current;
    }

    match fs::rename(&legacy, &current) {
        Ok(()) => current,
        Err(_) if fs::symlink_metadata(&current).is_ok() => current,
        Err(_) => legacy,
    }
}

/// Represents the default screen to be displayed upon startup.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupView {
    /// Displays the widget directly.
    Widget,
    /// Displays only the tray icon.
    TrayOnly,
}

/// Represents the user's preferred language setting.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguagePreference {
    /// Sets the language to match the operating system language.
    Auto,
    /// Sets the language to Korean.
    Korean,
    /// Sets the language to English.
    English,
    /// Sets the language to Spanish.
    Spanish,
    /// Sets the language to Brazilian Portuguese.
    PortugueseBrazil,
    /// Displays in Indonesian.
    Indonesian,
    /// Displays in Japanese.
    Japanese,
    /// Displays in Hindi.
    Hindi,
    /// Displays in German.
    German,
    /// Displays in French.
    French,
    /// Displays in Vietnamese.
    Vietnamese,
    /// Displays in Turkish.
    Turkish,
    /// Displays in Arabic.
    Arabic,
    /// Displays in Russian.
    Russian,
}

/// The range to display the taskbar widget on multiple monitors.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskbarDisplayMode {
    /// Displays on the taskbar of all available monitors.
    #[default]
    All,
    /// Displays on the taskbar of the Windows primary monitor only.
    Primary,
}

/// A persistent user settings structure.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Settings {
    /// The configuration file schema version.
    pub schema_version: u32,
    /// The automatic refresh interval in minutes.
    pub refresh_interval_minutes: u32,
    /// Whether the widget is visible.
    pub widget_visible: bool,
    /// The logical pixel offset to apply to the taskbar.
    pub taskbar_offset: i32,
    /// The range to display the taskbar widget on multiple monitors.
    #[serde(default)]
    pub taskbar_display_mode: TaskbarDisplayMode,
    /// Whether to start when Windows is logged in.
    pub start_with_windows: bool,
    /// The screen to display on startup.
    pub startup_view: StartupView,
    /// Whether to allow automatic authentication refresh.
    pub auto_auth_refresh: bool,
    /// User language preference selection.
    #[serde(default = "saved_language_fallback")]
    pub language: LanguagePreference,
    /// The UNIX epoch seconds since the last update check.
    pub last_update_check_unix: Option<u64>,
    /// The release version dismissed from the automatic update notification.
    ///
    /// This version rejects if a field is missing to maintain compatibility with the previous
    /// schema version 2 configuration file. Values are used only for suppression comparison, and do
    /// not match invalid strings.
    #[serde(default)]
    pub dismissed_update_version: Option<String>,
    /// The version of the application that last displayed an unofficial build warning.
    #[serde(default)]
    pub unofficial_build_warning_version: Option<String>,
    /// Indicates whether to display the remaining percentage of the limit for the widget.
    ///
    /// `false` displays usage, and `true` displays the remaining limit as a large number.
    #[serde(default = "default_show_remaining_percent")]
    pub show_remaining_percent: bool,
    /// Enables the activation of usage forecast recording and display.
    #[serde(default = "default_usage_forecast_enabled")]
    pub usage_forecast_enabled: bool,
    /// The list of usage profiles to query and the current selection state.
    pub usage_profiles: UsageProfileCatalog,
}

#[derive(Deserialize)]
struct SettingsEnvelope {
    schema_version: u32,
}

#[derive(Deserialize)]
struct LegacySettingsV1 {
    schema_version: u32,
    refresh_interval_minutes: u32,
    widget_visible: bool,
    taskbar_offset: i32,
    #[serde(default)]
    taskbar_display_mode: TaskbarDisplayMode,
    start_with_windows: bool,
    startup_view: StartupView,
    auto_auth_refresh: bool,
    #[serde(default = "saved_language_fallback")]
    language: LanguagePreference,
    last_update_check_unix: Option<u64>,
    #[serde(default = "default_show_remaining_percent")]
    show_remaining_percent: bool,
}

impl LegacySettingsV1 {
    fn into_current(self) -> Option<Settings> {
        (self.schema_version == 1).then_some(Settings {
            schema_version: SCHEMA_VERSION,
            refresh_interval_minutes: self.refresh_interval_minutes,
            widget_visible: self.widget_visible,
            taskbar_offset: self.taskbar_offset,
            taskbar_display_mode: self.taskbar_display_mode,
            start_with_windows: self.start_with_windows,
            startup_view: self.startup_view,
            auto_auth_refresh: self.auto_auth_refresh,
            language: self.language,
            last_update_check_unix: self.last_update_check_unix,
            dismissed_update_version: None,
            unofficial_build_warning_version: None,
            show_remaining_percent: self.show_remaining_percent,
            usage_forecast_enabled: default_usage_forecast_enabled(),
            usage_profiles: UsageProfileCatalog::default(),
        })
    }
}

// Maintains the Windows language selection from existing files with a missing language field.
const fn saved_language_fallback() -> LanguagePreference {
    LanguagePreference::Auto
}

const fn default_usage_forecast_enabled() -> bool {
    true
}

const fn default_show_remaining_percent() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            refresh_interval_minutes: 5,
            widget_visible: true,
            taskbar_offset: 0,
            taskbar_display_mode: TaskbarDisplayMode::All,
            start_with_windows: false,
            startup_view: StartupView::Widget,
            auto_auth_refresh: true,
            language: LanguagePreference::Russian,
            last_update_check_unix: None,
            show_remaining_percent: default_show_remaining_percent(),
            dismissed_update_version: None,
            unofficial_build_warning_version: None,
            usage_forecast_enabled: default_usage_forecast_enabled(),
            usage_profiles: UsageProfileCatalog::default(),
        }
    }
}

impl Settings {
    fn validate(&self) -> io::Result<()> {
        if self.schema_version != SCHEMA_VERSION
            || !matches!(self.refresh_interval_minutes, 1 | 5 | 10 | 15 | 30)
            || self.taskbar_offset < 0
            || self.taskbar_offset > MAX_LOGICAL_COORDINATE
            || self.usage_profiles.validate().is_err()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid settings",
            ));
        }
        Ok(())
    }
}

/// This is the safe storage for reading and writing the settings file.
#[derive(Clone, Debug)]
pub struct SettingsStore {
    root: PathBuf,
    gate: Arc<Mutex<()>>,
}

impl SettingsStore {
    /// Creates a storage using the default application data path.
    pub fn new() -> Self {
        let config_dir = dirs::config_dir().unwrap_or_else(std::env::temp_dir);
        let root = resolve_settings_root(&config_dir);
        Self::for_root(root)
    }

    /// Creates a storage using the specified path for testing or a portable executable.
    ///
    /// Uses `settings.json` under the `root` directory. Does not create a directory or file upon
    /// creation.
    pub fn for_root(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            gate: shared_gate(&root),
            root,
        }
    }

    /// Returns the root path where the settings file and management profile data are stored.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the full path to the settings file.
    pub fn path(&self) -> PathBuf {
        self.root.join("settings.json")
    }

    /// Inspects the validity of the current content without modifying the settings file.
    ///
    /// Returns `true` if the file does not exist, allowing the use of default settings. Passes read
    /// errors to the caller, and returns `false` if the JSON format, schema, or field validation
    /// fails.
    pub fn inspect_validity(&self) -> io::Result<bool> {
        let _gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        let contents = match fs::read(self.path()) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
        };
        let Ok(envelope) = serde_json::from_slice::<SettingsEnvelope>(&contents) else {
            return Ok(false);
        };
        Ok(match envelope.schema_version {
            SCHEMA_VERSION => serde_json::from_slice::<Settings>(&contents)
                .is_ok_and(|settings| settings.validate().is_ok()),
            1 => serde_json::from_slice::<LegacySettingsV1>(&contents).is_ok_and(|settings| {
                settings
                    .into_current()
                    .is_some_and(|settings| settings.validate().is_ok())
            }),
            _ => false,
        })
    }

    /// Loads the settings, and if damaged, stores the original and returns the default values.
    ///
    /// If the file does not exist, returns the default values without creating a directory. If the
    /// JSON, schema, or fields are invalid, stores the original in
    /// `settings.corrupt-<unix>-<nonce>.json` and returns the default values, passing on read or
    /// storage failures.
    pub fn load(&self) -> io::Result<Settings> {
        let _gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        let path = self.path();
        let contents = match fs::read(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
            Err(error) => return Err(error),
        };
        let schema_version = match serde_json::from_slice::<SettingsEnvelope>(&contents) {
            Ok(envelope) => envelope.schema_version,
            Err(_) => {
                self.back_up_corrupt(&path)?;
                return Ok(Settings::default());
            }
        };
        let loaded = match schema_version {
            SCHEMA_VERSION => serde_json::from_slice::<Settings>(&contents).and_then(|settings| {
                settings
                    .validate()
                    .map(|()| settings)
                    .map_err(serde_json::Error::io)
            }),
            1 => serde_json::from_slice::<LegacySettingsV1>(&contents).and_then(|legacy| {
                let settings = legacy.into_current().ok_or_else(|| {
                    serde_json::Error::io(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid legacy settings schema",
                    ))
                })?;
                settings
                    .validate()
                    .map(|()| settings)
                    .map_err(serde_json::Error::io)
            }),
            _ => Err(serde_json::Error::io(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported settings schema",
            ))),
        };
        match loaded {
            Ok(settings) if settings.schema_version == SCHEMA_VERSION => {
                if schema_version == 1 {
                    self.save_locked(&settings)?;
                }
                Ok(settings)
            }
            Err(_) => {
                self.back_up_corrupt(&path)?;
                Ok(Settings::default())
            }
            Ok(_) => unreachable!("loaded settings always use the current schema"),
        }
    }

    /// Saves the settings through temporary files in the same directory.
    ///
    /// Validate `settings` before saving. If validation fails, return an error without modifying
    /// the destination file. Flush and sync the temporary file before atomically replacing the
    /// destination. Clean up the temporary file on failure.
    pub fn save(&self, settings: &Settings) -> io::Result<()> {
        let _gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        settings.validate()?;
        self.save_locked(settings)
    }

    fn save_locked(&self, settings: &Settings) -> io::Result<()> {
        let serialized = serde_json::to_vec_pretty(settings)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        write_json_atomically(&self.path(), ".settings.tmp", &serialized)
    }

    fn back_up_corrupt(&self, path: &Path) -> io::Result<()> {
        let backup = self.root.join(format!(
            "settings.corrupt-{}-{}-{}.json",
            unix_now(),
            std::process::id(),
            FILE_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::rename(path, backup)
    }
}

pub(crate) fn shared_gate(root: &Path) -> Arc<Mutex<()>> {
    let root = normalized_path(root);
    let gates = SETTINGS_GATES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut gates = gates.lock().unwrap_or_else(|error| error.into_inner());
    gates.retain(|_, gate| gate.strong_count() > 0);
    if let Some(gate) = gates.get(&root).and_then(Weak::upgrade) {
        return gate;
    }
    let gate = Arc::new(Mutex::new(()));
    gates.insert(root, Arc::downgrade(&gate));
    gate
}

fn normalized_path(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

impl Default for SettingsStore {
    fn default() -> Self {
        Self::new()
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Atomically replaces JSON bytes through temporary files in the same directory as the target file.
///
/// The caller provides already serialized and validated JSON bytes. On success, the temporary file
/// is flushed and `sync_all` ed before replacement, and the remaining temporary file is cleaned up
/// on failure.
pub(crate) fn write_json_atomically(
    destination: &Path,
    temp_prefix: &str,
    serialized: &[u8],
) -> io::Result<()> {
    let parent = destination.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "atomic JSON destination has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(
        "{temp_prefix}-{}-{}",
        std::process::id(),
        FILE_NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let write_result = (|| {
        let mut file = File::options().write(true).create_new(true).open(&temp)?;
        file.write_all(serialized)?;
        file.flush()?;
        file.sync_all()?;
        atomic_replace(&temp, destination)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_result
}

fn atomic_replace(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::{
            core::PCWSTR,
            Win32::Storage::FileSystem::{
                MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
            },
        };

        let source_wide: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
        let destination_wide: Vec<u16> = destination
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        unsafe {
            MoveFileExW(
                PCWSTR(source_wide.as_ptr()),
                PCWSTR(destination_wide.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
            .map_err(|error| io::Error::from_raw_os_error(error.code().0))
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(source, destination)
    }
}

#[cfg(test)]
mod settings_root_tests {
    use std::{fs, path::PathBuf, sync::atomic::Ordering};

    use super::{resolve_settings_root, FILE_NONCE};

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "codex-peek-{label}-{}-{}",
                std::process::id(),
                FILE_NONCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn default_root_uses_codex_peek_without_creating_it() {
        let config_dir = TestRoot::new("new-settings-root");

        let resolved = resolve_settings_root(&config_dir.0);

        assert_eq!(resolved, config_dir.0.join("CodexPeek"));
        assert!(!resolved.exists());
    }

    #[test]
    fn default_root_moves_the_complete_legacy_directory_atomically() {
        let config_dir = TestRoot::new("migrate-settings-root");
        let legacy = config_dir.0.join("CodexUsageMonitor");
        let legacy_home = legacy
            .join("profiles")
            .join("profile-0001")
            .join("codex-home");
        fs::create_dir_all(&legacy_home).unwrap();
        fs::write(legacy.join("settings.json"), b"legacy-settings").unwrap();
        fs::write(legacy_home.join("opaque-marker"), b"nested-data").unwrap();

        let resolved = resolve_settings_root(&config_dir.0);

        assert_eq!(resolved, config_dir.0.join("CodexPeek"));
        assert!(!legacy.exists());
        assert_eq!(
            fs::read(resolved.join("settings.json")).unwrap(),
            b"legacy-settings"
        );
        assert_eq!(
            fs::read(
                resolved
                    .join("profiles")
                    .join("profile-0001")
                    .join("codex-home")
                    .join("opaque-marker")
            )
            .unwrap(),
            b"nested-data"
        );
    }

    #[test]
    fn existing_codex_peek_root_wins_without_merging_legacy_data() {
        let config_dir = TestRoot::new("conflicting-settings-roots");
        let legacy = config_dir.0.join("CodexUsageMonitor");
        let current = config_dir.0.join("CodexPeek");
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(&current).unwrap();
        fs::write(legacy.join("settings.json"), b"legacy-settings").unwrap();
        fs::write(current.join("settings.json"), b"current-settings").unwrap();

        let resolved = resolve_settings_root(&config_dir.0);

        assert_eq!(resolved, current);
        assert_eq!(
            fs::read(legacy.join("settings.json")).unwrap(),
            b"legacy-settings"
        );
        assert_eq!(
            fs::read(resolved.join("settings.json")).unwrap(),
            b"current-settings"
        );
    }
}
