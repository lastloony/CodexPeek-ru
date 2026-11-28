use std::{
    ffi::OsString,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use ureq::{
    tls::{TlsConfig, TlsProvider},
    ResponseExt,
};

const RELEASE_REPOSITORY: &str = "lastloony/CodexPeek-ru";
const CHECKSUM_ASSET_NAME: &str = "SHA256SUMS.txt";
const USER_AGENT: &str = "CodexPeek self-update";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const HELPER_WAIT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_METADATA_BYTES: usize = 256 * 1024;
const MAX_CHECKSUM_BYTES: usize = 64 * 1024;
const MAX_EXECUTABLE_BYTES: u64 = 64 * 1024 * 1024;
const HELPER_MODE_ARGUMENT: &str = "--self-update-helper";
const RESTART_READY_ARGUMENT: &str = "--self-update-restart-ready";
const HELPER_READY_TIMEOUT: Duration = Duration::from_secs(5);
const RESTART_READY_TIMEOUT: Duration = Duration::from_secs(15);
static UPDATE_NONCE: AtomicU64 = AtomicU64::new(0);

/// Reasons why preparing or applying an automatic update could not complete safely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelfUpdateError {
    /// Network requests failed or the response status was not successful.
    Network,
    /// The official release metadata does not match the expected contract.
    InvalidMetadata,
    /// The version selected by the user does not match the latest official release retrieved.
    SelectionMismatch,
    /// The response or release file exceeds the permitted size limit.
    TooLarge,
    /// The length of the downloaded executable or its SHA-256 hash does not match.
    Integrity,
    /// File preparation or cleanup operations failed.
    Io,
    /// The path or process information received by the helper is not in a safe format.
    InvalidPlan,
    /// The existing process did not terminate within the specified time limit.
    WaitFailed,
    /// Could not atomically replace the current executable with the verified executable.
    ReplaceFailed,
    /// Failed to launch the new executable.
    RelaunchFailed,
    /// Could not launch the separate update helper or confirm that it was ready.
    HelperStartFailed,
    /// Rollback failed after the failure to launch the new executable.
    RollbackFailed,
    /// Could not confirm that the new process exited after its readiness check failed.
    TerminationFailed,
}

/// An HTTPS response downloaded with a size limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadResponse {
    /// HTTP status code.
    pub status: u16,
    /// The final HTTPS URL after redirection.
    pub final_url: String,
    /// Response body read up to the configured limit.
    pub body: Vec<u8>,
}

/// The minimal HTTP interface needed for self-update.
pub trait SelfUpdateHttpClient: Send + Sync {
    /// Download an HTTPS URL within the given time and size limits.
    fn get(&self, url: &str, max_bytes: usize) -> Result<DownloadResponse, SelfUpdateError>;
}

/// The self-update HTTP client backed by the Windows trust store.
#[derive(Clone, Copy, Debug, Default)]
pub struct UreqSelfUpdateHttpClient;

impl SelfUpdateHttpClient for UreqSelfUpdateHttpClient {
    fn get(&self, url: &str, max_bytes: usize) -> Result<DownloadResponse, SelfUpdateError> {
        if !is_https_url(url) || max_bytes == 0 {
            return Err(SelfUpdateError::Network);
        }
        let max_bytes = u64::try_from(max_bytes).map_err(|_| SelfUpdateError::TooLarge)?;
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_global(Some(REQUEST_TIMEOUT))
            .max_redirects(5)
            .max_redirects_will_error(true)
            .user_agent(USER_AGENT)
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .build(),
            )
            .build();
        let agent = ureq::Agent::new_with_config(config);
        let mut response = agent
            .get(url)
            .call()
            .map_err(|_| SelfUpdateError::Network)?;
        let status = response.status().as_u16();
        let final_url = response.get_uri().to_string();
        if status / 100 != 2 || !is_trusted_download_url(&final_url) {
            return Err(SelfUpdateError::Network);
        }
        let body = read_download_body(response.body_mut(), max_bytes)?;
        Ok(DownloadResponse {
            status,
            final_url,
            body,
        })
    }
}

/// Read at most one extra byte to check for EOF, and return the body only if it fits within the
/// limit. `ureq::BodyWithConfig::limit` rejects even a body whose size is exactly the limit when
/// checking for EOF, so use `Read::take` to limit the read and check the actual length separately.
fn read_download_body(body: &mut ureq::Body, max_bytes: u64) -> Result<Vec<u8>, SelfUpdateError> {
    let read_limit = max_bytes.checked_add(1).ok_or(SelfUpdateError::TooLarge)?;
    let mut bytes = Vec::new();
    body.as_reader()
        .take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|_| SelfUpdateError::Network)?;
    if u64::try_from(bytes.len()).map_err(|_| SelfUpdateError::TooLarge)? > max_bytes {
        return Err(SelfUpdateError::TooLarge);
    }
    Ok(bytes)
}

/// Validated GitHub Release asset metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    /// The exact filename published to the release.
    pub name: String,
    /// The official GitHub release download HTTPS URL.
    pub download_url: String,
    /// The byte length published on GitHub metadata.
    pub size: u64,
}

/// An official CodexPeek release available for self-update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelfUpdateRelease {
    /// A stable SemVer greater than the currently running version.
    pub version: Version,
    /// GitHub tag in the form `v<version>` .
    pub tag_name: String,
    /// The official release page to display in the browser.
    pub release_url: String,
    /// The raw Windows x64 executable file to use for the replacement.
    pub executable: ReleaseAsset,
    /// The manifest providing checksums for the executable.
    pub checksums: ReleaseAsset,
}

/// Return the official GitHub API URL used to compare the latest release with the current version.
pub fn release_api_url() -> String {
    format!("https://api.github.com/repos/{RELEASE_REPOSITORY}/releases/latest")
}

/// Fetch the official latest release metadata and return a self-update only if its version is
/// newer.
pub fn fetch_available_self_update(
    client: &dyn SelfUpdateHttpClient,
    current_version: &str,
) -> Result<Option<SelfUpdateRelease>, SelfUpdateError> {
    let current_version =
        Version::parse(current_version).map_err(|_| SelfUpdateError::InvalidMetadata)?;
    let api_url = release_api_url();
    let response = client.get(&api_url, MAX_METADATA_BYTES)?;
    if response.status / 100 != 2 || response.final_url != api_url {
        return Err(SelfUpdateError::InvalidMetadata);
    }
    validate_release_metadata(&current_version, &response.body)
}

#[derive(Deserialize)]
struct ReleaseDto {
    tag_name: String,
    html_url: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<ReleaseAssetDto>,
}

#[derive(Deserialize)]
struct ReleaseAssetDto {
    name: String,
    browser_download_url: String,
    size: u64,
    state: String,
}

fn validate_release_metadata(
    current_version: &Version,
    body: &[u8],
) -> Result<Option<SelfUpdateRelease>, SelfUpdateError> {
    let release: ReleaseDto =
        serde_json::from_slice(body).map_err(|_| SelfUpdateError::InvalidMetadata)?;
    if release.draft || release.prerelease {
        return Err(SelfUpdateError::InvalidMetadata);
    }
    let version_text = release
        .tag_name
        .strip_prefix('v')
        .ok_or(SelfUpdateError::InvalidMetadata)?;
    let version = Version::parse(version_text).map_err(|_| SelfUpdateError::InvalidMetadata)?;
    if version.pre.is_empty()
        && version.build.is_empty()
        && release.tag_name == format!("v{version}")
        && release.html_url
            == format!(
                "https://github.com/{RELEASE_REPOSITORY}/releases/tag/{}",
                release.tag_name
            )
    {
        if version <= *current_version {
            return Ok(None);
        }
    } else {
        return Err(SelfUpdateError::InvalidMetadata);
    }

    let executable_name = raw_executable_asset_name(&version);
    let executable = exact_asset(&release.assets, &release.tag_name, &executable_name)?;
    let checksums = exact_asset(&release.assets, &release.tag_name, CHECKSUM_ASSET_NAME)?;
    if executable.size == 0
        || executable.size > MAX_EXECUTABLE_BYTES
        || checksums.size == 0
        || checksums.size > MAX_CHECKSUM_BYTES as u64
    {
        return Err(SelfUpdateError::TooLarge);
    }
    Ok(Some(SelfUpdateRelease {
        version,
        tag_name: release.tag_name,
        release_url: release.html_url,
        executable,
        checksums,
    }))
}

fn exact_asset(
    assets: &[ReleaseAssetDto],
    tag_name: &str,
    expected_name: &str,
) -> Result<ReleaseAsset, SelfUpdateError> {
    let matching = assets
        .iter()
        .filter(|asset| asset.name == expected_name)
        .collect::<Vec<_>>();
    if matching.len() != 1 {
        return Err(SelfUpdateError::InvalidMetadata);
    }
    let asset = matching[0];
    let expected_url = format!(
        "https://github.com/{RELEASE_REPOSITORY}/releases/download/{tag_name}/{expected_name}"
    );
    if asset.state != "uploaded" || asset.browser_download_url != expected_url {
        return Err(SelfUpdateError::InvalidMetadata);
    }
    Ok(ReleaseAsset {
        name: asset.name.clone(),
        download_url: asset.browser_download_url.clone(),
        size: asset.size,
    })
}

fn raw_executable_asset_name(version: &Version) -> String {
    format!("codex-peek-v{version}-windows-x86_64.exe")
}

/// A candidate replacement executable that has been verified and synced to disk at its destination
/// path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedExecutable {
    /// The path to the newly created staging file.
    pub path: PathBuf,
    /// The SHA-256 hash that the helper checks again immediately before replacement.
    pub sha256: [u8; 32],
    /// The size of the verified file.
    pub size: u64,
}

/// An update that has been downloaded and verified and whose temporary files are ready. Only
/// launching the helper remains.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedUpdateHelper {
    /// The official latest release, revalidated against the selected version.
    pub version: Version,
    /// The temporary helper EXE created by copying the current executable file.
    pub helper_path: PathBuf,
    /// The replacement plan to be passed to the helper mode.
    pub plan: HelperPlan,
}

/// A spawned update helper that has confirmed readiness for the update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnedUpdateHelper {
    /// The version the helper will install.
    pub version: Version,
    /// Path to the temporary helper executable to clean up after it exits.
    pub helper_path: PathBuf,
}

/// Recheck the update selected in the UI against the official latest release and prepare all files
/// needed for replacement.
///
/// Network and file I/O run on the calling thread, so the UI must call this function from a worker
/// thread. Success leaves the current process and executable untouched.
pub fn prepare_update_helper(
    client: &dyn SelfUpdateHttpClient,
    selected: &crate::AvailableUpdate,
    current_version: &str,
    current_executable: &Path,
    relaunch_args: Vec<OsString>,
) -> Result<PreparedUpdateHelper, SelfUpdateError> {
    let release = fetch_available_self_update(client, current_version)?
        .ok_or(SelfUpdateError::SelectionMismatch)?;
    if release.version != selected.version || release.release_url != selected.release_url {
        return Err(SelfUpdateError::SelectionMismatch);
    }
    if !current_executable.is_absolute() || !current_executable.is_file() {
        return Err(SelfUpdateError::InvalidPlan);
    }
    let target_parent = current_executable
        .parent()
        .ok_or(SelfUpdateError::InvalidPlan)?;
    let target_name = current_executable
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or(SelfUpdateError::InvalidPlan)?;
    let nonce = update_nonce();
    let staged = target_parent.join(format!(".{target_name}.update-{nonce}.tmp"));
    let backup = target_parent.join(format!(".{target_name}.backup-{nonce}.exe"));
    let helper_root = std::env::temp_dir().join("CodexPeek").join("updates");
    fs::create_dir_all(&helper_root).map_err(|_| SelfUpdateError::Io)?;
    let helper_path = helper_root.join(format!("codex-peek-update-helper-{nonce}.exe"));
    let ready_path = helper_root.join(format!("codex-peek-update-helper-{nonce}.ready"));
    let restart_ready_path = helper_root.join(format!("codex-peek-update-restart-{nonce}.ready"));

    let prepared = (|| {
        let verified = download_verified_executable(client, &release, &staged)?;
        copy_file_exclusively(current_executable, &helper_path)?;
        Ok(PreparedUpdateHelper {
            version: release.version,
            helper_path: helper_path.clone(),
            plan: HelperPlan {
                parent_pid: std::process::id(),
                target: current_executable.to_path_buf(),
                staged: verified.path,
                backup,
                ready: ready_path.clone(),
                restart_ready: restart_ready_path.clone(),
                expected_sha256: verified.sha256,
                expected_size: verified.size,
                relaunch_args,
            },
        })
    })();
    if prepared.is_err() {
        remove_file_if_present(&staged);
        remove_file_if_present(&helper_path);
        remove_file_if_present(&ready_path);
        remove_file_if_present(&restart_ready_path);
    }
    prepared
}

/// Start the prepared helper process and wait for its readiness signal up to the timeout.
///
/// On success, the caller must shut down the current app normally. The helper waits for the current
/// process to exit, then handles replacement, rollback, and relaunch.
pub fn spawn_prepared_update_helper(
    prepared: PreparedUpdateHelper,
) -> Result<SpawnedUpdateHelper, SelfUpdateError> {
    let arguments = prepared.plan.encode_arguments();
    let mut helper = match Command::new(&prepared.helper_path).args(arguments).spawn() {
        Ok(helper) => helper,
        Err(_) => {
            cleanup_unstarted_update(&prepared);
            return Err(SelfUpdateError::HelperStartFailed);
        }
    };
    let deadline = std::time::Instant::now() + HELPER_READY_TIMEOUT;
    while std::time::Instant::now() < deadline {
        match helper.try_wait() {
            Ok(Some(_)) => {
                cleanup_unstarted_update(&prepared);
                return Err(SelfUpdateError::HelperStartFailed);
            }
            Ok(None) => {}
            Err(_) => {
                let _ = helper.kill();
                let _ = helper.wait();
                cleanup_unstarted_update(&prepared);
                return Err(SelfUpdateError::HelperStartFailed);
            }
        }
        if ready_file_exists(&prepared.plan.ready) {
            return Ok(SpawnedUpdateHelper {
                version: prepared.version,
                helper_path: prepared.helper_path,
            });
        }
        thread::sleep(Duration::from_millis(25));
    }
    let _ = helper.kill();
    let _ = helper.wait();
    cleanup_unstarted_update(&prepared);
    Err(SelfUpdateError::HelperStartFailed)
}

/// Validate the selected release, download the update, copy the helper, and start it in one
/// operation.
pub fn prepare_and_spawn_update_helper(
    client: &dyn SelfUpdateHttpClient,
    selected: &crate::AvailableUpdate,
    current_version: &str,
    current_executable: &Path,
    relaunch_args: Vec<OsString>,
) -> Result<SpawnedUpdateHelper, SelfUpdateError> {
    let prepared = prepare_update_helper(
        client,
        selected,
        current_version,
        current_executable,
        relaunch_args,
    )?;
    spawn_prepared_update_helper(prepared)
}

/// Download the checksum manifest and raw EXE with size limits, and save the executable to a new
/// staging file.
pub fn download_verified_executable(
    client: &dyn SelfUpdateHttpClient,
    release: &SelfUpdateRelease,
    staging_path: &Path,
) -> Result<VerifiedExecutable, SelfUpdateError> {
    if !valid_staging_path(staging_path) {
        return Err(SelfUpdateError::InvalidPlan);
    }
    let manifest = client.get(&release.checksums.download_url, MAX_CHECKSUM_BYTES)?;
    validate_asset_response(&manifest, &release.checksums)?;
    let expected_sha256 = checksum_for_asset(&manifest.body, &release.executable.name)?;

    let executable_limit =
        usize::try_from(release.executable.size).map_err(|_| SelfUpdateError::TooLarge)?;
    let executable = client.get(&release.executable.download_url, executable_limit)?;
    validate_asset_response(&executable, &release.executable)?;
    let actual_sha256 = sha256_bytes(&executable.body);
    if actual_sha256 != expected_sha256 {
        return Err(SelfUpdateError::Integrity);
    }

    let write_result = (|| {
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .open(staging_path)
            .map_err(|_| SelfUpdateError::Io)?;
        file.write_all(&executable.body)
            .map_err(|_| SelfUpdateError::Io)?;
        file.flush().map_err(|_| SelfUpdateError::Io)?;
        file.sync_all().map_err(|_| SelfUpdateError::Io)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(staging_path);
        return Err(SelfUpdateError::Io);
    }
    Ok(VerifiedExecutable {
        path: staging_path.to_path_buf(),
        sha256: expected_sha256,
        size: release.executable.size,
    })
}

fn validate_asset_response(
    response: &DownloadResponse,
    asset: &ReleaseAsset,
) -> Result<(), SelfUpdateError> {
    if response.status / 100 != 2 || !is_trusted_download_url(&response.final_url) {
        return Err(SelfUpdateError::Network);
    }
    let actual_size = u64::try_from(response.body.len()).map_err(|_| SelfUpdateError::TooLarge)?;
    if actual_size != asset.size {
        return Err(SelfUpdateError::Integrity);
    }
    Ok(())
}

fn checksum_for_asset(body: &[u8], expected_name: &str) -> Result<[u8; 32], SelfUpdateError> {
    let text = std::str::from_utf8(body).map_err(|_| SelfUpdateError::Integrity)?;
    let mut result = None;
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some((hash, name)) = line.split_once("  ") else {
            return Err(SelfUpdateError::Integrity);
        };
        if hash.len() != 64
            || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            || name.is_empty()
            || name.contains(['/', '\\'])
        {
            return Err(SelfUpdateError::Integrity);
        }
        if name == expected_name {
            if result.is_some() {
                return Err(SelfUpdateError::Integrity);
            }
            result = Some(parse_sha256(hash)?);
        }
    }
    result.ok_or(SelfUpdateError::Integrity)
}

fn parse_sha256(value: &str) -> Result<[u8; 32], SelfUpdateError> {
    let mut bytes = [0_u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|_| SelfUpdateError::Integrity)?;
    }
    Ok(bytes)
}

fn sha256_bytes(body: &[u8]) -> [u8; 32] {
    Sha256::digest(body).into()
}

fn sha256_file(path: &Path) -> Result<([u8; 32], u64), SelfUpdateError> {
    let mut file = File::open(path).map_err(|_| SelfUpdateError::Io)?;
    let mut hasher = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|_| SelfUpdateError::Io)?;
        if read == 0 {
            break;
        }
        total = total
            .checked_add(u64::try_from(read).map_err(|_| SelfUpdateError::TooLarge)?)
            .ok_or(SelfUpdateError::TooLarge)?;
        if total > MAX_EXECUTABLE_BYTES {
            return Err(SelfUpdateError::TooLarge);
        }
        hasher.update(&buffer[..read]);
    }
    Ok((hasher.finalize().into(), total))
}

fn valid_staging_path(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some()
        && path.parent().is_some_and(Path::is_absolute)
        && !path.exists()
}

/// A detached helper process's atomic replacement plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperPlan {
    /// Process ID of the running CodexPeek instance whose exit the helper must wait for.
    pub parent_pid: u32,
    /// The absolute path to the original executable file.
    pub target: PathBuf,
    /// The staging file in the same directory, already downloaded and verified.
    pub staged: PathBuf,
    /// The backup file in the same directory, to be restored in case of replacement failure.
    pub backup: PathBuf,
    /// Dedicated file used by the helper to signal readiness to the parent after validating the
    /// arguments.
    pub ready: PathBuf,
    /// Dedicated file used to notify the helper that the new executable has finished initializing
    /// its UI.
    pub restart_ready: PathBuf,
    /// The verified SHA-256 of the staging file.
    pub expected_sha256: [u8; 32],
    /// The verified byte length of the staging file.
    pub expected_size: u64,
    /// The safe application execution arguments to be passed after the update.
    pub relaunch_args: Vec<OsString>,
}

impl HelperPlan {
    /// Serialize the plan as internal helper-mode arguments, preserving Unicode paths without loss.
    pub fn encode_arguments(&self) -> Vec<OsString> {
        let mut arguments = vec![
            OsString::from(HELPER_MODE_ARGUMENT),
            OsString::from("--parent-pid"),
            OsString::from(self.parent_pid.to_string()),
            OsString::from("--target"),
            self.target.as_os_str().to_owned(),
            OsString::from("--staged"),
            self.staged.as_os_str().to_owned(),
            OsString::from("--backup"),
            self.backup.as_os_str().to_owned(),
            OsString::from("--ready"),
            self.ready.as_os_str().to_owned(),
            OsString::from("--restart-ready"),
            self.restart_ready.as_os_str().to_owned(),
            OsString::from("--sha256"),
            OsString::from(format_sha256(self.expected_sha256)),
            OsString::from("--size"),
            OsString::from(self.expected_size.to_string()),
            OsString::from("--"),
        ];
        arguments.extend(self.relaunch_args.iter().cloned());
        arguments
    }

    /// Strictly parse only the internal helper-mode plan from the app's raw `OsString` arguments.
    ///
    /// Return `Ok(None)` if the first argument is not the helper marker, and `InvalidPlan` if the
    /// remaining arguments deviate from the required format. This separates ordinary app arguments
    /// from helper arguments.
    pub fn decode_arguments(
        arguments: impl IntoIterator<Item = OsString>,
    ) -> Result<Option<Self>, SelfUpdateError> {
        let arguments = arguments.into_iter().collect::<Vec<_>>();
        if arguments.first().and_then(|value| value.to_str()) != Some(HELPER_MODE_ARGUMENT) {
            return Ok(None);
        }
        if arguments.len() < 18
            || arguments[1] != "--parent-pid"
            || arguments[3] != "--target"
            || arguments[5] != "--staged"
            || arguments[7] != "--backup"
            || arguments[9] != "--ready"
            || arguments[11] != "--restart-ready"
            || arguments[13] != "--sha256"
            || arguments[15] != "--size"
            || arguments[17] != "--"
        {
            return Err(SelfUpdateError::InvalidPlan);
        }
        let parent_pid = parse_os_number::<u32>(&arguments[2])?;
        let expected_sha256 =
            parse_sha256(arguments[14].to_str().ok_or(SelfUpdateError::InvalidPlan)?)
                .map_err(|_| SelfUpdateError::InvalidPlan)?;
        let expected_size = parse_os_number::<u64>(&arguments[16])?;
        let plan = Self {
            parent_pid,
            target: PathBuf::from(&arguments[4]),
            staged: PathBuf::from(&arguments[6]),
            backup: PathBuf::from(&arguments[8]),
            ready: PathBuf::from(&arguments[10]),
            restart_ready: PathBuf::from(&arguments[12]),
            expected_sha256,
            expected_size,
            relaunch_args: arguments[18..].to_vec(),
        };
        plan.validate()?;
        Ok(Some(plan))
    }

    fn validate(&self) -> Result<(), SelfUpdateError> {
        let parent = self.target.parent().ok_or(SelfUpdateError::InvalidPlan)?;
        let relaunch_args_are_valid = self.relaunch_args.is_empty()
            || (self.relaunch_args.len() == 1
                && self.relaunch_args[0].to_str() == Some("--startup"));
        if self.parent_pid == 0
            || !self.target.is_absolute()
            || !self.staged.is_absolute()
            || !self.backup.is_absolute()
            || !self.ready.is_absolute()
            || !self.restart_ready.is_absolute()
            || self.staged.parent() != Some(parent)
            || self.backup.parent() != Some(parent)
            || self.target == self.staged
            || self.target == self.backup
            || self.staged == self.backup
            || self.ready == self.target
            || self.ready == self.staged
            || self.ready == self.backup
            || self.restart_ready == self.target
            || self.restart_ready == self.staged
            || self.restart_ready == self.backup
            || self.restart_ready == self.ready
            || self.restart_ready.exists()
            || !relaunch_args_are_valid
            || self.expected_size == 0
            || self.expected_size > MAX_EXECUTABLE_BYTES
        {
            return Err(SelfUpdateError::InvalidPlan);
        }
        Ok(())
    }
}

/// An interface that separates the helper's replacement sequence from the operating system so
/// failure paths can be unit-tested.
pub trait SelfUpdateProcess {
    /// Waits for the exact child process to report UI readiness while confirming it stays alive.
    fn wait_for_restart_ready(
        &mut self,
        restart_ready: &Path,
        timeout: Duration,
    ) -> Result<(), SelfUpdateError>;
    /// Terminates the exact child process and returns only after its exit is confirmed.
    fn terminate_and_wait(&mut self) -> Result<(), SelfUpdateError>;
}

pub trait SelfUpdatePlatform {
    /// Wait for the existing process to exit, up to the timeout.
    fn wait_for_exit(&self, process_id: u32, timeout: Duration) -> Result<(), SelfUpdateError>;
    /// Replace the target with the staging file while preserving the original target as a backup.
    fn replace_with_backup(
        &self,
        target: &Path,
        staged: &Path,
        backup: &Path,
    ) -> Result<(), SelfUpdateError>;
    /// Rolls back to the target by restoring the backup if the new file start fails.
    fn rollback(&self, target: &Path, backup: &Path) -> Result<(), SelfUpdateError>;
    /// Asynchronously restarts the target executable.
    fn relaunch(
        &self,
        target: &Path,
        arguments: &[OsString],
        restart_ready: Option<&Path>,
    ) -> Result<Box<dyn SelfUpdateProcess>, SelfUpdateError>;
    /// Removes the backup file after a successful replacement, as it is no longer needed.
    fn remove_backup(&self, backup: &Path) -> Result<(), SelfUpdateError>;
}

/// The helper's final outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperOutcome {
    /// The executable was successfully replaced and restarted.
    Updated,
    /// The new executable restart failed, and the original executable was restored and restarted.
    RolledBack,
}

/// Apply the verified plan using the Windows update helper sequence.
pub fn native_update_helper(plan: &HelperPlan) -> Result<HelperOutcome, SelfUpdateError> {
    apply_update_helper(&NativeSelfUpdatePlatform, plan)
}

/// Handle helper mode from the app's raw launch arguments.
///
/// Return `Ok(None)` for a normal launch. In helper mode, durably create the readiness file, wait
/// for the existing process to exit, then apply the replacement. Call this before any lossy
/// conversion of the app's `OsString` arguments and before acquiring the single-instance lock.
pub fn run_update_helper_mode(
    arguments: impl IntoIterator<Item = OsString>,
) -> Result<Option<HelperOutcome>, SelfUpdateError> {
    let Some(plan) = HelperPlan::decode_arguments(arguments)? else {
        return Ok(None);
    };
    verify_helper_plan(&plan)?;
    write_ready_file(&plan.ready)?;
    let result = apply_verified_update_helper(&NativeSelfUpdatePlatform, &plan);
    remove_file_if_present(&plan.ready);
    remove_file_if_present(&plan.restart_ready);
    if let Ok(helper_path) = std::env::current_exe() {
        schedule_helper_cleanup(&helper_path);
    }
    result.map(Some)
}

/// Wait, replace, roll back, and relaunch through the injected platform interface, in that order.
pub fn apply_update_helper(
    platform: &dyn SelfUpdatePlatform,
    plan: &HelperPlan,
) -> Result<HelperOutcome, SelfUpdateError> {
    verify_helper_plan(plan)?;
    apply_verified_update_helper(platform, plan)
}

fn verify_helper_plan(plan: &HelperPlan) -> Result<(), SelfUpdateError> {
    plan.validate()?;
    let (actual_sha256, actual_size) = sha256_file(&plan.staged)?;
    if actual_sha256 != plan.expected_sha256 || actual_size != plan.expected_size {
        return Err(SelfUpdateError::Integrity);
    }
    Ok(())
}

fn apply_verified_update_helper(
    platform: &dyn SelfUpdatePlatform,
    plan: &HelperPlan,
) -> Result<HelperOutcome, SelfUpdateError> {
    platform.wait_for_exit(plan.parent_pid, HELPER_WAIT_TIMEOUT)?;
    // The staged file remains writable while the parent is shutting down, so bind the bytes
    // again immediately before the irreversible replacement step.
    if verify_helper_plan(plan).is_err() {
        platform
            .relaunch(&plan.target, &plan.relaunch_args, None)
            .map_err(|_| SelfUpdateError::RelaunchFailed)?;
        return Ok(HelperOutcome::RolledBack);
    }
    if platform
        .replace_with_backup(&plan.target, &plan.staged, &plan.backup)
        .is_err()
    {
        platform
            .relaunch(&plan.target, &plan.relaunch_args, None)
            .map_err(|_| SelfUpdateError::RelaunchFailed)?;
        return Ok(HelperOutcome::RolledBack);
    }
    if let Ok(mut process) =
        platform.relaunch(&plan.target, &plan.relaunch_args, Some(&plan.restart_ready))
    {
        if process
            .wait_for_restart_ready(&plan.restart_ready, RESTART_READY_TIMEOUT)
            .is_ok()
        {
            let _ = platform.remove_backup(&plan.backup);
            remove_file_if_present(&plan.restart_ready);
            return Ok(HelperOutcome::Updated);
        }
        process
            .terminate_and_wait()
            .map_err(|_| SelfUpdateError::TerminationFailed)?;
    }
    platform
        .rollback(&plan.target, &plan.backup)
        .map_err(|_| SelfUpdateError::RollbackFailed)?;
    platform
        .relaunch(&plan.target, &plan.relaunch_args, None)
        .map_err(|_| SelfUpdateError::RelaunchFailed)?;
    remove_file_if_present(&plan.restart_ready);
    Ok(HelperOutcome::RolledBack)
}

fn parse_os_number<T>(value: &OsString) -> Result<T, SelfUpdateError>
where
    T: std::str::FromStr,
{
    value
        .to_str()
        .ok_or(SelfUpdateError::InvalidPlan)?
        .parse()
        .map_err(|_| SelfUpdateError::InvalidPlan)
}

fn format_sha256(value: [u8; 32]) -> String {
    use std::fmt::Write as _;

    let mut text = String::with_capacity(64);
    for byte in value {
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

fn update_nonce() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let counter = UPDATE_NONCE.fetch_add(1, Ordering::Relaxed);
    format!("{}-{timestamp:x}-{counter:x}", std::process::id())
}

fn copy_file_exclusively(source: &Path, destination: &Path) -> Result<(), SelfUpdateError> {
    let mut source = File::open(source).map_err(|_| SelfUpdateError::Io)?;
    let mut destination_file = File::options()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|_| SelfUpdateError::Io)?;
    let copy_result = (|| {
        std::io::copy(&mut source, &mut destination_file).map_err(|_| SelfUpdateError::Io)?;
        destination_file.flush().map_err(|_| SelfUpdateError::Io)?;
        destination_file.sync_all().map_err(|_| SelfUpdateError::Io)
    })();
    if copy_result.is_err() {
        remove_file_if_present(destination);
    }
    copy_result
}

fn write_ready_file(path: &Path) -> Result<(), SelfUpdateError> {
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| SelfUpdateError::Io)?;
    file.write_all(b"ready\n")
        .map_err(|_| SelfUpdateError::Io)?;
    file.flush().map_err(|_| SelfUpdateError::Io)?;
    file.sync_all().map_err(|_| SelfUpdateError::Io)
}

fn ready_file_exists(path: &Path) -> bool {
    fs::read(path).is_ok_and(|contents| contents == b"ready\n")
}

/// Removes the private restart handshake argument before normal launch-mode parsing.
pub fn take_restart_ready_argument(
    arguments: &mut Vec<OsString>,
) -> Result<Option<PathBuf>, SelfUpdateError> {
    let marker_positions = arguments
        .iter()
        .enumerate()
        .filter_map(|(index, value)| (value == RESTART_READY_ARGUMENT).then_some(index))
        .collect::<Vec<_>>();
    if marker_positions.is_empty() {
        return Ok(None);
    }
    if marker_positions.len() != 1 || marker_positions[0] + 2 != arguments.len() {
        return Err(SelfUpdateError::InvalidPlan);
    }
    let path = PathBuf::from(arguments.pop().ok_or(SelfUpdateError::InvalidPlan)?);
    let marker = arguments.pop().ok_or(SelfUpdateError::InvalidPlan)?;
    if marker != RESTART_READY_ARGUMENT || !valid_restart_ready_path(&path) {
        return Err(SelfUpdateError::InvalidPlan);
    }
    Ok(Some(path))
}

/// Signals that the relaunched app has created its tray/UI successfully.
pub fn signal_restart_ready(path: &Path) -> Result<(), SelfUpdateError> {
    if !valid_restart_ready_path(path) {
        return Err(SelfUpdateError::InvalidPlan);
    }
    write_ready_file(path)
}

fn valid_restart_ready_path(path: &Path) -> bool {
    let expected_parent = std::env::temp_dir().join("CodexPeek").join("updates");
    path.is_absolute()
        && path.parent() == Some(expected_parent.as_path())
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.starts_with("codex-peek-update-restart-") && name.ends_with(".ready")
            })
        && !path.exists()
}

fn cleanup_unstarted_update(prepared: &PreparedUpdateHelper) {
    remove_file_if_present(&prepared.plan.staged);
    remove_file_if_present(&prepared.plan.ready);
    remove_file_if_present(&prepared.plan.restart_ready);
    remove_file_if_present(&prepared.helper_path);
}

fn remove_file_if_present(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {}
    }
}

#[cfg(windows)]
fn schedule_helper_cleanup(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        core::PCWSTR,
        Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT},
    };

    let path = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let _ = unsafe {
        MoveFileExW(
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    };
}

#[cfg(not(windows))]
fn schedule_helper_cleanup(_path: &Path) {}

#[derive(Clone, Copy, Debug, Default)]
struct NativeSelfUpdatePlatform;

impl SelfUpdatePlatform for NativeSelfUpdatePlatform {
    fn wait_for_exit(&self, process_id: u32, timeout: Duration) -> Result<(), SelfUpdateError> {
        wait_for_process_exit(process_id, timeout)
    }

    fn replace_with_backup(
        &self,
        target: &Path,
        staged: &Path,
        backup: &Path,
    ) -> Result<(), SelfUpdateError> {
        if !target.is_file() || !staged.is_file() || backup.exists() {
            return Err(SelfUpdateError::ReplaceFailed);
        }
        replace_file(target, staged, Some(backup)).map_err(|_| SelfUpdateError::ReplaceFailed)
    }

    fn rollback(&self, target: &Path, backup: &Path) -> Result<(), SelfUpdateError> {
        if !target.is_file() || !backup.is_file() {
            return Err(SelfUpdateError::RollbackFailed);
        }
        replace_file(target, backup, None).map_err(|_| SelfUpdateError::RollbackFailed)
    }

    fn relaunch(
        &self,
        target: &Path,
        arguments: &[OsString],
        restart_ready: Option<&Path>,
    ) -> Result<Box<dyn SelfUpdateProcess>, SelfUpdateError> {
        let mut command = Command::new(target);
        command.args(arguments);
        if let Some(path) = restart_ready {
            command.arg(RESTART_READY_ARGUMENT).arg(path);
        }
        command
            .spawn()
            .map(|child| Box::new(NativeSelfUpdateProcess { child }) as Box<dyn SelfUpdateProcess>)
            .map_err(|_| SelfUpdateError::RelaunchFailed)
    }

    fn remove_backup(&self, backup: &Path) -> Result<(), SelfUpdateError> {
        fs::remove_file(backup).map_err(|_| SelfUpdateError::Io)
    }
}

struct NativeSelfUpdateProcess {
    child: Child,
}

impl SelfUpdateProcess for NativeSelfUpdateProcess {
    fn wait_for_restart_ready(
        &mut self,
        restart_ready: &Path,
        timeout: Duration,
    ) -> Result<(), SelfUpdateError> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self
                .child
                .try_wait()
                .map_err(|_| SelfUpdateError::RelaunchFailed)?
                .is_some()
            {
                return Err(SelfUpdateError::RelaunchFailed);
            }
            if ready_file_exists(restart_ready) {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Err(SelfUpdateError::RelaunchFailed);
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn terminate_and_wait(&mut self) -> Result<(), SelfUpdateError> {
        if self
            .child
            .try_wait()
            .map_err(|_| SelfUpdateError::TerminationFailed)?
            .is_some()
        {
            return Ok(());
        }
        self.child
            .kill()
            .map_err(|_| SelfUpdateError::TerminationFailed)?;
        self.child
            .wait()
            .map(|_| ())
            .map_err(|_| SelfUpdateError::TerminationFailed)
    }
}

#[cfg(windows)]
fn wait_for_process_exit(process_id: u32, timeout: Duration) -> Result<(), SelfUpdateError> {
    use windows::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
    };

    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, process_id) }
        .map_err(|_| SelfUpdateError::WaitFailed)?;
    let milliseconds = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    let result = unsafe { WaitForSingleObject(handle, milliseconds) };
    let _ = unsafe { CloseHandle(handle) };
    (result == WAIT_OBJECT_0)
        .then_some(())
        .ok_or(SelfUpdateError::WaitFailed)
}

#[cfg(not(windows))]
fn wait_for_process_exit(_process_id: u32, _timeout: Duration) -> Result<(), SelfUpdateError> {
    Err(SelfUpdateError::WaitFailed)
}

#[cfg(windows)]
fn replace_file(target: &Path, replacement: &Path, backup: Option<&Path>) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        core::PCWSTR,
        Win32::Storage::FileSystem::{ReplaceFileW, REPLACEFILE_WRITE_THROUGH},
    };

    fn wide_path(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    let target = wide_path(target);
    let replacement = wide_path(replacement);
    let backup = backup.map(wide_path);
    let backup_pointer = backup
        .as_ref()
        .map_or(PCWSTR::null(), |value| PCWSTR(value.as_ptr()));
    unsafe {
        ReplaceFileW(
            PCWSTR(target.as_ptr()),
            PCWSTR(replacement.as_ptr()),
            backup_pointer,
            REPLACEFILE_WRITE_THROUGH,
            None,
            None,
        )
        .map_err(|error| std::io::Error::from_raw_os_error(error.code().0))
    }
}

#[cfg(not(windows))]
fn replace_file(target: &Path, replacement: &Path, backup: Option<&Path>) -> std::io::Result<()> {
    if let Some(backup) = backup {
        fs::rename(target, backup)?;
        if let Err(error) = fs::rename(replacement, target) {
            let _ = fs::rename(backup, target);
            return Err(error);
        }
        Ok(())
    } else {
        fs::rename(replacement, target)
    }
}

fn is_https_url(value: &str) -> bool {
    value
        .parse::<ureq::http::Uri>()
        .ok()
        .is_some_and(|uri| uri.scheme_str() == Some("https") && uri.host().is_some())
}

fn is_trusted_download_url(value: &str) -> bool {
    value.parse::<ureq::http::Uri>().ok().is_some_and(|uri| {
        uri.scheme_str() == Some("https")
            && matches!(
                uri.host(),
                Some("api.github.com")
                    | Some("github.com")
                    | Some("release-assets.githubusercontent.com")
                    | Some("objects.githubusercontent.com")
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_body_accepts_the_exact_limit_with_known_or_unknown_length() {
        let bytes = b"release executable";
        for mut body in [
            ureq::Body::builder().data(bytes.to_vec()),
            ureq::Body::builder().reader(std::io::Cursor::new(bytes.to_vec())),
        ] {
            assert_eq!(
                read_download_body(&mut body, bytes.len() as u64),
                Ok(bytes.to_vec())
            );
        }
    }

    #[test]
    fn download_body_accepts_below_limit_and_rejects_oversized_responses() {
        for length in [0, 3, 5, 100] {
            let mut body = ureq::Body::builder().data(vec![b'x'; length]);
            let expected = if length <= 4 {
                Ok(vec![b'x'; length])
            } else {
                Err(SelfUpdateError::TooLarge)
            };
            assert_eq!(read_download_body(&mut body, 4), expected);
        }
    }

    #[test]
    fn download_body_preserves_transport_failure_classification() {
        struct BrokenReader;
        impl Read for BrokenReader {
            fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset))
            }
        }
        let mut body = ureq::Body::builder().reader(BrokenReader);
        assert_eq!(
            read_download_body(&mut body, 4),
            Err(SelfUpdateError::Network)
        );
    }

    #[test]
    fn download_body_bounds_an_unending_stream_and_rejects_limit_overflow() {
        use std::sync::Arc;

        struct CountingReader(Arc<AtomicU64>);
        impl Read for CountingReader {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                buffer.fill(b'x');
                self.0.fetch_add(buffer.len() as u64, Ordering::Relaxed);
                Ok(buffer.len())
            }
        }
        let count = Arc::new(AtomicU64::new(0));
        let mut body = ureq::Body::builder().reader(CountingReader(count.clone()));
        assert_eq!(
            read_download_body(&mut body, 4),
            Err(SelfUpdateError::TooLarge)
        );
        assert_eq!(count.load(Ordering::Relaxed), 5);
        assert_eq!(
            read_download_body(&mut body, u64::MAX),
            Err(SelfUpdateError::TooLarge)
        );
        assert_eq!(count.load(Ordering::Relaxed), 5);
    }

    #[test]
    fn checksum_parser_requires_one_exact_safe_asset_name() {
        let body = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  other.zip\n\
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  app.exe\n";
        assert_eq!(checksum_for_asset(body, "app.exe"), Ok([0xbb; 32]));
        assert_eq!(
            checksum_for_asset(b"bad  app.exe\n", "app.exe"),
            Err(SelfUpdateError::Integrity)
        );
        assert_eq!(
            checksum_for_asset(
                b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  dir/app.exe\n",
                "dir/app.exe"
            ),
            Err(SelfUpdateError::Integrity)
        );
    }

    #[test]
    fn trusted_download_urls_never_allow_http_or_unrelated_hosts() {
        assert!(is_trusted_download_url("https://github.com/a/b"));
        assert!(is_trusted_download_url(
            "https://api.github.com/repos/a/b/releases/latest"
        ));
        assert!(is_trusted_download_url(
            "https://release-assets.githubusercontent.com/file?token=redacted"
        ));
        assert!(!is_trusted_download_url("http://github.com/a/b"));
        assert!(!is_trusted_download_url("https://github.com.evil.test/a/b"));
    }
}
