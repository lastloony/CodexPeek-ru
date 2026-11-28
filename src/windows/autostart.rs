//! HKCU Run auto-start registration.

use std::{io, path::Path};

/// Current user auto-start registry key.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Product auto-start registry value name.
pub const VALUE_NAME: &str = "CodexUsageMonitor";

/// Abstracts the minimum behavior of the auto-start storage.
pub trait RegistryBackend {
    /// Records auto-start commands.
    fn write(&self, value: &str) -> io::Result<()>;
    /// Reads the current auto-start command.
    fn read(&self) -> io::Result<Option<String>>;
    /// Removes auto-start values.
    fn remove(&self) -> io::Result<()>;
}

/// Creates an auto-start command with the exact, verbatim path to the executable file.
pub fn autostart_command(executable: &Path) -> io::Result<String> {
    let path = executable.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "executable path is not valid Unicode",
        )
    })?;
    if path.contains(['"', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "executable path contains an unsafe character",
        ));
    }
    Ok(format!("\"{path}\" --startup"))
}

/// Sets the auto-start value and verifies the correct round-trip value when activating.
pub fn set_autostart(
    backend: &dyn RegistryBackend,
    enabled: bool,
    executable: &Path,
) -> io::Result<()> {
    if !enabled {
        return backend.remove();
    }
    let command = autostart_command(executable)?;
    backend.write(&command)?;
    if backend.read()?.as_deref() != Some(command.as_str()) {
        return Err(io::Error::other("autostart verification failed"));
    }
    Ok(())
}

#[cfg(windows)]
mod platform;

#[cfg(windows)]
pub use platform::WindowsRegistry;
