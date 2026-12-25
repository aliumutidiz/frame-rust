//! Zero-dependency native Windows (`WinHttp`) auto-update checker & `.msi` installer launcher
//! backed by GitHub Releases (`aliumutidiz/frame-rust`).

#[cfg(windows)]
use std::ffi::c_void;
#[cfg(any(windows, test))]
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
#[cfg(windows)]
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders,
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption,
};
#[cfg(windows)]
use windows::core::PCWSTR;

/// GitHub repository queried for official releases.
pub const GITHUB_REPO_OWNER: &str = "aliumutidiz";
/// GitHub repository name queried for official releases.
pub const GITHUB_REPO_NAME: &str = "frame-rust";
/// Current compiled application version (`Cargo.toml`).
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Result of checking GitHub Releases for a newer version.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    /// Currently running application version (e.g. `"1.0.0"`).
    pub current_version: String,
    /// Latest release tag reported by GitHub (e.g. `"v1.1.0"`).
    pub latest_version: Option<String>,
    /// True strictly when `latest_version > current_version`.
    pub update_available: bool,
    /// Direct download URL for the preferred `.msi` installer (if attached to the release).
    pub msi_url: Option<String>,
    /// Suggested filename for the `.msi` installer.
    pub msi_name: Option<String>,
    /// Reported `.msi` asset size in bytes (from GitHub Releases metadata), if available.
    pub msi_size_bytes: Option<u64>,
    /// Expected lowercase hex SHA-256 of the `.msi` asset (from GitHub Releases `digest`), if available.
    pub msi_sha256: Option<String>,
    /// Direct download URL for the release's `SHA256SUMS.txt` checksum manifest, if attached.
    pub sha256sums_url: Option<String>,
    /// GitHub Release HTML page URL.
    pub release_url: Option<String>,
    /// Short human-readable summary of release notes.
    pub release_notes: String,
    /// Non-empty when the network check failed.
    pub error: Option<String>,
}

/// Live streaming download/install progress event pushed to the Update Modal UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDownloadProgress {
    /// `"connecting"` | `"downloading"` | `"verifying"` | `"launching"` | `"error"`
    pub stage: String,
    /// Progress percentage (`0..=100`).
    pub percent: u8,
    /// Bytes downloaded so far.
    pub downloaded_bytes: u64,
    /// Total expected bytes (`0` if server omitted `Content-Length`).
    pub total_bytes: u64,
    /// Human-readable status text.
    pub message: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

/// Parsed SemVer core + pre-release flag (`major.minor.patch[-pre]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemVer {
    /// Major version component.
    pub major: u32,
    /// Minor version component.
    pub minor: u32,
    /// Patch version component.
    pub patch: u32,
    /// True if a `-alpha`/`-beta`/`-rc` suffix was present.
    pub is_prerelease: bool,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.major, self.minor, self.patch, !self.is_prerelease).cmp(&(
            other.major,
            other.minor,
            other.patch,
            !other.is_prerelease,
        ))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Parses a SemVer string such as `"v1.0.0"`, `"0.2.1-beta"`, or `"1.2.3"`.
#[must_use]
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let (core, is_prerelease) = match trimmed.split_once('-') {
        Some((c, _)) => (c, true),
        None => (trimmed, false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some(SemVer {
        major,
        minor,
        patch,
        is_prerelease,
    })
}

/// Queries GitHub Releases API for the latest official `frame-rust` release.
#[must_use]
pub fn check_for_updates() -> UpdateCheckResult {
    let path = format!("/repos/{GITHUB_REPO_OWNER}/{GITHUB_REPO_NAME}/releases/latest");
    match winhttp_https_get_bytes("api.github.com", &path, true) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let result = parse_github_release_json(&text, CURRENT_VERSION);
            #[cfg(target_os = "linux")]
            let result = without_installer(result);
            result
        }
        Err(err) => UpdateCheckResult {
            current_version: CURRENT_VERSION.to_string(),
            latest_version: None,
            update_available: false,
            msi_url: None,
            msi_name: None,
            msi_size_bytes: None,
            msi_sha256: None,
            sha256sums_url: None,
            release_url: Some(format!(
                "https://github.com/{GITHUB_REPO_OWNER}/{GITHUB_REPO_NAME}/releases"
            )),
            release_notes: String::new(),
            error: Some(err),
        },
    }
}

/// Self-update is disabled on Linux: drop the Windows installer fields so the UI only offers
/// the release page.
#[cfg(target_os = "linux")]
fn without_installer(mut result: UpdateCheckResult) -> UpdateCheckResult {
    result.msi_url = None;
    result.msi_name = None;
    result.msi_size_bytes = None;
    result.msi_sha256 = None;
    result.sha256sums_url = None;
    result
}

/// Parses a GitHub Releases API JSON payload and compares it against `current_version`.
#[must_use]
pub fn parse_github_release_json(json: &str, current_version: &str) -> UpdateCheckResult {
    let parsed: GithubRelease = match serde_json::from_str(json) {
        Ok(r) => r,
        Err(err) => {
            return UpdateCheckResult {
                current_version: current_version.to_string(),
                latest_version: None,
                update_available: false,
                msi_url: None,
                msi_name: None,
                msi_size_bytes: None,
                msi_sha256: None,
                sha256sums_url: None,
                release_url: Some(format!(
                    "https://github.com/{GITHUB_REPO_OWNER}/{GITHUB_REPO_NAME}/releases"
                )),
                release_notes: String::new(),
                error: Some(format!("failed to parse GitHub release metadata: {err}")),
            };
        }
    };

    if parsed.draft {
        return UpdateCheckResult {
            current_version: current_version.to_string(),
            latest_version: None,
            update_available: false,
            msi_url: None,
            msi_name: None,
            msi_size_bytes: None,
            msi_sha256: None,
            sha256sums_url: None,
            release_url: Some(parsed.html_url),
            release_notes: String::new(),
            error: None,
        };
    }

    let current_sv = parse_semver(current_version);
    let latest_sv = parse_semver(&parsed.tag_name).map(|mut sv| {
        if parsed.prerelease {
            sv.is_prerelease = true;
        }
        sv
    });
    let update_available = match (current_sv, latest_sv) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    };

    let msi_asset = parsed
        .assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(".msi"));
    let sums_asset = parsed
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"));
    let msi_sha256 = msi_asset
        .and_then(|a| a.digest.as_deref())
        .and_then(parse_github_sha256_digest);

    let summary_notes: String = parsed
        .body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(8)
        .collect::<Vec<_>>()
        .join("\n");

    UpdateCheckResult {
        current_version: current_version.to_string(),
        latest_version: Some(parsed.tag_name),
        update_available,
        msi_url: msi_asset.map(|a| a.browser_download_url.clone()),
        msi_name: msi_asset.map(|a| a.name.clone()),
        msi_size_bytes: msi_asset.and_then(|a| (a.size > 0).then_some(a.size)),
        msi_sha256,
        sha256sums_url: sums_asset.map(|a| a.browser_download_url.clone()),
        release_url: if parsed.html_url.is_empty() {
            Some(format!(
                "https://github.com/{GITHUB_REPO_OWNER}/{GITHUB_REPO_NAME}/releases"
            ))
        } else {
            Some(parsed.html_url)
        },
        release_notes: summary_notes,
        error: None,
    }
}

/// Returns `true` when the currently running `frame-rust.exe` appears to be running from a
/// portable `.zip` extraction rather than the standard per-user MSI install directory
/// (`%LOCALAPPDATA%\Programs\frame-rust\`, or legacy `%LOCALAPPDATA%\frame-rust\`). Portable
/// builds open the release page instead of running `msiexec` so updating never creates a duplicate
/// installation.
#[cfg(windows)]
#[must_use]
pub fn is_portable_install() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    is_portable_exe_path(
        &exe,
        std::env::var_os("LOCALAPPDATA").as_deref(),
        std::env::var_os("ProgramFiles").as_deref(),
    )
}

/// Always `true` on Linux: there is no self-update, so the UI opens the release page.
#[cfg(target_os = "linux")]
#[must_use]
pub const fn is_portable_install() -> bool {
    true
}

#[cfg(windows)]
fn is_portable_exe_path(
    exe: &Path,
    local_appdata: Option<&std::ffi::OsStr>,
    program_files: Option<&std::ffi::OsStr>,
) -> bool {
    let Some(exe_parent) = exe.parent() else {
        return false;
    };
    let exe_norm = exe_parent
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    let exe_trimmed = exe_norm.trim_end_matches('\\');

    let mut msi_roots: Vec<PathBuf> = Vec::new();
    if let Some(la) = local_appdata {
        let base = PathBuf::from(la);
        // Current WiX v5 per-user installer directory (`installer/frame-rust.wxs`).
        msi_roots.push(base.join("Programs").join("frame-rust"));
        // Legacy per-user path.
        msi_roots.push(base.join("frame-rust"));
    }
    if let Some(pf) = program_files {
        msi_roots.push(PathBuf::from(pf).join("frame-rust"));
    }
    if msi_roots.is_empty() {
        return false;
    }

    !msi_roots.iter().any(|root| {
        let root_norm = root
            .to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase();
        let root_trimmed = root_norm.trim_end_matches('\\');
        exe_trimmed == root_trimmed || exe_trimmed.starts_with(&format!("{root_trimmed}\\"))
    })
}

/// Downloads a SHA-256-verified `.msi` installer from GitHub Releases into
/// `%TEMP%\frame-rust-updates\` without launching it yet (so the caller can shut down all
/// running executables cleanly first).
#[cfg(windows)]
pub fn download_msi_with_progress<F>(
    msi_url: &str,
    msi_name: Option<&str>,
    expected_size_bytes: Option<u64>,
    expected_sha256: Option<&str>,
    sha256sums_url: Option<&str>,
    mut on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(UpdateDownloadProgress),
{
    let expected_total = expected_size_bytes.unwrap_or(0);
    on_progress(UpdateDownloadProgress {
        stage: "connecting".to_string(),
        percent: 0,
        downloaded_bytes: 0,
        total_bytes: expected_total,
        message: "Connecting to GitHub Releases…".to_string(),
    });

    let (host, path) = match parse_trusted_github_https_url(msi_url) {
        Ok(v) => v,
        Err(err) => {
            on_progress(UpdateDownloadProgress {
                stage: "error".to_string(),
                percent: 0,
                downloaded_bytes: 0,
                total_bytes: expected_total,
                message: err.clone(),
            });
            return Err(err);
        }
    };

    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let mut last_pct: u8 = 255;
    let bytes = match winhttp_https_get_bytes_streaming(
        &host,
        &path,
        false,
        expected_total,
        |downloaded, total| {
            let pct = downloaded
                .saturating_mul(95)
                .checked_div(total)
                .map_or(0, |v| v.min(95) as u8);
            if pct != last_pct || last_emit.elapsed() >= Duration::from_millis(60) {
                last_pct = pct;
                last_emit = Instant::now();
                on_progress(UpdateDownloadProgress {
                    stage: "downloading".to_string(),
                    percent: pct.max(1),
                    downloaded_bytes: downloaded,
                    total_bytes: total,
                    message: "Downloading Windows installer…".to_string(),
                });
            }
        },
    ) {
        Ok(b) => b,
        Err(err) => {
            on_progress(UpdateDownloadProgress {
                stage: "error".to_string(),
                percent: 0,
                downloaded_bytes: 0,
                total_bytes: expected_total,
                message: err.clone(),
            });
            return Err(err);
        }
    };

    let final_total = bytes.len() as u64;
    on_progress(UpdateDownloadProgress {
        stage: "verifying".to_string(),
        percent: 97,
        downloaded_bytes: final_total,
        total_bytes: final_total,
        message: "Verifying Windows Installer package & SHA-256…".to_string(),
    });

    // Verify Windows Installer OLE Compound File magic (`D0 CF 11 E0 A1 B1 1A E1`).
    if bytes.len() < 8 || bytes[..8] != [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1] {
        let err = "downloaded update file is not a valid Windows .msi installer".to_string();
        on_progress(UpdateDownloadProgress {
            stage: "error".to_string(),
            percent: 0,
            downloaded_bytes: final_total,
            total_bytes: final_total,
            message: err.clone(),
        });
        return Err(err);
    }

    // Resolve expected SHA-256 from release metadata (`asset.digest`) and/or `SHA256SUMS.txt`.
    let safe_name = msi_name
        .and_then(|n| Path::new(n).file_name().and_then(|f| f.to_str()))
        .filter(|n| n.to_ascii_lowercase().ends_with(".msi"))
        .unwrap_or("frame-rust-update.msi");
    let sums_sha = sha256sums_url.and_then(|sums_url| {
        let (shost, spath) = parse_trusted_github_https_url(sums_url).ok()?;
        let sums_bytes = winhttp_https_get_bytes(&shost, &spath, false).ok()?;
        let text = String::from_utf8(sums_bytes).ok()?;
        parse_sha256sums_entry(&text, safe_name)
    });
    let expected_hash = match (expected_sha256.and_then(normalize_sha256_hex), sums_sha) {
        (Some(a), Some(b)) if a != b => {
            let err = "release metadata SHA-256 disagrees with SHA256SUMS.txt; aborting update"
                .to_string();
            on_progress(UpdateDownloadProgress {
                stage: "error".to_string(),
                percent: 0,
                downloaded_bytes: final_total,
                total_bytes: final_total,
                message: err.clone(),
            });
            return Err(err);
        }
        (Some(a), _) => a,
        (None, Some(b)) => b,
        (None, None) => {
            let err = "missing SHA-256 checksum for this release; refusing unverified MSI install"
                .to_string();
            on_progress(UpdateDownloadProgress {
                stage: "error".to_string(),
                percent: 0,
                downloaded_bytes: final_total,
                total_bytes: final_total,
                message: err.clone(),
            });
            return Err(err);
        }
    };
    let actual_hash = sha256_hex(&bytes);
    if actual_hash != expected_hash {
        let err = format!(
            "MSI SHA-256 mismatch (expected {}, got {}); refusing install",
            &expected_hash[..12],
            &actual_hash[..12]
        );
        on_progress(UpdateDownloadProgress {
            stage: "error".to_string(),
            percent: 0,
            downloaded_bytes: final_total,
            total_bytes: final_total,
            message: err.clone(),
        });
        return Err(err);
    }

    let dir = std::env::temp_dir().join("frame-rust-updates");
    fs::create_dir_all(&dir)
        .map_err(|e| format!("failed to create update dir `{}`: {e}", dir.display()))?;
    let dest = dir.join(safe_name);
    let tmp_dest = dir.join(format!("{safe_name}.tmp.{}", std::process::id()));
    fs::write(&tmp_dest, &bytes)
        .map_err(|e| format!("failed to save installer `{}`: {e}", tmp_dest.display()))?;
    let _ = fs::remove_file(&dest);
    fs::rename(&tmp_dest, &dest)
        .map_err(|e| format!("failed to finalize installer `{}`: {e}", dest.display()))?;

    on_progress(UpdateDownloadProgress {
        stage: "launching".to_string(),
        percent: 100,
        downloaded_bytes: final_total,
        total_bytes: final_total,
        message: "Closing frame-rust to install update…".to_string(),
    });

    Ok(dest)
}

/// Self-update is disabled on Linux: reports an `"error"` progress stage and returns the
/// same message without touching the network.
#[cfg(target_os = "linux")]
pub fn download_msi_with_progress<F>(
    _msi_url: &str,
    _msi_name: Option<&str>,
    _expected_size_bytes: Option<u64>,
    _expected_sha256: Option<&str>,
    _sha256sums_url: Option<&str>,
    mut on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(UpdateDownloadProgress),
{
    on_progress(UpdateDownloadProgress {
        stage: "error".to_string(),
        percent: 0,
        downloaded_bytes: 0,
        total_bytes: 0,
        message: LINUX_NO_SELF_UPDATE.to_string(),
    });
    Err(LINUX_NO_SELF_UPDATE.to_string())
}

/// Message shown when an install is requested on Linux.
#[cfg(target_os = "linux")]
const LINUX_NO_SELF_UPDATE: &str = "Self-update is not available on Linux. Download the new version from the releases page or update through your package manager.";

/// Copies this program as the updater helper for `msi_path` and returns the copy. Do this while
/// the program still runs, so that a full disk or an antivirus only cancels the update.
#[cfg(windows)]
pub fn prepare_msi_upgrade(msi_path: &Path) -> Result<PathBuf, String> {
    let program = std::env::current_exe()
        .map_err(|e| format!("failed to find this program for the updater: {e}"))?;
    crate::update_helper::prepare(&program, msi_path)
}

#[cfg(target_os = "linux")]
pub fn prepare_msi_upgrade(_msi_path: &Path) -> Result<PathBuf, String> {
    Err(LINUX_NO_SELF_UPDATE.to_string())
}

/// Starts the updater helper, which waits for `wait_pid` (this manager), runs
/// `msiexec.exe /i <msi> /passive /norestart` and starts the new version, only in the tray if
/// `start_minimized`; see [`crate::update_helper`].
///
/// Must be called ONLY right before `frame-rust.exe` terminates (after stopping workers,
/// closing UI/tray, and dropping the single-instance mutex).
#[cfg(windows)]
pub fn launch_detached_msi_upgrade(
    helper: &Path,
    msi_path: &Path,
    wait_pid: u32,
    relaunch_exe: Option<&Path>,
    start_minimized: bool,
) -> Result<(), String> {
    crate::update_helper::spawn(helper, msi_path, wait_pid, relaunch_exe, start_minimized)
}

#[cfg(target_os = "linux")]
pub fn launch_detached_msi_upgrade(
    _helper: &Path,
    _msi_path: &Path,
    _wait_pid: u32,
    _relaunch_exe: Option<&Path>,
    _start_minimized: bool,
) -> Result<(), String> {
    Err(LINUX_NO_SELF_UPDATE.to_string())
}

fn parse_trusted_github_https_url(url: &str) -> Result<(String, String), String> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .ok_or_else(|| "update URL must use HTTPS".to_string())?;
    let (host, raw_path) = rest
        .split_once('/')
        .ok_or_else(|| "invalid update URL".to_string())?;
    let path = format!("/{raw_path}");
    let host_lc = host.to_ascii_lowercase();
    let trusted = if host_lc == "github.com" {
        let repo_prefix = format!(
            "/{}/{}/",
            GITHUB_REPO_OWNER.to_ascii_lowercase(),
            GITHUB_REPO_NAME.to_ascii_lowercase()
        );
        path.to_ascii_lowercase().starts_with(&repo_prefix)
    } else {
        host_lc == "objects.githubusercontent.com"
            || host_lc == "release-assets.githubusercontent.com"
    };
    if !trusted {
        return Err(format!("refusing untrusted update URL `{host}`"));
    }
    Ok((host.to_string(), path))
}

fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let hex = raw.trim().to_ascii_lowercase();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

fn parse_github_sha256_digest(digest: &str) -> Option<String> {
    let rest = digest
        .trim()
        .strip_prefix("sha256:")
        .or_else(|| digest.trim().strip_prefix("SHA256:"))?;
    normalize_sha256_hex(rest)
}

#[cfg(any(windows, test))]
fn parse_sha256sums_entry(text: &str, filename: &str) -> Option<String> {
    for line in text.trim_start_matches('\u{feff}').lines() {
        let mut parts = line.trim_start_matches('\u{feff}').split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name_raw) = parts.next() else {
            continue;
        };
        let name = name_raw.trim_start_matches('*');
        if name.eq_ignore_ascii_case(filename) {
            return normalize_sha256_hex(hash);
        }
    }
    None
}

/// Pure-Rust FIPS 180-4 SHA-256 returning a lowercase 64-character hex digest.
#[cfg(any(windows, test))]
#[must_use]
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.as_chunks::<64>().0 {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

#[cfg(windows)]
struct OwnedWinHttp(*mut c_void);

#[cfg(windows)]
impl OwnedWinHttp {
    fn new(ptr: *mut c_void) -> Option<Self> {
        if ptr.is_null() { None } else { Some(Self(ptr)) }
    }
}

#[cfg(windows)]
impl Drop for OwnedWinHttp {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Valid WinHTTP handle closed once on drop.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn encode_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn winhttp_https_get_bytes(host: &str, path: &str, github_api: bool) -> Result<Vec<u8>, String> {
    winhttp_https_get_bytes_streaming(host, path, github_api, 0, |_, _| {})
}

#[cfg(target_os = "linux")]
fn winhttp_https_get_bytes_streaming<F>(
    host: &str,
    path: &str,
    github_api: bool,
    fallback_total: u64,
    mut on_chunk: F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(u64, u64),
{
    use crate::linux::http::{self, HttpError};

    let options = http::Options {
        user_agent: concat!(
            "frame-rust/",
            env!("CARGO_PKG_VERSION"),
            " (X11; Linux x86_64)"
        ),
        accept: github_api.then_some("application/vnd.github+json"),
        accept_on_redirect: false,
        max_bytes: 64 * 1024 * 1024,
        truncate: false,
        redirects: Some(parse_trusted_github_https_url),
    };
    let mut out = Vec::new();
    http::get(host, path, &options, |chunk, total| {
        out.extend_from_slice(chunk);
        on_chunk(
            out.len() as u64,
            if total > 0 { total } else { fallback_total },
        );
        Ok(())
    })
    .map_err(|err| match err {
        HttpError::Status(status) => format!("GitHub returned HTTP {status}"),
        HttpError::TooLarge => "downloaded update exceeded 64 MiB safety limit".to_string(),
        other => format!("HTTPS request failed: {other}"),
    })?;
    Ok(out)
}

#[cfg(windows)]
fn winhttp_https_get_bytes_streaming<F>(
    host: &str,
    path: &str,
    github_api: bool,
    fallback_total: u64,
    mut on_chunk: F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(u64, u64),
{
    let ua = encode_wide(concat!(
        "frame-rust/",
        env!("CARGO_PKG_VERSION"),
        " (Windows NT 10.0; Win64; x64)"
    ));
    // SAFETY: Standard WinHTTP session handle wrapped in RAII `OwnedWinHttp`.
    let session = OwnedWinHttp::new(unsafe {
        WinHttpOpen(
            PCWSTR::from_raw(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    })
    .ok_or_else(|| "WinHttpOpen failed".to_string())?;

    const MAX_REDIRECTS: usize = 5;
    let mut cur_host = host.to_string();
    let mut cur_path = path.to_string();
    let mut cur_github_api = github_api;

    for hop in 0..=MAX_REDIRECTS {
        let host_w = encode_wide(&cur_host);
        let verb_w = encode_wide("GET");
        let path_w = encode_wide(&cur_path);

        // SAFETY: Valid WinHTTP session handle and NUL-terminated UTF-16 host string.
        let connect = OwnedWinHttp::new(unsafe {
            WinHttpConnect(session.0, PCWSTR::from_raw(host_w.as_ptr()), 443, 0)
        })
        .ok_or_else(|| format!("WinHttpConnect({cur_host}) failed"))?;

        // SAFETY: Valid WinHTTP connection handle; HTTPS flag enabled.
        let request = OwnedWinHttp::new(unsafe {
            WinHttpOpenRequest(
                connect.0,
                PCWSTR::from_raw(verb_w.as_ptr()),
                PCWSTR::from_raw(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        })
        .ok_or_else(|| "WinHttpOpenRequest failed".to_string())?;

        // Never auto-follow redirects to arbitrary hosts; validate every redirect hop manually.
        let policy_bytes = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes();
        // SAFETY: `policy_bytes` is a valid 4-byte `u32` matching `WINHTTP_OPTION_REDIRECT_POLICY`.
        unsafe {
            let _ = WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&policy_bytes),
            );
        }

        if cur_github_api {
            let hdr = encode_wide("Accept: application/vnd.github+json\r\n");
            // SAFETY: Valid WinHTTP request handle and UTF-16 header slice.
            unsafe {
                let _ = WinHttpAddRequestHeaders(request.0, &hdr[..hdr.len() - 1], 0);
            }
        }

        // SAFETY: Sends prepared HTTPS GET request and awaits response headers.
        unsafe {
            WinHttpSendRequest(request.0, None, None, 0, 0, 0)
                .map_err(|e| format!("HTTPS request failed: {e}"))?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut())
                .map_err(|e| format!("HTTPS response failed: {e}"))?;
        }

        let mut status_code: u32 = 0;
        let mut status_size: u32 = std::mem::size_of::<u32>() as u32;
        // SAFETY: `status_code` is a valid 4-byte `u32` buffer matching `WINHTTP_QUERY_FLAG_NUMBER`.
        let status_ok = unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut status_code as *mut u32).cast()),
                &mut status_size,
                std::ptr::null_mut(),
            )
        }
        .is_ok();
        if status_ok && matches!(status_code, 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_REDIRECTS {
                return Err("too many HTTPS redirects while downloading update".to_string());
            }
            let location = query_winhttp_header_string(request.0, WINHTTP_QUERY_LOCATION)
                .ok_or_else(|| "redirect response missing Location header".to_string())?;
            let (next_host, next_path) = parse_trusted_github_https_url(&location)?;
            cur_host = next_host;
            cur_path = next_path;
            cur_github_api = false;
            continue;
        }
        if status_ok && !(200..300).contains(&status_code) {
            return Err(format!("GitHub returned HTTP {status_code}"));
        }

        // Query server-reported Content-Length for accurate progress percentages.
        let mut content_len: u32 = 0;
        let mut content_len_size: u32 = std::mem::size_of::<u32>() as u32;
        // SAFETY: `content_len` is a valid 4-byte `u32` buffer matching `WINHTTP_QUERY_FLAG_NUMBER`.
        let total_bytes = if unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut content_len as *mut u32).cast()),
                &mut content_len_size,
                std::ptr::null_mut(),
            )
        }
        .is_ok()
            && content_len > 0
        {
            u64::from(content_len)
        } else {
            fallback_total
        };

        const MAX_BYTES: usize = 128 * 1024 * 1024;
        let mut out = if total_bytes > 0 && total_bytes <= MAX_BYTES as u64 {
            Vec::with_capacity(total_bytes as usize)
        } else {
            Vec::new()
        };
        const CHUNK_CAP: usize = 32 * 1024;
        let mut chunk = vec![0u8; CHUNK_CAP];
        loop {
            let mut avail: u32 = 0;
            // SAFETY: Valid request handle and writable `avail`.
            unsafe {
                WinHttpQueryDataAvailable(request.0, &mut avail)
                    .map_err(|e| format!("WinHttpQueryDataAvailable failed: {e}"))?;
            }
            if avail == 0 {
                break;
            }
            let to_read = (avail as usize).min(CHUNK_CAP);
            if out.len().saturating_add(to_read) > MAX_BYTES {
                return Err("downloaded update exceeded 128 MiB safety limit".to_string());
            }
            let mut read: u32 = 0;
            // SAFETY: Valid buffer slice for `to_read` bytes.
            unsafe {
                WinHttpReadData(
                    request.0,
                    chunk.as_mut_ptr().cast(),
                    to_read as u32,
                    &mut read,
                )
                .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
            }
            if read == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..read as usize]);
            on_chunk(out.len() as u64, total_bytes);
        }
        return Ok(out);
    }
    Err("HTTPS download failed after redirects".to_string())
}

#[cfg(windows)]
fn query_winhttp_header_string(request: *mut c_void, query_flag: u32) -> Option<String> {
    let mut byte_len: u32 = 0;
    // SAFETY: Probing required buffer length by passing `None` buffer.
    let _ = unsafe {
        WinHttpQueryHeaders(
            request,
            query_flag,
            PCWSTR::null(),
            None,
            &mut byte_len,
            std::ptr::null_mut(),
        )
    };
    if byte_len == 0 || byte_len > 16 * 1024 {
        return None;
    }
    let mut wide = vec![0u16; (byte_len as usize).div_ceil(2)];
    // SAFETY: `wide` holds at least `byte_len` writable bytes for UTF-16 header text.
    unsafe {
        WinHttpQueryHeaders(
            request,
            query_flag,
            PCWSTR::null(),
            Some(wide.as_mut_ptr().cast()),
            &mut byte_len,
            std::ptr::null_mut(),
        )
        .ok()?;
    }
    let u16_len = (byte_len as usize / 2).min(wide.len());
    let raw = String::from_utf16_lossy(&wide[..u16_len]);
    let trimmed = raw.trim_end_matches('\0').trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_handles_prerelease_and_major_bumps() {
        let beta = parse_semver("v0.2.1-beta").unwrap();
        let stable_same = parse_semver("0.2.1").unwrap();
        let v1 = parse_semver("v1.0.0").unwrap();
        let v1_1 = parse_semver("1.1.0").unwrap();

        assert!(stable_same > beta);
        assert!(v1 > stable_same);
        assert!(v1_1 > v1);
    }

    #[test]
    fn parses_github_release_payload_and_selects_msi_asset() {
        let sample = r###"{
            "tag_name": "v1.1.0",
            "html_url": "https://github.com/aliumutidiz/frame-rust/releases/tag/v1.1.0",
            "body": "## Highlights\n- Faster startup\n- New shaders",
            "prerelease": false,
            "draft": false,
            "assets": [
                {
                    "name": "frame-rust-v1.1.0-win64-portable.zip",
                    "browser_download_url": "https://github.com/aliumutidiz/frame-rust/releases/download/v1.1.0/frame-rust-v1.1.0-win64-portable.zip"
                },
                {
                    "name": "frame-rust-v1.1.0-win64-setup.msi",
                    "browser_download_url": "https://github.com/aliumutidiz/frame-rust/releases/download/v1.1.0/frame-rust-v1.1.0-win64-setup.msi",
                    "size": 6098944
                }
            ]
        }"###;
        let res = parse_github_release_json(sample, "1.0.0");
        assert!(res.update_available);
        assert_eq!(res.latest_version.as_deref(), Some("v1.1.0"));
        assert_eq!(
            res.msi_name.as_deref(),
            Some("frame-rust-v1.1.0-win64-setup.msi")
        );
        assert_eq!(res.msi_size_bytes, Some(6_098_944));
        assert!(res.msi_url.as_deref().unwrap().ends_with(".msi"));

        let up_to_date = parse_github_release_json(sample, "1.1.0");
        assert!(!up_to_date.update_available);
    }

    #[test]
    fn rejects_untrusted_update_hosts() {
        assert!(
            parse_trusted_github_https_url("https://github.com/aliumutidiz/frame-rust/a.msi")
                .is_ok()
        );
        assert!(
            parse_trusted_github_https_url(
                "https://release-assets.githubusercontent.com/github-production-release-asset/foo"
            )
            .is_ok()
        );
        assert!(
            parse_trusted_github_https_url("https://github.com/other-user/other-repo/a.msi")
                .is_err()
        );
        assert!(parse_trusted_github_https_url("https://evil.example.com/a.msi").is_err());
        assert!(parse_trusted_github_https_url("http://github.com/a.msi").is_err());
    }

    #[test]
    fn sha256_matches_nist_vectors_and_parses_checksum_manifests() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let sums = "748d9bcafa482e4f46d5658ac283d6988638a8173b806f2e6b401a5745cdca19  frame-rust-v2.3.3-win64-setup.msi\n";
        assert_eq!(
            parse_sha256sums_entry(sums, "frame-rust-v2.3.3-win64-setup.msi").as_deref(),
            Some("748d9bcafa482e4f46d5658ac283d6988638a8173b806f2e6b401a5745cdca19")
        );
        assert_eq!(
            parse_github_sha256_digest(
                "sha256:748d9bcafa482e4f46d5658ac283d6988638a8173b806f2e6b401a5745cdca19"
            )
            .as_deref(),
            Some("748d9bcafa482e4f46d5658ac283d6988638a8173b806f2e6b401a5745cdca19")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_never_self_updates() {
        assert!(is_portable_install());
        let release = r#"{"tag_name":"v99.0.0","html_url":"https://github.com/aliumutidiz/frame-rust/releases/tag/v99.0.0","assets":[{"name":"a.msi","browser_download_url":"https://github.com/aliumutidiz/frame-rust/releases/download/v99.0.0/a.msi","size":1}]}"#;
        let result = without_installer(parse_github_release_json(release, "2.0.0"));
        assert!(result.update_available);
        assert!(result.msi_url.is_none() && result.msi_name.is_none());
        assert!(result.release_url.is_some());
        let mut stages = Vec::new();
        let err = download_msi_with_progress("", None, None, None, None, |p| stages.push(p.stage))
            .unwrap_err();
        assert_eq!(err, LINUX_NO_SELF_UPDATE);
        assert_eq!(stages, ["error"]);
        let msi = Path::new("/tmp/a.msi");
        assert!(prepare_msi_upgrade(msi).is_err());
        assert!(launch_detached_msi_upgrade(msi, msi, 1, None, false).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn detects_portable_zip_install_outside_msi_directory() {
        let local = std::ffi::OsStr::new(r"C:\Users\Alice\AppData\Local");
        let pf = std::ffi::OsStr::new(r"C:\Program Files");
        // WiX v5 per-user MSI install directory (`%LOCALAPPDATA%\Programs\frame-rust\`)
        assert!(!is_portable_exe_path(
            Path::new(r"C:\Users\Alice\AppData\Local\Programs\frame-rust\frame-rust.exe"),
            Some(local),
            Some(pf),
        ));
        // Legacy per-user and per-machine directories
        assert!(!is_portable_exe_path(
            Path::new(r"C:\Users\Alice\AppData\Local\frame-rust\frame-rust.exe"),
            Some(local),
            Some(pf),
        ));
        assert!(!is_portable_exe_path(
            Path::new(r"C:\Program Files\frame-rust\frame-rust.exe"),
            Some(local),
            Some(pf),
        ));
        // Portable ZIP extraction outside managed install paths
        assert!(is_portable_exe_path(
            Path::new(r"D:\Downloads\frame-rust-portable\frame-rust.exe"),
            Some(local),
            Some(pf),
        ));
    }

    #[test]
    fn sha256sums_parser_handles_utf8_bom() {
        let sums = "\u{feff}3578cf33ae068b255fb0f2cf144d11b53ab5a0e05f441423cadb13bf64403ddd  frame-rust-v2.5.1-win64-setup.msi\r\n";
        assert_eq!(
            parse_sha256sums_entry(sums, "frame-rust-v2.5.1-win64-setup.msi").as_deref(),
            Some("3578cf33ae068b255fb0f2cf144d11b53ab5a0e05f441423cadb13bf64403ddd")
        );
    }

    #[test]
    #[ignore = "live network test hitting GitHub Releases"]
    fn live_updater_downloads_and_verifies_latest_release_msi() {
        let info = check_for_updates();
        assert!(
            info.error.is_none(),
            "check_for_updates failed: {:?}",
            info.error
        );
        let msi_url = info
            .msi_url
            .as_deref()
            .expect("latest release must have .msi asset");
        let mut stages: Vec<String> = Vec::new();
        let path = download_msi_with_progress(
            msi_url,
            info.msi_name.as_deref(),
            info.msi_size_bytes,
            info.msi_sha256.as_deref(),
            info.sha256sums_url.as_deref(),
            |p| {
                if stages.last().map(String::as_str) != Some(p.stage.as_str()) {
                    stages.push(p.stage);
                }
            },
        )
        .expect("live MSI download & SHA-256 verification must succeed");
        assert!(path.is_file(), "downloaded MSI must exist on disk");
        assert!(stages.iter().any(|s| s == "downloading"));
        assert!(stages.iter().any(|s| s == "verifying"));
        assert!(stages.iter().any(|s| s == "launching"));
        let _ = fs::remove_file(&path);
    }
}
