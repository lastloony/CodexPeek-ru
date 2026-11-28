mod app_server;
pub(crate) mod locator;
mod process;

pub use app_server::{
    AppServerUsageProvider, LoginPageOpener, OperationCancellation, ProfileAccountProvider,
    UsageProvider,
};

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use crate::UsageError;

/// Safely locates a supported Codex CLI executable path within the allowed time limit.
///
/// The returned path points only to a version-verified executable, and does not read its contents
/// or authentication information.
pub fn locate_supported_cli() -> Result<PathBuf, UsageError> {
    locator::locate_cli(Instant::now() + Duration::from_secs(5)).map(|candidate| candidate.path)
}
