use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
};

use crate::{Settings, SettingsStore, UsageProfileCatalog, UsageProfileId, UsageProfileRoot};

static TOMBSTONE_NONCE: AtomicU64 = AtomicU64::new(0);

/// This is the file system boundary for performing create, isolate, restore, and recover operations
/// on the management profile directory.
///
/// All input paths must derive from the trusted `UsageProfileRoot` and a numeric profile ID. The
/// implementation does not read authentication file contents and must verify that the target being
/// deleted is a verified management directory.
pub trait ProfileFileSystem: Send + Sync {
    /// This function creates an empty Codex home for the managed profile.
    ///
    /// This function derives the exact path from `root` and a non-zero management `id` . If
    /// successful, a new empty directory is created, and any existing target, system, or reparse
    /// point is returned as an error.
    fn create_managed_home(&self, root: &UsageProfileRoot, id: UsageProfileId) -> io::Result<()>;

    /// This function removes only the empty home for a new profile that failed to save settings.
    ///
    /// This function derives the target from `root` and `id` and preserves any empty or
    /// out-of-bounds directory, returning an error if none are found.
    fn remove_empty_home(&self, root: &UsageProfileRoot, id: UsageProfileId) -> io::Result<()>;

    /// This function moves the management profile directory to a verifiable hidden tombstone on the
    /// same volume.
    ///
    /// This function derives the original from `root` and `id` and returns the internally generated
    /// tombstone path if successful.
    fn stage_delete(&self, root: &UsageProfileRoot, id: UsageProfileId) -> io::Result<PathBuf>;

    /// This function restores the tombstone from the settings save failure to the original
    /// management profile directory.
    ///
    /// The `staged` must be a tombstone created and approved by this backend, and the `destination`
    /// must be a matching numeric directory in the same profile parent.
    fn restore_staged(&self, staged: &Path, destination: &Path) -> io::Result<()>;

    /// This function removes the final staged directory.
    ///
    /// This function recursively deletes only the staged directory when the `staged` is the path
    /// created and approved by this backend, otherwise it preserves the input and returns an error.
    fn remove_staged(&self, staged: &Path) -> io::Result<()>;

    /// At startup, only verified tombstone entries under the profile root are cleaned up.
    ///
    /// Enumerates only parent profiles of the `root` . Profiles referenced by the `catalog` are
    /// restored to their original location or preserved if a conflict occurs, and only tombstone
    /// entries from profiles deleted from the `catalog` are finally removed.
    fn cleanup_staged(
        &self,
        root: &UsageProfileRoot,
        catalog: &UsageProfileCatalog,
    ) -> io::Result<()>;

    /// Safely cleans up orphaned homes that do not exist in the `catalog` .
    ///
    /// Inspects only directories matching the exact next number and the `catalog` 's reference
    /// under the `root` , preserving profiles referenced by the `catalog` , other sequences, and
    /// non-empty homes. Successful attempts remove only valid, empty orphans.
    fn cleanup_orphaned_homes(
        &self,
        root: &UsageProfileRoot,
        catalog: &UsageProfileCatalog,
    ) -> io::Result<()>;

    /// Validates that the managed home's execution path is a safe, actual directory.
    ///
    /// The implementation derives paths only from `root` and `id` , and rejects path escapes
    /// including reparse points. The default implementation succeeds for existing tests and
    /// external backend compatibility, while the runtime backend redefines file system validation.
    fn validate_managed_home(
        &self,
        _root: &UsageProfileRoot,
        _id: UsageProfileId,
    ) -> io::Result<()> {
        Ok(())
    }
}

/// Implements a safe execution of the managed profile transaction within the operating system file
/// system.
///
/// Deletion paths are created only from `UsageProfileRoot` and numeric IDs, and only the tombstone
/// created by the current process can be finalized deleted. Startup cleanup removes separately
/// strictly verified tombstone entries under the `root` .
#[derive(Clone, Default)]
pub struct NativeProfileFileSystem {
    staged: Arc<Mutex<HashSet<PathBuf>>>,
}

impl ProfileFileSystem for NativeProfileFileSystem {
    fn create_managed_home(&self, root: &UsageProfileRoot, id: UsageProfileId) -> io::Result<()> {
        let paths = ManagedPaths::derive(root, id)?;
        reject_reparse_ancestors(&paths.profiles)?;
        fs::create_dir_all(&paths.profiles)?;
        require_safe_directory(&paths.profiles)?;
        if paths.profile.exists() {
            reject_reparse(&paths.profile)?;
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "managed profile directory already exists",
            ));
        }
        fs::create_dir(&paths.profile)?;
        if let Err(error) = fs::create_dir(&paths.home) {
            let _ = fs::remove_dir(&paths.profile);
            return Err(error);
        }
        Ok(())
    }

    fn remove_empty_home(&self, root: &UsageProfileRoot, id: UsageProfileId) -> io::Result<()> {
        let paths = ManagedPaths::derive(root, id)?;
        require_safe_directory(&paths.profiles)?;
        require_safe_directory(&paths.profile)?;
        require_safe_directory(&paths.home)?;
        reject_reparse_ancestors(&paths.home)?;
        fs::remove_dir(&paths.home)?;
        reject_reparse_ancestors(&paths.profile)?;
        fs::remove_dir(&paths.profile)?;
        Ok(())
    }

    fn stage_delete(&self, root: &UsageProfileRoot, id: UsageProfileId) -> io::Result<PathBuf> {
        let paths = ManagedPaths::derive(root, id)?;
        require_safe_directory(&paths.profiles)?;
        require_safe_directory(&paths.profile)?;
        let UsageProfileId::Managed(sequence) = id else {
            return Err(invalid_profile_path());
        };
        let staged = paths.profiles.join(format!(
            ".deleting-profile-{sequence:04}-{}-{}",
            std::process::id(),
            TOMBSTONE_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        if staged.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "profile tombstone already exists",
            ));
        }
        reject_reparse_ancestors(&paths.profile)?;
        fs::rename(&paths.profile, &staged)?;
        self.staged
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(staged.clone());
        Ok(staged)
    }

    fn restore_staged(&self, staged: &Path, destination: &Path) -> io::Result<()> {
        let staged = absolute_path(staged)?;
        let destination = absolute_path(destination)?;
        self.require_authorized(&staged)?;
        let sequence = validate_tombstone_path(&staged)?;
        let profiles = staged.parent().ok_or_else(invalid_profile_path)?;
        if destination.parent() != Some(profiles)
            || destination.file_name() != Some(format!("profile-{sequence:04}").as_ref())
        {
            return Err(invalid_profile_path());
        }
        require_safe_directory(profiles)?;
        require_safe_directory(&staged)?;
        if destination.exists() {
            reject_reparse(&destination)?;
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "managed profile restore destination exists",
            ));
        }
        reject_reparse_ancestors(&staged)?;
        reject_reparse_ancestors(&destination)?;
        fs::rename(&staged, &destination)?;
        self.forget_authorized(&staged);
        Ok(())
    }

    fn remove_staged(&self, staged: &Path) -> io::Result<()> {
        let staged = absolute_path(staged)?;
        self.require_authorized(&staged)?;
        validate_tombstone_path(&staged)?;
        require_safe_directory(&staged)?;
        reject_reparse_ancestors(&staged)?;
        fs::remove_dir_all(&staged)?;
        self.forget_authorized(&staged);
        Ok(())
    }

    fn cleanup_staged(
        &self,
        root: &UsageProfileRoot,
        catalog: &UsageProfileCatalog,
    ) -> io::Result<()> {
        let profiles = profiles_directory(root)?;
        reject_reparse_ancestors(&profiles)?;
        let entries = match fs::read_dir(&profiles) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        require_safe_directory(&profiles)?;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let Some(sequence) = parse_tombstone_name(&entry.file_name()) else {
                continue;
            };
            require_safe_directory(&path)?;
            let id = UsageProfileId::Managed(sequence);
            if catalog.contains(id) {
                let destination = ManagedPaths::derive(root, id)?.profile;
                if destination.exists() {
                    require_safe_directory(&destination)?;
                    continue;
                }
                reject_reparse_ancestors(&path)?;
                reject_reparse_ancestors(&destination)?;
                fs::rename(path, destination)?;
            } else {
                reject_reparse_ancestors(&path)?;
                fs::remove_dir_all(path)?;
            }
        }
        Ok(())
    }

    fn cleanup_orphaned_homes(
        &self,
        root: &UsageProfileRoot,
        catalog: &UsageProfileCatalog,
    ) -> io::Result<()> {
        let profiles = profiles_directory(root)?;
        reject_reparse_ancestors(&profiles)?;
        let entries = match fs::read_dir(&profiles) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        require_safe_directory(&profiles)?;
        for entry in entries {
            let entry = entry?;
            let Some(sequence) = parse_profile_directory_name(&entry.file_name()) else {
                continue;
            };
            let id = UsageProfileId::Managed(sequence);
            if catalog.contains(id) || catalog.next_managed_id() != Some(id) {
                continue;
            }
            let paths = ManagedPaths::derive(root, id)?;
            require_safe_directory(&paths.profile)?;
            match fs::symlink_metadata(&paths.home) {
                Ok(_) => match self.remove_empty_home(root, id) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
                    Err(error) => return Err(error),
                },
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    reject_reparse_ancestors(&paths.profile)?;
                    match fs::remove_dir(&paths.profile) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
                        Err(error) => return Err(error),
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn validate_managed_home(&self, root: &UsageProfileRoot, id: UsageProfileId) -> io::Result<()> {
        let paths = ManagedPaths::derive(root, id)?;
        reject_reparse_ancestors(&paths.home)?;
        require_safe_directory(&paths.profiles)?;
        require_safe_directory(&paths.profile)?;
        require_safe_directory(&paths.home)
    }
}

impl NativeProfileFileSystem {
    fn require_authorized(&self, staged: &Path) -> io::Result<()> {
        if self
            .staged
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(staged)
        {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "profile tombstone is not authorized",
            ))
        }
    }

    fn forget_authorized(&self, staged: &Path) {
        self.staged
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(staged);
    }
}

struct ManagedPaths {
    profiles: PathBuf,
    profile: PathBuf,
    home: PathBuf,
}

impl ManagedPaths {
    fn derive(root: &UsageProfileRoot, id: UsageProfileId) -> io::Result<Self> {
        let profiles = profiles_directory(root)?;
        let home = root.codex_home(id).map_err(|_| invalid_profile_path())?;
        let home = absolute_path(&home)?;
        let profile = home
            .parent()
            .ok_or_else(invalid_profile_path)?
            .to_path_buf();
        if profile.parent() != Some(profiles.as_path()) {
            return Err(invalid_profile_path());
        }
        Ok(Self {
            profiles,
            profile,
            home,
        })
    }
}

fn profiles_directory(root: &UsageProfileRoot) -> io::Result<PathBuf> {
    Ok(absolute_path(root.base())?.join("profiles"))
}

fn absolute_path(path: &Path) -> io::Result<PathBuf> {
    std::path::absolute(path).map_err(|_| invalid_profile_path())
}

fn invalid_profile_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid managed profile path")
}

fn validate_tombstone_path(path: &Path) -> io::Result<u32> {
    let parent = path.parent().ok_or_else(invalid_profile_path)?;
    if parent.file_name() != Some("profiles".as_ref()) {
        return Err(invalid_profile_path());
    }
    parse_tombstone_name(path.file_name().ok_or_else(invalid_profile_path)?)
        .ok_or_else(invalid_profile_path)
}

fn parse_tombstone_name(name: &std::ffi::OsStr) -> Option<u32> {
    let name = name.to_str()?;
    let suffix = name.strip_prefix(".deleting-profile-")?;
    let mut parts = suffix.split('-');
    let sequence_text = parts.next()?;
    let process_text = parts.next()?;
    let nonce_text = parts.next()?;
    if parts.next().is_some()
        || sequence_text.len() < 4
        || !sequence_text.bytes().all(|byte| byte.is_ascii_digit())
        || !process_text.bytes().all(|byte| byte.is_ascii_digit())
        || !nonce_text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let sequence = sequence_text.parse::<u32>().ok()?;
    let process = process_text.parse::<u32>().ok()?;
    let nonce = nonce_text.parse::<u64>().ok()?;
    if sequence == 0
        || process == 0
        || sequence_text != format!("{sequence:04}")
        || process_text != process.to_string()
        || nonce_text != nonce.to_string()
    {
        return None;
    }
    Some(sequence)
}

fn parse_profile_directory_name(name: &std::ffi::OsStr) -> Option<u32> {
    let name = name.to_str()?;
    let sequence_text = name.strip_prefix("profile-")?;
    if sequence_text.len() < 4 || !sequence_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let sequence = sequence_text.parse::<u32>().ok()?;
    if sequence == 0 || sequence_text != format!("{sequence:04}") {
        return None;
    }
    Some(sequence)
}

fn reject_reparse_ancestors(path: &Path) -> io::Result<()> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) => reject_reparse_metadata(&metadata)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn reject_reparse(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    reject_reparse_metadata(&metadata)
}

fn require_safe_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    reject_reparse_metadata(&metadata)?;
    if metadata.is_dir() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "managed profile path is not a directory",
        ))
    }
}

fn reject_reparse_metadata(metadata: &fs::Metadata) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "managed profile path is a reparse point",
            ));
        }
    }
    #[cfg(not(windows))]
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "managed profile path is a symbolic link",
        ));
    }
    Ok(())
}

/// Represents a command to modify both the settings profile and the isolation directory in the same
/// task queue.
#[derive(Clone, PartialEq, Eq)]
pub enum ProfileSettingsMutation {
    /// Adds a new managed profile using a verified display name.
    Add { label: String },
    /// Renames the display name of a specified usage profile (system or managed).
    Rename { id: UsageProfileId, label: String },
    /// Selects a profile to use as a usage display target.
    Select { id: UsageProfileId },
    /// Deletes the settings and isolation directory of a managed profile as a transaction.
    Delete { id: UsageProfileId },
}

impl std::fmt::Debug for ProfileSettingsMutation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Add { .. } => formatter.write_str("Add { label: [redacted] }"),
            Self::Rename { id, .. } => formatter
                .debug_struct("Rename")
                .field("id", id)
                .field("label", &"[redacted]")
                .finish(),
            Self::Select { id } => formatter.debug_struct("Select").field("id", id).finish(),
            Self::Delete { id } => formatter.debug_struct("Delete").field("id", id).finish(),
        }
    }
}

impl ProfileSettingsMutation {
    pub(crate) fn operation(&self) -> ProfileSettingsOperation {
        match self {
            Self::Add { .. } => ProfileSettingsOperation::Add,
            Self::Rename { .. } => ProfileSettingsOperation::Rename,
            Self::Select { .. } => ProfileSettingsOperation::Select,
            Self::Delete { .. } => ProfileSettingsOperation::Delete,
        }
    }
}

/// Is an internal identifier to link a profile settings request with a completion event.
///
/// The value increments monotonously from 1 within the service instance, and is not derived from
/// profile ID, name, or path. It is not logged or displayed on user interfaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProfileSettingsRequestId(u64);

impl ProfileSettingsRequestId {
    /// Generates a non-zero opaque request number.
    ///
    /// If `value` is 0, returns `None` . Used to format request numbers already issued in tests and
    /// runtime adjustment layers, without including profile information.
    pub fn new(value: u64) -> Option<Self> {
        (value != 0).then_some(Self(value))
    }
}

/// A sensitive operation type for profile settings events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileSettingsOperation {
    /// Adds a managed profile.
    Add,
    /// Renames the display name of a system or managed profile.
    Rename,
    /// Selects a display profile.
    Select,
    /// Deletes a managed profile.
    Delete,
    /// Saves general UI settings.
    Preferences,
    /// Cleanup tombstone entries at startup.
    Cleanup,
    /// Performs orphan cleanup or adds upon startup.
    AddCleanup,
    /// Validates the profile execution path upon startup.
    StartupValidation,
}

/// Represents a non-sensitive aggregation result of startup recovery and profile execution path
/// validation.
///
/// Contains the number of profiles, including the system profile, and does not store names,
/// internal identifiers, or paths. Failure of recovery indicates conservative blocking of all
/// management profiles, while failure of validation blocks only the corresponding management
/// profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileSettingsStartupReport {
    /// Represents the total number of profiles in the configuration catalog.
    pub configured: u8,
    /// Represents the number of profiles available for use in the current execution, including the
    /// system profile.
    pub launchable: u8,
    /// Indicates whether a tombstone or incomplete add recovery failed.
    pub recovery_failed: bool,
    /// Represents the number of management profiles that failed validation in the safety path
    /// check.
    pub validation_failed: u8,
}

/// Represents the handshake result of completed recovery and validation before starting the
/// configuration worker.
///
/// The execution context is created only for profiles that have passed safety validation after
/// recovery is complete. Public debug output includes only aggregation results and does not expose
/// management profile identifiers or paths.
pub struct ProfileSettingsStartup {
    execution_contexts: Vec<crate::ProfileExecutionContext>,
    report: ProfileSettingsStartupReport,
}

impl ProfileSettingsStartup {
    /// Returns a slice of `ProfileExecutionContext` objects in the order of passed validation.
    ///
    /// The system profile is always the first item, and management contexts maintain the order in
    /// the configuration catalog.
    pub fn execution_contexts(&self) -> &[crate::ProfileExecutionContext] {
        &self.execution_contexts
    }

    /// Returns a startup recovery aggregation result without names, identifiers, or paths.
    pub fn report(&self) -> ProfileSettingsStartupReport {
        self.report
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        Vec<crate::ProfileExecutionContext>,
        ProfileSettingsStartupReport,
    ) {
        (self.execution_contexts, self.report)
    }
}

impl std::fmt::Debug for ProfileSettingsStartup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProfileSettingsStartup")
            .field("report", &self.report)
            .finish()
    }
}

/// Represents the completion result of a persistent profile setting operation that a calling
/// function consumes in order.
///
/// Runtime uses `CorrelatedProfileSettingsEvent` when correlation ID is required. This compatible
/// type maintains the existing variant shape and omits configuration and display names in custom
/// `Debug` .
#[derive(Clone, PartialEq, Eq)]
pub enum ProfileSettingsEvent {
    /// Returns a new profile and the latest saved settings.
    Added {
        settings: Settings,
        id: UsageProfileId,
    },
    /// Returns a profile with a changed name and the latest saved settings.
    Renamed {
        settings: Settings,
        id: UsageProfileId,
    },
    /// Returns a selected profile and the latest saved settings.
    Selected {
        settings: Settings,
        id: UsageProfileId,
    },
    /// Returns a deleted profile and the latest saved settings.
    Deleted {
        settings: Settings,
        id: UsageProfileId,
    },
    /// Returns a safe error type for the operation step and external exposure.
    Failed {
        operation: &'static str,
        kind: io::ErrorKind,
    },
}

impl std::fmt::Debug for ProfileSettingsEvent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Added { id, .. } => formatter.debug_struct("Added").field("id", id).finish(),
            Self::Renamed { id, .. } => formatter.debug_struct("Renamed").field("id", id).finish(),
            Self::Selected { id, .. } => {
                formatter.debug_struct("Selected").field("id", id).finish()
            }
            Self::Deleted { id, .. } => formatter.debug_struct("Deleted").field("id", id).finish(),
            Self::Failed { operation, kind } => formatter
                .debug_struct("Failed")
                .field("operation", operation)
                .field("kind", kind)
                .finish(),
        }
    }
}

/// A runtime profile setting completion event that includes the request ID and type specification.
///
/// The configuration worker returns the request ID directly issued, and preference/startup cleanup
/// failure uses `None` . Custom `Debug` does not output configuration, profile name, or management
/// path.
#[derive(Clone, PartialEq, Eq)]
pub enum CorrelatedProfileSettingsEvent {
    /// Added correlated profile settings.
    Added {
        request_id: ProfileSettingsRequestId,
        settings: Settings,
        id: UsageProfileId,
    },
    /// Renamed correlated settings.
    Renamed {
        request_id: ProfileSettingsRequestId,
        settings: Settings,
        id: UsageProfileId,
    },
    /// Selects a persistently chosen configuration with a correlation ID.
    Selected {
        request_id: ProfileSettingsRequestId,
        settings: Settings,
        id: UsageProfileId,
    },
    /// Deletes a persistently chosen configuration with a correlation ID.
    Deleted {
        request_id: ProfileSettingsRequestId,
        settings: Settings,
        id: UsageProfileId,
    },
    /// Fails to request a type specification, stage compatibility, or error type.
    Failed {
        request_id: Option<ProfileSettingsRequestId>,
        operation: ProfileSettingsOperation,
        stage: &'static str,
        kind: io::ErrorKind,
    },
}

impl std::fmt::Debug for CorrelatedProfileSettingsEvent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Added { request_id, id, .. } => formatter
                .debug_struct("Added")
                .field("request_id", request_id)
                .field("id", id)
                .finish(),
            Self::Renamed { request_id, id, .. } => formatter
                .debug_struct("Renamed")
                .field("request_id", request_id)
                .field("id", id)
                .finish(),
            Self::Selected { request_id, id, .. } => formatter
                .debug_struct("Selected")
                .field("request_id", request_id)
                .field("id", id)
                .finish(),
            Self::Deleted { request_id, id, .. } => formatter
                .debug_struct("Deleted")
                .field("request_id", request_id)
                .field("id", id)
                .finish(),
            Self::Failed {
                request_id,
                operation,
                stage,
                kind,
            } => formatter
                .debug_struct("Failed")
                .field("request_id", request_id)
                .field("operation", operation)
                .field("stage", stage)
                .field("kind", kind)
                .finish(),
        }
    }
}

impl CorrelatedProfileSettingsEvent {
    fn into_legacy(self) -> ProfileSettingsEvent {
        match self {
            Self::Added { settings, id, .. } => ProfileSettingsEvent::Added { settings, id },
            Self::Renamed { settings, id, .. } => ProfileSettingsEvent::Renamed { settings, id },
            Self::Selected { settings, id, .. } => ProfileSettingsEvent::Selected { settings, id },
            Self::Deleted { settings, id, .. } => ProfileSettingsEvent::Deleted { settings, id },
            Self::Failed { stage, kind, .. } => ProfileSettingsEvent::Failed {
                operation: stage,
                kind,
            },
        }
    }
}

enum ProfileSettingsCommand {
    Mutate {
        request_id: ProfileSettingsRequestId,
        mutation: ProfileSettingsMutation,
    },
    SavePreferences(Settings),
    Flush(mpsc::SyncSender<io::Result<()>>),
    Stop,
}

/// Stores the profile catalog and general settings within a single ordered worker.
pub struct ProfileSettingsService {
    commands: mpsc::Sender<ProfileSettingsCommand>,
    events: mpsc::Receiver<CorrelatedProfileSettingsEvent>,
    worker: Option<JoinHandle<io::Result<()>>>,
    next_request_id: AtomicU64,
}

impl ProfileSettingsService {
    /// Starts recovery and path validation before transferring ownership of the current settings to
    /// the worker.
    ///
    /// This entrypoint discards recovery results but remains in a state where a managed profile can
    /// be used until the decision is made to return. Subsequent I/O operations are executed by the
    /// worker, and the results are confirmed via events.
    pub fn start(
        store: SettingsStore,
        settings: Settings,
        backend: impl ProfileFileSystem + 'static,
    ) -> Self {
        Self::start_with_recovery(store, settings, backend).0
    }

    /// Completes synchronization recovery and validation internally and returns an executable
    /// context for the settings worker.
    ///
    /// Tombstone recovery and incomplete add cleanup occur before the managed context creation. If
    /// recovery fails, all managed profiles are discarded, and if individual path validation fails,
    /// the corresponding profile is excluded while the system profile is maintained. Failure
    /// details are exposed only through path and name-less type specification events and aggregated
    /// reports.
    pub fn start_with_recovery(
        store: SettingsStore,
        settings: Settings,
        backend: impl ProfileFileSystem + 'static,
    ) -> (Self, ProfileSettingsStartup) {
        let (command_sender, command_receiver) = mpsc::channel();
        let (event_sender, event_receiver) = mpsc::channel();
        let backend: Arc<dyn ProfileFileSystem> = Arc::new(backend);
        let root = UsageProfileRoot::new(store.root().to_path_buf());
        let startup = prepare_profile_startup(
            &root,
            &settings.usage_profiles,
            backend.as_ref(),
            &event_sender,
        );
        let worker = thread::spawn(move || {
            profile_settings_loop(store, settings, backend, command_receiver, event_sender)
        });
        (
            Self {
                commands: command_sender,
                events: event_receiver,
                worker: Some(worker),
                next_request_id: AtomicU64::new(1),
            },
            startup,
        )
    }

    /// Adds the settings mutation to an ordered task queue without waiting for profile changes.
    ///
    /// The `mutation` allows the worker to simultaneously modify both settings and the file system.
    /// Only the immediate success or failure of the queue submission is returned, and the actual
    /// result is delivered via an event containing the same correlation ID.
    pub fn submit(&self, mutation: ProfileSettingsMutation) -> io::Result<()> {
        self.submit_correlated(mutation).map(|_| ())
    }

    /// Submits a correlated profile change and returns a transparent request ID to associate with
    /// the completed event.
    ///
    /// Uses the same worker queue as the `submit` function and does not wait for external I/O. The
    /// runtime must compare the returned ID with the events taken from `take_correlated_events` .
    pub fn submit_correlated(
        &self,
        mutation: ProfileSettingsMutation,
    ) -> io::Result<ProfileSettingsRequestId> {
        let raw = self
            .next_request_id
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .map_err(|_| io::Error::other("profile settings request id exhausted"))?;
        let request_id = ProfileSettingsRequestId(raw);
        self.commands
            .send(ProfileSettingsCommand::Mutate {
                request_id,
                mutation,
            })
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "profile settings stopped"))?;
        Ok(request_id)
    }

    /// Copies a general settings snapshot to an ordered task queue for profile changes.
    ///
    /// Does not copy the profile catalog or schema version, so an outdated UI snapshot cannot roll
    /// back the worker's latest profile state. Actual save results can be verified via `flush` .
    pub fn save_preferences(&self, preferences: Settings) -> io::Result<()> {
        self.commands
            .send(ProfileSettingsCommand::SavePreferences(preferences))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "profile settings stopped"))
    }

    /// Waits for all submitted operations to complete and returns the first settings save error.
    ///
    /// Used only during testing, diagnostics, or shutdown; do not call during UI event handling.
    pub fn flush(&self) -> io::Result<()> {
        let (sender, receiver) = mpsc::sync_channel(1);
        self.commands
            .send(ProfileSettingsCommand::Flush(sender))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "profile settings stopped"))?;
        receiver.recv().map_err(|_| {
            io::Error::new(io::ErrorKind::BrokenPipe, "profile settings response lost")
        })?
    }

    /// Returns all currently arrived completed events without waiting for the next arrival.
    ///
    /// Does not include any in-progress tasks at the time of return and does not perform disk I/O.
    pub fn take_events(&self) -> Vec<ProfileSettingsEvent> {
        self.take_correlated_events()
            .into_iter()
            .map(CorrelatedProfileSettingsEvent::into_legacy)
            .collect()
    }

    /// Returns all currently arrived correlation ID-containing completed events without waiting for
    /// the next arrival.
    ///
    /// Used by callers like `AppRuntime` that need to precisely correlate profile pending
    /// operations. The caller does not perform disk I/O and should not be used simultaneously with
    /// the existing `take_events` function.
    pub fn take_correlated_events(&self) -> Vec<CorrelatedProfileSettingsEvent> {
        self.events.try_iter().collect()
    }

    /// Waits for the next completed event to arrive.
    ///
    /// Should only be called outside of UI event handling, such as during testing or shutdown
    /// adjustments.
    pub fn wait_for_event(&self) -> io::Result<ProfileSettingsEvent> {
        self.wait_for_correlated_event()
            .map(CorrelatedProfileSettingsEvent::into_legacy)
    }

    /// Waits for the next correlation ID-containing completed event to arrive.
    ///
    /// Used only in testing or shutdown adjustments; do not call during UI event handling.
    pub fn wait_for_correlated_event(&self) -> io::Result<CorrelatedProfileSettingsEvent> {
        self.events
            .recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "profile settings event lost"))
    }

    /// Terminates the worker after processing the previous command and returns a worker error.
    pub fn stop(mut self) -> io::Result<()> {
        let _ = self.commands.send(ProfileSettingsCommand::Stop);
        join_worker(self.worker.take())
    }
}

impl Drop for ProfileSettingsService {
    fn drop(&mut self) {
        let _ = self.commands.send(ProfileSettingsCommand::Stop);
        let _ = join_worker(self.worker.take());
    }
}

fn prepare_profile_startup(
    root: &UsageProfileRoot,
    catalog: &UsageProfileCatalog,
    backend: &dyn ProfileFileSystem,
    events: &mpsc::Sender<CorrelatedProfileSettingsEvent>,
) -> ProfileSettingsStartup {
    let mut recovery_failed = false;
    if let Err(error) = backend.cleanup_staged(root, catalog) {
        recovery_failed = true;
        send_failed(
            events,
            None,
            ProfileSettingsOperation::Cleanup,
            "cleanup",
            error.kind(),
        );
    }
    if !recovery_failed {
        if let Err(error) = backend.cleanup_orphaned_homes(root, catalog) {
            recovery_failed = true;
            send_failed(
                events,
                None,
                ProfileSettingsOperation::AddCleanup,
                "add_cleanup",
                error.kind(),
            );
        }
    }

    let mut execution_contexts = vec![crate::ProfileExecutionContext::system()];
    let mut validation_failed = 0_u8;
    if !recovery_failed {
        for profile in catalog.managed() {
            let id = profile.id();
            let context = backend.validate_managed_home(root, id).and_then(|()| {
                crate::ProfileExecutionContext::managed(root, id).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid managed profile")
                })
            });
            match context {
                Ok(context) => execution_contexts.push(context),
                Err(error) => {
                    validation_failed = validation_failed.saturating_add(1);
                    send_failed(
                        events,
                        None,
                        ProfileSettingsOperation::StartupValidation,
                        "startup_validation",
                        error.kind(),
                    );
                }
            }
        }
    }

    ProfileSettingsStartup {
        report: ProfileSettingsStartupReport {
            configured: (catalog.managed().len() + 1).min(crate::MAX_USAGE_PROFILES) as u8,
            launchable: execution_contexts.len().min(crate::MAX_USAGE_PROFILES) as u8,
            recovery_failed,
            validation_failed,
        },
        execution_contexts,
    }
}

fn profile_settings_loop(
    store: SettingsStore,
    mut settings: Settings,
    backend: Arc<dyn ProfileFileSystem>,
    commands: mpsc::Receiver<ProfileSettingsCommand>,
    events: mpsc::Sender<CorrelatedProfileSettingsEvent>,
) -> io::Result<()> {
    let root = UsageProfileRoot::new(store.root().to_path_buf());
    let mut first_error: Option<io::ErrorKind> = None;

    while let Ok(command) = commands.recv() {
        match command {
            ProfileSettingsCommand::Mutate {
                request_id,
                mutation: ProfileSettingsMutation::Add { label },
            } => {
                add_profile(
                    &store,
                    &root,
                    backend.as_ref(),
                    &mut settings,
                    &label,
                    &events,
                    &mut first_error,
                    request_id,
                );
            }
            ProfileSettingsCommand::Mutate {
                request_id,
                mutation: ProfileSettingsMutation::Rename { id, label },
            } => {
                rename_profile(
                    &store,
                    &mut settings,
                    id,
                    &label,
                    &events,
                    &mut first_error,
                    request_id,
                );
            }
            ProfileSettingsCommand::Mutate {
                request_id,
                mutation: ProfileSettingsMutation::Select { id },
            } => {
                select_profile(
                    &store,
                    &mut settings,
                    id,
                    &events,
                    &mut first_error,
                    request_id,
                );
            }
            ProfileSettingsCommand::Mutate {
                request_id,
                mutation: ProfileSettingsMutation::Delete { id },
            } => {
                delete_profile(
                    &store,
                    &root,
                    backend.as_ref(),
                    &mut settings,
                    id,
                    &events,
                    &mut first_error,
                    request_id,
                );
            }
            ProfileSettingsCommand::SavePreferences(mut preferences) => {
                preferences.schema_version = settings.schema_version;
                preferences.usage_profiles = settings.usage_profiles.clone();
                match store.save(&preferences) {
                    Ok(()) => settings = preferences,
                    Err(error) => {
                        remember_first_save_error(&mut first_error, error.kind());
                        send_failed(
                            &events,
                            None,
                            ProfileSettingsOperation::Preferences,
                            "preferences",
                            error.kind(),
                        );
                    }
                }
            }
            ProfileSettingsCommand::Flush(sender) => {
                let result = first_error
                    .map(|kind| Err(io::Error::new(kind, "settings save failed")))
                    .unwrap_or(Ok(()));
                let _ = sender.send(result);
            }
            ProfileSettingsCommand::Stop => break,
        }
    }
    first_error
        .map(|kind| Err(io::Error::new(kind, "settings save failed")))
        .unwrap_or(Ok(()))
}

fn rename_profile(
    store: &SettingsStore,
    settings: &mut Settings,
    id: UsageProfileId,
    label: &str,
    events: &mpsc::Sender<CorrelatedProfileSettingsEvent>,
    first_error: &mut Option<io::ErrorKind>,
    request_id: ProfileSettingsRequestId,
) {
    let mut candidate = settings.clone();
    if candidate.usage_profiles.rename(id, label).is_err() {
        send_failed(
            events,
            Some(request_id),
            ProfileSettingsOperation::Rename,
            "rename",
            io::ErrorKind::InvalidInput,
        );
        return;
    }
    if let Err(error) = store.save(&candidate) {
        remember_first_save_error(first_error, error.kind());
        send_failed(
            events,
            Some(request_id),
            ProfileSettingsOperation::Rename,
            "rename",
            error.kind(),
        );
        return;
    }
    *settings = candidate.clone();
    let _ = events.send(CorrelatedProfileSettingsEvent::Renamed {
        request_id,
        settings: candidate,
        id,
    });
}

fn select_profile(
    store: &SettingsStore,
    settings: &mut Settings,
    id: UsageProfileId,
    events: &mpsc::Sender<CorrelatedProfileSettingsEvent>,
    first_error: &mut Option<io::ErrorKind>,
    request_id: ProfileSettingsRequestId,
) {
    let mut candidate = settings.clone();
    if candidate.usage_profiles.select(id).is_err() {
        send_failed(
            events,
            Some(request_id),
            ProfileSettingsOperation::Select,
            "select",
            io::ErrorKind::InvalidInput,
        );
        return;
    }
    if let Err(error) = store.save(&candidate) {
        remember_first_save_error(first_error, error.kind());
        send_failed(
            events,
            Some(request_id),
            ProfileSettingsOperation::Select,
            "select",
            error.kind(),
        );
        return;
    }
    *settings = candidate.clone();
    let _ = events.send(CorrelatedProfileSettingsEvent::Selected {
        request_id,
        settings: candidate,
        id,
    });
}

#[allow(clippy::too_many_arguments)]
fn add_profile(
    store: &SettingsStore,
    root: &UsageProfileRoot,
    backend: &dyn ProfileFileSystem,
    settings: &mut Settings,
    label: &str,
    events: &mpsc::Sender<CorrelatedProfileSettingsEvent>,
    first_error: &mut Option<io::ErrorKind>,
    request_id: ProfileSettingsRequestId,
) {
    if let Err(error) = backend.cleanup_orphaned_homes(root, &settings.usage_profiles) {
        send_failed(
            events,
            Some(request_id),
            ProfileSettingsOperation::Add,
            "add_cleanup",
            error.kind(),
        );
        return;
    }
    let mut candidate = settings.clone();
    let profile = match candidate.usage_profiles.add(label) {
        Ok(profile) => profile,
        Err(_) => {
            send_failed(
                events,
                Some(request_id),
                ProfileSettingsOperation::Add,
                "add",
                io::ErrorKind::InvalidInput,
            );
            return;
        }
    };
    let id = profile.id();
    if let Err(error) = backend.create_managed_home(root, id) {
        send_failed(
            events,
            Some(request_id),
            ProfileSettingsOperation::Add,
            "add",
            error.kind(),
        );
        return;
    }
    if let Err(error) = store.save(&candidate) {
        remember_first_save_error(first_error, error.kind());
        if let Err(rollback_error) = backend.remove_empty_home(root, id) {
            send_failed(
                events,
                Some(request_id),
                ProfileSettingsOperation::Add,
                "add_rollback",
                rollback_error.kind(),
            );
            return;
        }
        send_failed(
            events,
            Some(request_id),
            ProfileSettingsOperation::Add,
            "add",
            error.kind(),
        );
        return;
    }
    *settings = candidate.clone();
    let _ = events.send(CorrelatedProfileSettingsEvent::Added {
        request_id,
        settings: candidate,
        id,
    });
}

#[allow(clippy::too_many_arguments)]
fn delete_profile(
    store: &SettingsStore,
    root: &UsageProfileRoot,
    backend: &dyn ProfileFileSystem,
    settings: &mut Settings,
    id: UsageProfileId,
    events: &mpsc::Sender<CorrelatedProfileSettingsEvent>,
    first_error: &mut Option<io::ErrorKind>,
    request_id: ProfileSettingsRequestId,
) {
    let mut candidate = settings.clone();
    if candidate.usage_profiles.remove(id).is_err() {
        send_failed(
            events,
            Some(request_id),
            ProfileSettingsOperation::Delete,
            "delete",
            io::ErrorKind::InvalidInput,
        );
        return;
    }
    let staged = match backend.stage_delete(root, id) {
        Ok(staged) => staged,
        Err(error) => {
            send_failed(
                events,
                Some(request_id),
                ProfileSettingsOperation::Delete,
                "delete",
                error.kind(),
            );
            return;
        }
    };
    if let Err(error) = store.save(&candidate) {
        remember_first_save_error(first_error, error.kind());
        let destination = root.managed_directory(id).ok();
        if let Some(destination) = destination {
            if let Err(restore_error) = backend.restore_staged(&staged, &destination) {
                send_failed(
                    events,
                    Some(request_id),
                    ProfileSettingsOperation::Delete,
                    "delete_restore",
                    restore_error.kind(),
                );
                return;
            }
        }
        send_failed(
            events,
            Some(request_id),
            ProfileSettingsOperation::Delete,
            "delete",
            error.kind(),
        );
        return;
    }
    *settings = candidate.clone();
    let _ = backend.remove_staged(&staged);
    let _ = events.send(CorrelatedProfileSettingsEvent::Deleted {
        request_id,
        settings: candidate,
        id,
    });
}

fn remember_first_save_error(first_error: &mut Option<io::ErrorKind>, kind: io::ErrorKind) {
    if first_error.is_none() {
        *first_error = Some(kind);
    }
}

fn send_failed(
    events: &mpsc::Sender<CorrelatedProfileSettingsEvent>,
    request_id: Option<ProfileSettingsRequestId>,
    operation: ProfileSettingsOperation,
    stage: &'static str,
    kind: io::ErrorKind,
) {
    let _ = events.send(CorrelatedProfileSettingsEvent::Failed {
        request_id,
        operation,
        stage,
        kind,
    });
}

fn join_worker(worker: Option<JoinHandle<io::Result<()>>>) -> io::Result<()> {
    match worker {
        Some(worker) => worker
            .join()
            .map_err(|_| io::Error::other("profile settings worker panicked"))?,
        None => Ok(()),
    }
}
