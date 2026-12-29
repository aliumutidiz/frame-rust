//! Tiny hand-rolled runtime lookup for embedded UI translation catalogs (`zh-CN`, `tr`, `es`, `ar`,
//! `fa`, `fr`, `vi`, and `ru`).
//!
//! English remains the default and fallback language: [`tr`] only reads an embedded JSON catalog
//! when the selected language matches one of the bundled translations, and callers always supply
//! the English fallback text.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::protocol::{AR_JSON, ES_JSON, FA_JSON, FR_JSON, RU_JSON, TR_JSON, VI_JSON, ZH_CN_JSON};

fn zh_cn_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(ZH_CN_JSON).unwrap_or_default())
}

fn tr_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(TR_JSON).unwrap_or_default())
}

fn es_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(ES_JSON).unwrap_or_default())
}

fn ar_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(AR_JSON).unwrap_or_default())
}

fn fa_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(FA_JSON).unwrap_or_default())
}

fn fr_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(FR_JSON).unwrap_or_default())
}

fn vi_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(VI_JSON).unwrap_or_default())
}

fn ru_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(RU_JSON).unwrap_or_default())
}

/// Looks up `key` in the catalog for `language`; returns `None` for English or missing keys.
#[must_use]
pub fn tr(language: &str, key: &str) -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    if let Some(text) = linux_text(language, key) {
        return Some(text);
    }
    match language {
        "zh-CN" => zh_cn_catalog().get(key).map(String::as_str),
        "tr" => tr_catalog().get(key).map(String::as_str),
        "es" => es_catalog().get(key).map(String::as_str),
        "ar" => ar_catalog().get(key).map(String::as_str),
        "fa" => fa_catalog().get(key).map(String::as_str),
        "fr" => fr_catalog().get(key).map(String::as_str),
        "vi" => vi_catalog().get(key).map(String::as_str),
        "ru" => ru_catalog().get(key).map(String::as_str),
        _ => None,
    }
}

/// Linux wording: the `linux.<key>` catalog entry, or the English override below.
#[cfg(target_os = "linux")]
fn linux_text(language: &str, key: &str) -> Option<&'static str> {
    let catalog = match language {
        "zh-CN" => zh_cn_catalog(),
        "tr" => tr_catalog(),
        "fa" => fa_catalog(),
        "fr" => fr_catalog(),
        "vi" => vi_catalog(),
        "ru" => ru_catalog(),
        _ => {
            return match key {
                "toast.autostartEnabled" => Some("Start at login enabled"),
                "toast.autostartDisabled" => Some("Start at login disabled"),
                _ => None,
            };
        }
    };
    catalog.get(&format!("linux.{key}")).map(String::as_str)
}

/// Returns the localized string for `key`, falling back to the provided English `fallback`.
#[must_use]
pub fn tr_or<'a>(language: &str, key: &str, fallback: &'a str) -> &'a str {
    tr(language, key).unwrap_or(fallback)
}

/// Looks up `key` and replaces simple `{name}` placeholders from `args`.
#[must_use]
pub fn tr_fmt(language: &str, key: &str, fallback: &str, args: &[(&str, &str)]) -> String {
    let mut out = tr_or(language, key, fallback).to_string();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// English backend templates (progress, errors, catalog/discover text) mapped to catalog keys,
/// so messages produced by modules that do not receive the UI language still reach the user
/// localized. The English template is the fallback; `{name}` placeholders carry technical detail.
const BACKEND_TEMPLATES: &[(&str, &str)] = &[
    (
        "frame-ui — Live Wallpaper Engine Desktop Manager\nUsage: frame-ui [--minimized] [--devtools] [--no-resume] [--seconds N] [--config <path>]\n\nFlags:\n  --minimized      Start directly in the system tray (0 MB UI RAM)\n  --devtools       {devtools}\n  --no-resume      Do not auto-launch the saved default wallpaper on startup\n  --seconds N      Auto-exit after N seconds (for smoke testing)\n  --config <path>  Override settings.json path",
        "cli.help",
    ),
    (
        "install the Frame Plasma wallpaper plugin and select Frame in Desktop and Wallpaper settings. If Frame is already selected, log out and back in to reload the Plasma plugin",
        "error.desktopHost.installPlasmaPlugin",
    ),
    (
        "yt-dlp is not installed. Install it with your package manager or `pipx install yt-dlp` (~/.local/bin is searched), or set FRAME_YTDLP_PATH, then click Recheck.",
        "yt.toolMissing.linux",
    ),
    (
        "frame-rust could not open its window:\n\n{error}\n\nMake sure Microsoft Edge WebView2 Runtime is installed and check %LOCALAPPDATA%\\frame-rust\\logs\\frame-rust.log.",
        "fatal.couldNotOpenWindow",
    ),
    (
        "Direct YouTube streaming requires libmpv.so.2 (not found). Install your distribution's libmpv package, or click Download & Save for smaller videos.",
        "error.youtube.streamNeedsLibmpvLinux",
    ),
    (
        "Direct YouTube streaming requires libmpv-2.dll (not found). Use a release build with libmpv-2.dll, or click Download & Save for smaller videos.",
        "error.youtube.streamNeedsLibmpvWindows",
    ),
    (
        "Direct YouTube streaming needs a newer Vulkan file (vulkan-1.dll). Update your graphics driver, or click Download & Save for smaller videos.",
        "error.youtube.streamNeedsNewerVulkan",
    ),
    (
        "yt-dlp is not installed. Install it externally (for example: `winget install yt-dlp.yt-dlp`), or set FRAME_YTDLP_PATH, then click Recheck.",
        "yt.toolMissing.windows",
    ),
    (
        "Flowing emerald and violet aurora curtains drifting over a twinkling starfield. Customizable colors, wave speed, and star density.",
        "catalog.auroraBorealis.description",
    ),
    (
        "frame-rust GNOME Shell extension is not ready: missing, switched off, waiting for a new login, or not made for this GNOME version",
        "error.desktopHost.gnomeExtensionMissing",
    ),
    (
        "Self-update is not available on Linux. Download the new version from the releases page or update through your package manager.",
        "error.update.linuxNoSelfUpdate",
    ),
    (
        "Wallpaper worker `{path}` not found. Build workspace with `cargo build --release -p frame-tools -p frame-ui`.",
        "error.supervisor.workerNotFound",
    ),
    (
        "Soft depth-of-field luminous bokeh orbs drifting smoothly across a dark velvet backdrop with mouse parallax.",
        "catalog.bokehDrift.description",
    ),
    (
        "Retro-futuristic glowing sunset over an infinite perspective neon grid with audio-reactive horizon pulse.",
        "catalog.synthwaveHorizon.description",
    ),
    (
        "No supported wallpaper (.model3.json, project.json, .pkg, index.html, video/image) found inside `{path}`",
        "error.archive.noSupportedWallpaper",
    ),
    (
        "Real-time 128-band WASAPI circular audio visualizer with smooth glowing spectrum bars and ambient pulse.",
        "catalog.audioEclipse.description",
    ),
    (
        "Interactive geometric particle network that gently links nearby stars and responds to your mouse cursor.",
        "catalog.orbitalConstellation.description",
    ),
    (
        "Ultra-low-CPU ambient desktop clock with crisp typography, live date, and subtle breathing accent glow.",
        "catalog.minimalHorizonClock.description",
    ),
    (
        "Animated live wallpaper from MotionBGs. It belongs to its creator and may not be free to reuse.",
        "discover.motionbgs.description",
    ),
    (
        "Failed to replace existing video (it may be playing right now — stop it and retry): {error}",
        "error.youtube.replaceExistingInUse",
    ),
    (
        "timed out after {seconds}s waiting for application (pid={pid}) to create a visible window",
        "error.desktopHost.appWindowTimeout",
    ),
    (
        "Live wallpaper from Wallsflow. It belongs to its creator and may not be free to reuse.",
        "discover.wallsflow.description",
    ),
    (
        "yt-dlp finished, but no video file was produced (it may exceed the 500 MB safety cap).",
        "error.youtube.noVideoProduced",
    ),
    (
        "Livestreams cannot be downloaded as a local file. Paste a regular YouTube video URL.",
        "error.youtube.livestreamCannotDownload",
    ),
    (
        "YouTube requested bot verification. Try again later or update your external yt-dlp.",
        "error.youtube.botVerification",
    ),
    (
        "Existing video is currently in use (stop the active wallpaper and retry): {error}",
        "error.youtube.existingInUse",
    ),
    (
        "Steam Workshop live OK: page={page}/{totalPages} total={total} fetched={fetched}",
        "cli.probeWorkshopOk",
    ),
    (
        "{category} wallpaper on Wallhaven · {views} views · {favorites} favorites.",
        "discover.wallhaven.description",
    ),
    (
        "{host} rate limit reached (HTTP 429). Please wait a few seconds and retry.",
        "error.http.rateLimited",
    ),
    (
        "missing SHA-256 checksum for this release; refusing unverified MSI install",
        "error.update.missingChecksum",
    ),
    (
        "MSI SHA-256 mismatch (expected {expected}, got {actual}); refusing install",
        "error.update.shaMismatch",
    ),
    (
        "[OK]   {source}: page={page}/{totalPages} total={total} fetched={fetched}",
        "cli.probeSourceOk",
    ),
    (
        "yt-dlp failed. Make sure yt-dlp is up to date and the URL is accessible.",
        "error.youtube.ytdlpFailed",
    ),
    (
        "release metadata SHA-256 disagrees with SHA256SUMS.txt; aborting update",
        "error.update.shaDisagreement",
    ),
    (
        "Update the original portable frame-rust.exe from its extracted folder.",
        "error.portable.updateOriginalExe",
    ),
    (
        "application exited before creating a visible window (status={status})",
        "error.desktopHost.appExitedBeforeWindow",
    ),
    (
        "YouTube refused the download (403). Update yt-dlp, then try again.",
        "error.youtube.refused403",
    ),
    (
        "native desktop wallpaper hosting is unsupported on this platform",
        "error.desktopHost.unsupportedPlatform",
    ),
    (
        "Age-restricted videos require sign-in and are not supported.",
        "error.youtube.ageRestricted",
    ),
    (
        "downloaded update file is not a valid Windows .msi installer",
        "error.update.invalidMsi",
    ),
    (
        "MotionBGs download link was not found on the wallpaper page",
        "error.sources.motionbgsLinkNotFound",
    ),
    (
        "Failed to locate desktop embedding target (Progman/WorkerW)",
        "error.desktopHost.targetNotFound",
    ),
    (
        "No newer verified portable package. Check GitHub Releases.",
        "error.portable.noNewerPackage",
    ),
    (
        "Workshop ID is not a Wallpaper Engine item (AppID {appId})",
        "error.workshop.notWallpaperEngineItem",
    ),
    (
        "the desktop cannot start a program whose path contains `%`",
        "error.autostart.linux.pathContainsPercent",
    ),
    (
        "Plasma wallpaper compositor did not respond during startup",
        "error.desktopHost.plasmaCompositorNoResponse",
    ),
    (
        "Audio (pre-muxed fallback; install ffmpeg for HD audio)",
        "yt.description.audioFallback",
    ),
    (
        "Steam Workshop listing format was not found in response",
        "error.workshop.listingFormatNotFound",
    ),
    (
        "This YouTube video is unavailable or has been removed.",
        "error.youtube.unavailable",
    ),
    (
        "Failed to parse Steam Workshop item response: {error}",
        "error.workshop.parseItemResponse",
    ),
    (
        "Wallsflow wallpapers are downloaded on wallsflow.com",
        "error.sources.wallsflowOnSite",
    ),
    (
        "failed to find this program for the updater: {error}",
        "error.update.findProgram",
    ),
    (
        "Incomplete portable download or missing ZIP checksum",
        "error.portable.incompleteDownload",
    ),
    (
        "Failed to remove HKCU Run auto-start entry: {status}",
        "error.autostart.removeRunEntry",
    ),
    (
        "Failed to locate frame-rust executable path: {error}",
        "error.autostart.locateExecutable",
    ),
    (
        "Archive exceeds maximum supported file count (5000)",
        "error.archive.tooManyFiles",
    ),
    (
        "Failed to write HKCU Run auto-start entry: {status}",
        "error.autostart.writeRunEntry",
    ),
    (
        "Failed to locate the frame-rust executable: {error}",
        "error.autostart.linux.locateExecutable",
    ),
    (
        "Failed to create download folder `{path}`: {error}",
        "error.sources.createDownloadFolder",
    ),
    (
        "yt-dlp timed out. Check your connection and retry.",
        "error.youtube.ytdlpTimedOut",
    ),
    (
        "refusing redirect outside Steam Community: `{url}`",
        "error.workshop.redirectOutsideSteam",
    ),
    (
        "too many HTTPS redirects while downloading update",
        "error.update.tooManyRedirects",
    ),
    (
        "timed out waiting for the first Wayland configure",
        "error.desktopHost.configureTimeout",
    ),
    (
        "Invalid Wikimedia Commons JSON response: {error}",
        "error.sources.invalidWikimediaJson",
    ),
    (
        "failed to parse GitHub release metadata: {error}",
        "error.update.parseReleaseMetadata",
    ),
    (
        "Invalid YouTube video ID for thumbnail download",
        "error.youtube.invalidVideoIdThumbnail",
    ),
    (
        "downloaded update exceeded 128 MiB safety limit",
        "error.update.exceeded128MiB",
    ),
    (
        "Failed to unpack the wallpaper folder: {error}",
        "error.archive.unpackFolder",
    ),
    (
        "Archive exceeds maximum extracted size (1 GiB)",
        "error.archive.tooLarge",
    ),
    (
        "Verifying Windows Installer package & SHA-256…",
        "progress.update.verifyingMsi",
    ),
    (
        "failed to finalize installer `{path}`: {error}",
        "error.update.finalizeInstaller",
    ),
    (
        "downloaded update exceeded 64 MiB safety limit",
        "error.update.exceeded64MiB",
    ),
    (
        "Rollback incomplete, backup in {path}: {error}",
        "error.portable.rollbackIncomplete",
    ),
    (
        "ShellExecuteW failed for `{uri}` (code={code})",
        "error.workshop.shellExecuteFailed",
    ),
    (
        "failed to create catalog dir `{path}`: {error}",
        "error.catalog.createDir",
    ),
    (
        "Worker ({monitor}) exited with status {status}",
        "error.supervisor.workerExited",
    ),
    (
        "Failed to open HKCU Run registry key: {status}",
        "error.autostart.openRunKey",
    ),
    (
        "cannot connect to the Wayland display: {error}",
        "error.desktopHost.connectWaylandDisplay",
    ),
    (
        "Failed to write wrapper project.json: {error}",
        "error.archive.writeWrapperProject",
    ),
    (
        "This video is private and cannot be imported.",
        "error.youtube.privateVideo",
    ),
    (
        "failed to create update dir `{path}`: {error}",
        "error.update.createDir",
    ),
    (
        "wallpaper surface closed during configuration",
        "error.desktopHost.surfaceClosedDuringConfig",
    ),
    (
        "Failed to parse NASA asset manifest: {error}",
        "error.sources.parseNasaManifest",
    ),
    (
        "No MP4 video stream found in this NASA asset",
        "error.sources.noNasaMp4",
    ),
    (
        "Failed to finalize downloaded video: {error}",
        "error.youtube.finalizeVideo",
    ),
    (
        "Only HTTPS URLs are permitted (got `{url}`)",
        "error.sources.httpsOnly",
    ),
    (
        "Cannot update this portable folder: {error}",
        "error.portable.cannotUpdateFolder",
    ),
    (
        "Failed to reach Steam Workshop API: {error}",
        "error.workshop.apiReachFailed",
    ),
    (
        "Failed to read ZIP entry #{index}: {error}",
        "error.archive.readZipEntry",
    ),
    (
        "The server did not send a picture or video",
        "error.sources.serverNoMedia",
    ),
    (
        "Download exceeded safety limit ({size} MB)",
        "error.download.exceededLimitMb",
    ),
    (
        "failed to save installer `{path}`: {error}",
        "error.update.saveInstaller",
    ),
    (
        "Steam Workshop API response error: {error}",
        "error.workshop.apiResponseError",
    ),
    (
        "Failed to launch wallpaper worker: {error}",
        "error.supervisor.launchWorker",
    ),
    (
        "Unsupported archive format `.{extension}`",
        "error.archive.unsupportedFormat",
    ),
    (
        "HTTP response from {host} failed: {error}",
        "error.http.responseFromHostFailed",
    ),
    (
        "WinHttpQueryDataAvailable failed: {error}",
        "error.http.winHttpQueryDataAvailableFailed",
    ),
    (
        "Failed to create download folder: {error}",
        "error.youtube.createDownloadFolder",
    ),
    (
        "redirect response missing Location header",
        "error.update.redirectMissingLocation",
    ),
    (
        "global shortcuts are unavailable: {error}",
        "error.hotkey.unavailable",
    ),
    (
        "cannot read the Wayland registry: {error}",
        "error.desktopHost.readWaylandRegistry",
    ),
    (
        "Invalid Wallhaven JSON response: {error}",
        "error.sources.invalidWallhavenJson",
    ),
    (
        "Failed flushing downloaded file: {error}",
        "error.download.flush",
    ),
    (
        "Untrusted download host `{host}` blocked",
        "error.sources.untrustedDownloadHost",
    ),
    (
        "Portable ZIP SHA-256 verification failed",
        "error.portable.shaVerificationFailed",
    ),
    (
        "invalid Steam Workshop ID `{workshopId}`",
        "error.workshop.invalidId",
    ),
    (
        "Win32 call `{operation}` failed: {error}",
        "error.desktopHost.win32CallFailed",
    ),
    (
        "Wallhaven response missing `data` array",
        "error.sources.wallhavenMissingData",
    ),
    (
        "Invalid NASA API JSON response: {error}",
        "error.sources.invalidNasaJson",
    ),
    (
        "Failed to create stream folder: {error}",
        "error.youtube.createStreamFolder",
    ),
    (
        "Failed to read yt-dlp metadata: {error}",
        "error.youtube.readMetadata",
    ),
    (
        "refusing unsupported URI scheme `{uri}`",
        "error.workshop.unsupportedUriScheme",
    ),
    (
        "Failed to reach Steam Workshop: {error}",
        "error.workshop.reachFailed",
    ),
    (
        "`{path}` is not inside the trial folder",
        "error.trial.outsideTrialFolder",
    ),
    (
        "SetInformationJobObject failed: {error}",
        "error.supervisor.setInformationJobObject",
    ),
    (
        "no configuration directory (HOME unset)",
        "error.autostart.linux.noConfigDir",
    ),
    (
        "{feature} is not supported on Linux yet",
        "error.desktopHost.unsupportedFeature",
    ),
    (
        "CreateWindowExW(observer) returned null",
        "error.desktopHost.observerWindowNull",
    ),
    (
        "system tray icon (no D-Bus session bus)",
        "error.desktopHost.feature.systemTrayNoDbus",
    ),
    (
        "compositor lacks wl_compositor: {error}",
        "error.desktopHost.compositorLacksWlCompositor",
    ),
    (
        "Failed to create dir `{path}`: {error}",
        "error.archive.createDir",
    ),
    (
        "Failed to extract 7z `{path}`: {error}",
        "error.archive.extract7z",
    ),
    (
        "Unsupported external source `{source}`",
        "error.sources.unsupportedSource",
    ),
    (
        "Failed to encode project.json: {error}",
        "error.project.encode",
    ),
    (
        "NASA API response missing `collection`",
        "error.sources.nasaMissingCollection",
    ),
    (
        "Untrusted MotionBGs page host `{host}`",
        "error.sources.untrustedMotionbgsHost",
    ),
    (
        "Failed writing download chunk: {error}",
        "error.download.writeChunk",
    ),
    (
        "HTTP request to {host} failed: {error}",
        "error.http.requestToHostFailed",
    ),
    (
        "Failed to disable redirects for {host}",
        "error.http.disableRedirectsFailed",
    ),
    (
        "refusing untrusted update URL `{host}`",
        "error.update.untrustedUrl",
    ),
    (
        "Steam Workshop response error: {error}",
        "error.workshop.responseError",
    ),
    (
        "Failed to poll worker process: {error}",
        "error.supervisor.pollWorker",
    ),
    (
        "the setting `{setting}` is there twice",
        "error.widget.duplicateSetting",
    ),
    (
        "Invalid external wallpaper identifier",
        "error.sources.invalidIdentifier",
    ),
    (
        "Failed to write project.json: {error}",
        "error.project.write",
    ),
    (
        "Closing frame-rust to install update…",
        "progress.update.closingToInstall",
    ),
    (
        "HTTPS download failed after redirects",
        "error.update.httpsDownloadAfterRedirects",
    ),
    (
        "Cannot stage portable update: {error}",
        "error.portable.cannotStage",
    ),
    (
        "Steam Workshop returned HTTP {status}",
        "error.workshop.httpStatus",
    ),
    (
        "failed to write project.json: {error}",
        "error.catalog.writeProjectJson",
    ),
    (
        "Application wallpaper error: {detail}",
        "error.desktopHost.appEmbed",
    ),
    (
        "Failed to read ZIP `{path}`: {error}",
        "error.archive.readZip",
    ),
    (
        "Resolving MotionBGs 4K video stream…",
        "progress.sources.resolvingMotionbgs",
    ),
    (
        "The server did not send a video file",
        "error.sources.serverNoVideo",
    ),
    ("Failed to save project.json: {error}", "error.project.save"),
    (
        "failed to write preview.svg: {error}",
        "error.catalog.writePreviewSvg",
    ),
    (
        "an element is far outside the widget",
        "error.widget.elementFarOutside",
    ),
    (
        "output {name} is no longer available",
        "error.desktopHost.outputUnavailable",
    ),
    (
        "Failed to extract `{path}`: {error}",
        "error.archive.extractEntry",
    ),
    (
        "Failed to decode thumbnail: {error}",
        "error.youtube.decodeThumbnail",
    ),
    (
        "Failed to encode thumbnail: {error}",
        "error.youtube.encodeThumbnail",
    ),
    (
        "Failed writing preview.jpg: {error}",
        "error.youtube.writePreview",
    ),
    (
        "failed to write index.html: {error}",
        "error.catalog.writeIndexHtml",
    ),
    (
        "{path} is larger than {limit} bytes",
        "error.widget.fileTooLarge",
    ),
    (
        "Explorer `Progman` window not found",
        "error.desktopHost.progmanNotFound",
    ),
    (
        "cannot create input region: {error}",
        "error.desktopHost.createInputRegion",
    ),
    (
        "Failed to create `{path}`: {error}",
        "error.archive.createPath",
    ),
    (
        "Direct stream (0 disk) · {quality}",
        "yt.description.directStream",
    ),
    (
        "Failed waiting for yt-dlp: {error}",
        "error.youtube.waitYtdlp",
    ),
    (
        "Failed saving preview.jpg: {error}",
        "error.youtube.savePreview",
    ),
    (
        "Finalizing & launching wallpaper…",
        "progress.sources.finalizing",
    ),
    (
        "WinHttpOpenRequest({host}) failed",
        "error.http.winHttpOpenRequestHostFailed",
    ),
    (
        "Steam Workshop item was not found",
        "error.workshop.itemNotFound",
    ),
    (
        "`{name}` is not inside the widget",
        "error.widget.pictureOutside",
    ),
    (
        "failed to spawn `{path}`: {error}",
        "error.desktopHost.appSpawnFailed",
    ),
    (
        "Wayland roundtrip failed: {error}",
        "error.desktopHost.waylandRoundtripFailed",
    ),
    ("Failed to open `{path}`: {error}", "error.archive.open"),
    (
        "Failed to save download: {error}",
        "error.sources.saveDownload",
    ),
    (
        "Unexpected portable path: {name}",
        "error.portable.unexpectedPath",
    ),
    (
        "unknown catalog wallpaper `{id}`",
        "error.catalog.unknownWallpaper",
    ),
    (
        "CreateJobObjectW failed: {error}",
        "error.supervisor.createJobObject",
    ),
    (
        "size must be between 1 and {max}",
        "error.widget.sizeOutOfRange",
    ),
    (
        "No active display monitors found",
        "error.desktopHost.noMonitors",
    ),
    (
        "missing absolute XDG_RUNTIME_DIR",
        "error.desktopHost.missingXdgRuntimeDir",
    ),
    (
        "Resolving NASA HD video stream…",
        "progress.sources.resolvingNasa",
    ),
    (
        "WinHttpReadData failed: {error}",
        "error.http.winHttpReadDataFailed",
    ),
    (
        "Malformed HTTPS host in `{url}`",
        "error.sources.malformedHttpsHost",
    ),
    (
        "Failed to start yt-dlp: {error}",
        "error.youtube.startYtdlp",
    ),
    (
        "Portable update failed: {error}",
        "error.portable.updateFailed",
    ),
    (
        "Invalid window handle: {detail}",
        "error.desktopHost.invalidWindowHandle",
    ),
    (
        "Connecting to GitHub Releases…",
        "progress.update.connectingGithubReleases",
    ),
    (
        "Downloading Windows installer…",
        "progress.update.downloadingInstaller",
    ),
    (
        "HTTPS response failed: {error}",
        "error.http.httpsResponseFailed",
    ),
    ("Enable WebView2 DevTools (F12)", "cli.help.devtoolsWindows"),
    (
        "executable not found: `{path}`",
        "error.desktopHost.appExecutableNotFound",
    ),
    ("Wallhaven {id} ({resolution})", "discover.wallhaven.title"),
    (
        "Wikimedia Commons Contributor",
        "discover.wikimedia.authorFallback",
    ),
    ("{host} returned HTTP {status}", "error.http.returnedStatus"),
    (
        "WinHttpConnect({host}) failed",
        "error.http.winHttpConnectFailed",
    ),
    ("Saving wallpaper & thumbnail…", "progress.youtube.saving"),
    (
        "GitHub returned HTTP {status}",
        "error.update.githubHttpStatus",
    ),
    (
        "HTTPS request failed: {error}",
        "error.http.httpsRequestFailed",
    ),
    (
        "Unexpected portable ZIP entry",
        "error.portable.unexpectedZipEntry",
    ),
    ("frame-rust Open Catalog (MIT)", "catalog.author"),
    ("Workshop probe error: {error}", "cli.probeWorkshopError"),
    (
        "Pause or resume the wallpaper",
        "hotkey.togglePause.description",
    ),
    (
        "CreateWindowExW returned null",
        "error.desktopHost.createWindowNull",
    ),
    (
        "Mute or unmute the wallpaper",
        "hotkey.toggleMute.description",
    ),
    (
        "desktop hierarchy inspection",
        "error.desktopHost.feature.desktopHierarchyInspection",
    ),
    (
        "compositor lacks xdg_wm_base",
        "error.desktopHost.compositorLacksXdgWmBase",
    ),
    ("Archive not found: `{path}`", "error.archive.notFound"),
    (
        "Connecting to media server…",
        "progress.sources.connectingMediaServer",
    ),
    (
        "an element is not an object",
        "error.widget.elementNotObject",
    ),
    (
        "GetMonitors failed: {error}",
        "error.desktopHost.getMonitorsFailed",
    ),
    ("Wikimedia Commons: {error}", "error.sources.wikimediaError"),
    (
        "Missing portable directory",
        "error.portable.missingDirectory",
    ),
    ("Enable web developer tools", "cli.help.devtoolsOther"),
    ("Animated wallpaper manager", "autostart.linux.comment"),
    ("update URL must use HTTPS", "error.update.urlMustHttps"),
    (
        "WinHttpOpenRequest failed",
        "error.http.winHttpOpenRequestFailed",
    ),
    ("Invalid portable ZIP size", "error.portable.invalidZipSize"),
    ("Wallpaper Engine {number}", "weImport.playlistFallbackName"),
    ("picture of the wrong size", "error.widget.pictureWrongSize"),
    (
        "Personal Use (Wallhaven)",
        "discover.license.personalUseWallhaven",
    ),
    (
        "Personal Use (MotionBGs)",
        "discover.license.personalUseMotionbgs",
    ),
    (
        "Personal Use (Wallsflow)",
        "discover.license.personalUseWallsflow",
    ),
    (
        "empty thumbnail response",
        "error.youtube.emptyThumbnailResponse",
    ),
    (
        "Downloading ({quality})…",
        "progress.youtube.downloadingQuality",
    ),
    ("Audio Eclipse Visualizer", "catalog.audioEclipse.title"),
    ("[FAIL] {source}: {error}", "cli.probeSourceFail"),
    ("`{path}` is not a folder", "error.trial.notFolder"),
    ("more than {max} elements", "error.widget.tooManyElements"),
    (
        "no thread for the window",
        "error.desktopHost.noWindowThread",
    ),
    ("Live stream · {quality}", "yt.description.liveStream"),
    ("frame-ui error: {error}", "fatal.frameUiError"),
    (
        "missing executable path",
        "error.autostart.missingExecutablePath",
    ),
    ("Wayland error: {detail}", "error.desktopHost.wayland"),
    (
        "the window thread ended",
        "error.desktopHost.windowThreadEnded",
    ),
    (
        "wlr-layer-shell backend",
        "error.desktopHost.feature.wlrLayerShellBackend",
    ),
    (
        "this Wayland compositor",
        "error.desktopHost.feature.thisWaylandCompositor",
    ),
    (
        "Downloading wallpaper…",
        "progress.sources.downloadingWallpaper",
    ),
    ("Merging video & audio…", "progress.youtube.merging"),
    ("Northern Lights Aurora", "catalog.auroraBorealis.title"),
    (
        "Secondary Aurora Color",
        "catalog.auroraBorealis.property.secondaryAuroraColor",
    ),
    (
        "Minimalist Glass Clock",
        "catalog.minimalHorizonClock.title",
    ),
    ("the widget has no name", "error.widget.noName"),
    (
        "synthetic desktop host",
        "error.desktopHost.feature.syntheticDesktopHost",
    ),
    (
        "thumbnail unavailable",
        "error.youtube.thumbnailUnavailable",
    ),
    ("Synthwave Sunset Grid", "catalog.synthwaveHorizon.title"),
    (
        "application wallpaper",
        "error.desktopHost.feature.applicationWallpaper",
    ),
    ("Public Domain (NASA)", "discover.license.publicDomainNasa"),
    ("Fetching video info…", "progress.youtube.fetchingInfo"),
    (
        "Primary Aurora Color",
        "catalog.auroraBorealis.property.primaryAuroraColor",
    ),
    ("`{path}` has no name", "error.trial.noName"),
    ("Wallhaven Community", "discover.wallhaven.author"),
    ("MotionBGs Community", "discover.motionbgs.author"),
    ("Wallsflow Community", "discover.wallsflow.author"),
    ("YouTube ({videoId})", "yt.fallbackTitle"),
    ("Silent (video-only)", "yt.description.silent"),
    ("Download cancelled.", "error.youtube.downloadCancelled"),
    ("Download timed out.", "error.youtube.downloadTimedOut"),
    (
        "Primary Bokeh Color",
        "catalog.bokehDrift.property.primaryBokehColor",
    ),
    ("not a settings file", "error.weImport.notSettingsFile"),
    ("Now Playing (Music)", "music.nowPlayingTitle"),
    ("Imported Wallpaper", "library.importedWallpaper"),
    ("License: {license}", "discover.licenseLine"),
    ("Download cancelled", "error.download.cancelled"),
    ("WinHttpOpen failed", "error.http.winHttpOpenFailed"),
    ("Channel: {channel}", "yt.description.channel"),
    ("Quality: {quality}", "yt.description.quality"),
    ("Downloading video…", "progress.youtube.downloadingVideo"),
    ("invalid update URL", "error.update.invalidUrl"),
    ("Golden Bokeh Drift", "catalog.bokehDrift.title"),
    (
        "Accent Bokeh Color",
        "catalog.bokehDrift.property.accentBokehColor",
    ),
    (
        "Primary Ring Color",
        "catalog.audioEclipse.property.primaryRingColor",
    ),
    ("Constellation Mesh", "catalog.orbitalConstellation.title"),
    ("child_hwnd is null", "error.desktopHost.childHwndNull"),
    (
        "Audio Sensitivity",
        "catalog.audioEclipse.property.audioSensitivity",
    ),
    (
        "Node & Line Color",
        "catalog.orbitalConstellation.property.nodeLineColor",
    ),
    (
        "Accent Glow Color",
        "catalog.minimalHorizonClock.property.accentGlowColor",
    ),
    (
        "desktop embedding",
        "error.desktopHost.feature.desktopEmbedding",
    ),
    ("Background Color", "archive.property.backgroundColor"),
    ("Background Image", "archive.property.backgroundImage"),
    ("Credit: {author}", "discover.credit"),
    ("Source: {source}", "discover.sourceLine"),
    ("Invalid ZIP name", "error.portable.invalidZipName"),
    (
        "Sun Accent Color",
        "catalog.synthwaveHorizon.property.sunAccentColor",
    ),
    (
        "wallpaper window",
        "error.desktopHost.feature.wallpaperWindow",
    ),
    ("NASA ({center})", "discover.nasa.author"),
    (
        "Grid Neon Color",
        "catalog.synthwaveHorizon.property.gridNeonColor",
    ),
    (
        "Peak Glow Color",
        "catalog.audioEclipse.property.peakGlowColor",
    ),
    ("{path}: {error}", "error.autostart.linux.entryPath"),
    ("dispatch failed", "error.desktopHost.waylandDispatchFailed"),
    ("Live Wallpaper", "discover.tag.liveWallpaper"),
    (
        "24-Hour Format",
        "catalog.minimalHorizonClock.property.format24Hour",
    ),
    ("Next wallpaper", "hotkey.nextWallpaper.description"),
    (
        "Star Density",
        "catalog.auroraBorealis.property.starDensity",
    ),
    (
        "Motion Speed",
        "catalog.orbitalConstellation.property.motionSpeed",
    ),
    (
        "Show Seconds",
        "catalog.minimalHorizonClock.property.showSeconds",
    ),
    ("flush failed", "error.desktopHost.waylandFlushFailed"),
    ("Drift Speed", "catalog.bokehDrift.property.driftSpeed"),
    ("read failed", "error.desktopHost.waylandReadFailed"),
    ("Cancelled.", "error.youtube.cancelled"),
    ("Technology", "catalog.tag.technology"),
    ("Wave Speed", "catalog.auroraBorealis.property.waveSpeed"),
    ("Grid Speed", "catalog.synthwaveHorizon.property.gridSpeed"),
    (
        "Node Count",
        "catalog.orbitalConstellation.property.nodeCount",
    ),
    ("Landscape", "catalog.tag.landscape"),
    ("Cyberpunk", "catalog.tag.cyberpunk"),
    ("Orb Count", "catalog.bokehDrift.property.orbCount"),
    ("Untitled", "workshop.untitled"),
    ("Relaxing", "catalog.tag.relaxing"),
    ("Abstract", "catalog.tag.abstract"),
    ("GDI fill", "error.desktopHost.feature.gdiFill"),
    ("Stream", "yt.tag.stream"),
    ("Nature", "catalog.tag.nature"),
    ("Sci-Fi", "catalog.tag.sciFi"),
    ("Space", "discover.nasa.tagSpace"),
    ("Retro", "catalog.tag.retro"),
    ("Music", "catalog.tag.music"),
    ("Loop", "discover.wikimedia.tagLoop"),
    ("Live", "yt.tag.live"),
];

fn template_parts(template: &str) -> (Vec<&str>, Vec<&str>) {
    let mut literals = Vec::new();
    let mut names = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        literals.push(&rest[..open]);
        names.push(&rest[open + 1..open + close]);
        rest = &rest[open + close + 1..];
    }
    literals.push(rest);
    (literals, names)
}

fn match_template<'a>(
    message: &'a str,
    template: &'a str,
    anchored: bool,
) -> Option<(usize, usize, Vec<(&'a str, &'a str)>)> {
    let (literals, names) = template_parts(template);
    let start = if anchored {
        if !message.starts_with(literals[0]) {
            return None;
        }
        0
    } else if literals[0].is_empty() {
        return None;
    } else {
        message.find(literals[0])?
    };
    let mut pos = start + literals[0].len();
    let mut captures = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let next = literals[i + 1];
        if next.is_empty() {
            if i + 1 == names.len() {
                captures.push((*name, &message[pos..]));
                pos = message.len();
            } else {
                return None;
            }
        } else {
            let rel = message[pos..].find(next)?;
            captures.push((*name, &message[pos..pos + rel]));
            pos += rel + next.len();
        }
    }
    if anchored && pos != message.len() {
        return None;
    }
    Some((start, pos, captures))
}

/// Localizes a backend-produced message (progress, error, catalog/discover text) for `language`.
/// Unknown text passes through unchanged, so user content and technical detail are never mangled.
#[must_use]
pub fn translate_backend_message(language: &str, message: &str) -> String {
    if language == "en" || message.is_empty() {
        return message.to_string();
    }
    let mut out = message.to_string();
    for _ in 0..3 {
        let mut replaced = None;
        for anchored in [true, false] {
            for (template, key) in BACKEND_TEMPLATES {
                let Some(translated) = tr(language, key) else {
                    continue;
                };
                if translated == *template {
                    continue;
                }
                if let Some((start, end, captures)) = match_template(&out, template, anchored) {
                    let mut text = translated.to_string();
                    for (name, value) in captures {
                        text = text.replace(&format!("{{{name}}}"), value);
                    }
                    replaced = Some(format!("{}{}{}", &out[..start], text, &out[end..]));
                    break;
                }
            }
            if replaced.is_some() {
                break;
            }
        }
        match replaced {
            Some(next) if next != out => out = next,
            _ => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spanish_catalog_resolves_and_preserves_placeholders() {
        assert_eq!(tr("es", "tray.exit"), Some("Salir"));
        assert_eq!(tr_or("es", "missing.key", "Fallback"), "Fallback");
        assert_eq!(
            tr_fmt(
                "es",
                "tray.tooltipPaused",
                "fallback",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora (En pausa)"
        );
        for key in zh_cn_catalog().keys() {
            assert!(tr("es", key).is_some(), "missing Spanish key: {key}");
        }
    }

    #[test]
    fn russian_catalog_has_every_key_and_placeholder() {
        fn placeholders(text: &str) -> std::collections::BTreeSet<&str> {
            text.split('{')
                .skip(1)
                .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
                .collect()
        }
        assert_eq!(tr("ru", "tray.exit"), Some("Выход"));
        for (key, text) in tr_catalog() {
            let russian = ru_catalog().get(key).map(String::as_str);
            assert!(russian.is_some(), "missing Russian key: {key}");
            assert_eq!(
                placeholders(russian.unwrap_or_default()),
                placeholders(text),
                "{key}"
            );
        }
    }

    #[test]
    fn french_catalog_has_every_key_and_placeholder() {
        fn placeholders(text: &str) -> std::collections::BTreeSet<&str> {
            text.split('{')
                .skip(1)
                .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
                .collect()
        }
        assert_eq!(tr("fr", "tray.exit"), Some("Quitter"));
        assert_eq!(tr_or("fr", "missing.key", "Fallback"), "Fallback");
        assert_eq!(
            tr_fmt(
                "fr",
                "tray.tooltipPaused",
                "fallback",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora (En pause)"
        );
        // Persian is the catalog that has every key.
        for (key, text) in fa_catalog() {
            let french = fr_catalog().get(key).map(String::as_str);
            assert!(french.is_some(), "missing French key: {key}");
            assert_eq!(
                placeholders(french.unwrap_or_default()),
                placeholders(text),
                "{key}"
            );
        }
        for key in fr_catalog().keys() {
            assert!(fa_catalog().contains_key(key), "unknown French key: {key}");
        }
    }

    #[test]
    fn vietnamese_catalog_has_every_key_and_placeholder() {
        fn placeholders(text: &str) -> std::collections::BTreeSet<&str> {
            text.split('{')
                .skip(1)
                .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
                .collect()
        }
        assert_eq!(tr("vi", "tray.exit"), Some("Thoát"));
        assert_eq!(tr_or("vi", "missing.key", "Fallback"), "Fallback");
        assert_eq!(
            tr_fmt(
                "vi",
                "tray.tooltipPaused",
                "fallback",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora (Đã tạm dừng)"
        );
        // Persian is the catalog that has every key.
        for (key, text) in fa_catalog() {
            let vietnamese = vi_catalog().get(key).map(String::as_str);
            assert!(vietnamese.is_some(), "missing Vietnamese key: {key}");
            assert_eq!(
                placeholders(vietnamese.unwrap_or_default()),
                placeholders(text),
                "{key}"
            );
        }
        for key in vi_catalog().keys() {
            assert!(
                fa_catalog().contains_key(key),
                "unknown Vietnamese key: {key}"
            );
        }
    }

    #[test]
    fn english_uses_fallback_and_bundled_catalogs_resolve() {
        assert_eq!(tr("en", "tray.exit"), None);
        assert_eq!(tr_or("en", "tray.exit", "Exit"), "Exit");
        assert_eq!(tr("zh-CN", "tray.exit"), Some("退出"));
        assert_eq!(tr("tr", "tray.exit"), Some("Çıkış"));
        assert_eq!(
            tr_fmt(
                "zh-CN",
                "tray.tooltip",
                "frame-rust — {title}",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora"
        );
        assert_eq!(
            tr_fmt(
                "tr",
                "tray.tooltipPaused",
                "frame-rust — {title} (Paused)",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora (Duraklatıldı)"
        );

        let missing: Vec<&String> = zh_cn_catalog()
            .keys()
            .filter(|k| !tr_catalog().contains_key(*k))
            .collect();
        assert!(
            missing.is_empty(),
            "Turkish catalog missing keys from zh-CN: {missing:?}"
        );
        let missing: Vec<&String> = tr_catalog()
            .keys()
            .filter(|k| !zh_cn_catalog().contains_key(*k))
            .collect();
        assert!(
            missing.is_empty(),
            "zh-CN catalog missing keys from Turkish: {missing:?}"
        );
    }

    #[test]
    fn persian_catalog_has_every_key_and_placeholder() {
        fn placeholders(text: &str) -> std::collections::BTreeSet<&str> {
            text.split('{')
                .skip(1)
                .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
                .collect()
        }
        assert_eq!(tr("fa", "tray.exit"), Some("خروج"));
        assert_eq!(tr_or("fa", "missing.key", "Fallback"), "Fallback");
        assert_eq!(
            tr_fmt(
                "fa",
                "tray.tooltipPaused",
                "fallback",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora (متوقف موقت)"
        );
        for (key, text) in ru_catalog() {
            let persian = fa_catalog().get(key).map(String::as_str);
            assert!(persian.is_some(), "missing Persian key: {key}");
            assert_eq!(
                placeholders(persian.unwrap_or_default()),
                placeholders(text),
                "{key}"
            );
        }
    }

    #[test]
    fn every_catalog_names_the_wallpaper_engine_property_keys() {
        for (language, catalog) in [
            ("zh-CN", zh_cn_catalog()),
            ("tr", tr_catalog()),
            ("es", es_catalog()),
            ("ar", ar_catalog()),
            ("fa", fa_catalog()),
            ("fr", fr_catalog()),
            ("vi", vi_catalog()),
            ("ru", ru_catalog()),
        ] {
            assert!(
                catalog.contains_key("prop.schemeColor"),
                "{language} catalog misses prop.schemeColor"
            );
        }
    }

    #[test]
    fn backend_messages_localize_with_placeholders() {
        assert_eq!(
            translate_backend_message("vi", "Downloading wallpaper…"),
            tr("vi", "progress.sources.downloadingWallpaper").unwrap_or("Downloading wallpaper…")
        );
        let out = translate_backend_message("vi", "Archive not found: C:\\x.zip");
        assert!(out.contains("C:\\x.zip"), "{out}");
        assert_eq!(
            translate_backend_message("en", "Archive not found"),
            "Archive not found"
        );
        assert_eq!(
            translate_backend_message("vi", "user content"),
            "user content"
        );
    }
}
