//! Non-blocking HD album cover art resolver for the Now Playing wallpaper on Windows.
//!
//! Opt-in only (disabled by default): queries Apple's iTunes Search API (`1000x1000` square
//! artwork) on a background thread when the active player only exposes a low-resolution SMTC
//! thumbnail (`< 480 px` short side).
//!
//! - Stores cached covers under `%LOCALAPPDATA%\frame-rust\hd_covers\` with oldest-first eviction
//!   capped at 150 images.
//! - Negative lookups expire after 20 minutes so transient failures do not stick while avoiding
//!   repeated lookups on unmatchable tracks.
//! - Uses bounded `curl.exe` timeouts and cooperative `AtomicBool` cancellation on track switch
//!   or shutdown.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{Cursor, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MIN_IMAGE_BYTES: usize = 8 * 1024;
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MIN_HD_SHORT_SIDE: u32 = 480;
const MAX_DISK_CACHE_FILES: usize = 150;
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(20 * 60);
const CURL_TIMEOUT: Duration = Duration::from_secs(5);
static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowedUrlKind {
    ItunesSearch,
    AppleArtwork,
}

pub(crate) struct HdCoverRequest {
    pub track_key: String,
    pub source_app_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_sec: f64,
}

pub(crate) struct HdCoverResult {
    pub track_key: String,
    pub bytes: Option<Arc<[u8]>>,
    pub cancelled: bool,
}

enum MemCacheEntry {
    Hit(Arc<[u8]>),
    Miss(Instant),
}

pub(crate) enum LookupOutcome {
    Hit(Arc<[u8]>),
    Pending,
    Miss,
}

pub(crate) type WakeCallback = Arc<dyn Fn() + Send + Sync>;

pub(crate) struct HdCoverResolver {
    tx: Option<Sender<HdCoverRequest>>,
    rx: Receiver<HdCoverResult>,
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    cache_dir: Option<PathBuf>,
    mem_cache: HashMap<String, MemCacheEntry>,
    inflight: HashSet<String>,
}

impl HdCoverResolver {
    pub(crate) fn new_with_wake(on_ready: Option<WakeCallback>) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<HdCoverRequest>();
        let (res_tx, res_rx) = mpsc::channel::<HdCoverResult>();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop_flag);
        let cache_dir = cache_directory();
        let worker_cache_dir = cache_dir.clone();
        let worker = thread::Builder::new()
            .name("frame-hd-cover".to_string())
            .spawn(move || worker_loop(req_rx, res_tx, worker_cache_dir, stop_bg, on_ready))
            .ok();
        Self {
            tx: Some(req_tx),
            rx: res_rx,
            stop_flag,
            worker,
            cache_dir,
            mem_cache: HashMap::new(),
            inflight: HashSet::new(),
        }
    }

    pub(crate) fn has_inflight(&self) -> bool {
        !self.inflight.is_empty()
    }

    /// Checks memory and disk cache synchronously before enqueueing a background iTunes lookup.
    pub(crate) fn request_or_cached(&mut self, req: HdCoverRequest) -> LookupOutcome {
        if let Some(entry) = self.mem_cache.get(&req.track_key) {
            match entry {
                MemCacheEntry::Hit(bytes) => return LookupOutcome::Hit(Arc::clone(bytes)),
                MemCacheEntry::Miss(at) if at.elapsed() < NEGATIVE_CACHE_TTL => {
                    return LookupOutcome::Miss;
                }
                MemCacheEntry::Miss(_) => {
                    self.mem_cache.remove(&req.track_key);
                }
            }
        }
        if let Some(ref dir) = self.cache_dir {
            let path = dir.join(format!("{:016x}.img", fnv1a_64(&req.track_key)));
            if let Ok(bytes) = fs::read(&path)
                && is_valid_image(&bytes)
            {
                let arc: Arc<[u8]> = Arc::from(bytes);
                if self.mem_cache.len() >= 96 {
                    self.mem_cache.clear();
                }
                self.mem_cache
                    .insert(req.track_key.clone(), MemCacheEntry::Hit(Arc::clone(&arc)));
                return LookupOutcome::Hit(arc);
            }
        }
        if self.inflight.contains(&req.track_key) {
            return LookupOutcome::Pending;
        }
        if let Some(ref tx) = self.tx {
            let key = req.track_key.clone();
            if tx.send(req).is_ok() {
                self.inflight.insert(key);
                return LookupOutcome::Pending;
            }
        }
        LookupOutcome::Miss
    }

    /// Polls all completed background HD artwork lookups.
    pub(crate) fn poll_ready(&mut self) -> Vec<HdCoverResult> {
        let mut out = Vec::new();
        while let Ok(res) = self.rx.try_recv() {
            self.inflight.remove(&res.track_key);
            if !res.cancelled {
                if self.mem_cache.len() >= 96 {
                    self.mem_cache
                        .retain(|_, v| matches!(v, MemCacheEntry::Hit(_)));
                    if self.mem_cache.len() >= 96 {
                        self.mem_cache.clear();
                    }
                }
                let entry = match &res.bytes {
                    Some(bytes) => MemCacheEntry::Hit(Arc::clone(bytes)),
                    None => MemCacheEntry::Miss(Instant::now()),
                };
                self.mem_cache.insert(res.track_key.clone(), entry);
            }
            out.push(res);
        }
        out
    }
}

impl Drop for HdCoverResolver {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        self.tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn worker_loop(
    rx: Receiver<HdCoverRequest>,
    tx: Sender<HdCoverResult>,
    cache_dir: Option<PathBuf>,
    stop_flag: Arc<AtomicBool>,
    on_ready: Option<WakeCallback>,
) {
    while !stop_flag.load(Ordering::Acquire) {
        let Ok(mut req) = rx.recv() else {
            break;
        };
        if stop_flag.load(Ordering::Acquire) {
            break;
        }
        // Coalesce rapid track skips so we only query for the latest track.
        while let Ok(newer) = rx.try_recv() {
            let _ = tx.send(HdCoverResult {
                track_key: req.track_key,
                bytes: None,
                cancelled: true,
            });
            req = newer;
        }

        let cache_file = cache_dir
            .as_deref()
            .map(|dir| dir.join(format!("{:016x}.img", fnv1a_64(&req.track_key))));

        if let Some(ref path) = cache_file
            && let Ok(bytes) = fs::read(path)
            && is_valid_image(&bytes)
        {
            let _ = tx.send(HdCoverResult {
                track_key: req.track_key,
                bytes: Some(Arc::from(bytes)),
                cancelled: false,
            });
            if let Some(ref wake) = on_ready {
                wake();
            }
            continue;
        }

        let resolved = fetch_hd_artwork(&req, &stop_flag);
        if stop_flag.load(Ordering::Acquire) {
            break;
        }
        if let (Some(bytes), Some(path)) = (&resolved, &cache_file) {
            write_cache_with_eviction(path, bytes);
        }

        if tx
            .send(HdCoverResult {
                track_key: req.track_key,
                bytes: resolved.map(Arc::from),
                cancelled: false,
            })
            .is_err()
        {
            break;
        }
        if let Some(ref wake) = on_ready {
            wake();
        }
    }
}

fn cache_directory() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("frame-rust").join("hd_covers"))
}

fn write_cache_with_eviction(path: &Path, bytes: &[u8]) {
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    if let Ok(entries) = fs::read_dir(parent) {
        let mut files: Vec<(PathBuf, SystemTime)> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if !p.is_file() || p.extension().is_some_and(|ext| ext == "tmp") {
                    return None;
                }
                let mtime = e
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                Some((p, mtime))
            })
            .collect();
        if files.len() >= MAX_DISK_CACHE_FILES {
            files.sort_by_key(|(_, t)| *t);
            let remove_count = files.len() - MAX_DISK_CACHE_FILES + 1;
            for (old_path, _) in files.into_iter().take(remove_count) {
                let _ = fs::remove_file(old_path);
            }
        }
    }
    let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("cover");
    let tmp = parent.join(format!("{stem}.{}.{seq}.tmp", std::process::id()));
    if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

fn should_skip_hd_lookup(req: &HdCoverRequest) -> bool {
    let src = req.source_app_id.to_ascii_lowercase();
    let title = req.title.to_ascii_lowercase();
    src.contains("tiktok")
        || title.contains("#shorts")
        || title.contains("#shortvideo")
        || title.contains("#tiktok")
}

fn fetch_hd_artwork(req: &HdCoverRequest, stop_flag: &AtomicBool) -> Option<Vec<u8>> {
    if should_skip_hd_lookup(req) || stop_flag.load(Ordering::Acquire) {
        return None;
    }
    let query = build_itunes_query(req)?;
    fetch_itunes_artwork(req, &query, stop_flag)
}

fn build_itunes_query(req: &HdCoverRequest) -> Option<String> {
    let raw_title = req.title.trim();
    if raw_title.is_empty() {
        return None;
    }
    let mut segments = split_clean_segments(raw_title);
    while segments.len() > 1 && is_noise_segment(&segments[0]) {
        segments.remove(0);
    }
    if segments.is_empty() {
        return Some(raw_title.to_string());
    }
    // Titles like "Artist - Song | Official Music Video | Channel" already hold artist and title;
    // keep only the first two clean segments so uploader channel names are not sent to Apple.
    if segments.len() >= 2 {
        return Some(format!("{} {}", segments[0], segments[1]));
    }
    let base_title = segments.remove(0);
    let clean_artist = sanitize_artist_field(req.artist.trim());
    if !clean_artist.is_empty()
        && !base_title
            .to_lowercase()
            .contains(&clean_artist.to_lowercase())
    {
        Some(format!("{base_title} {clean_artist}"))
    } else {
        Some(base_title)
    }
}

fn is_noise_segment(seg: &str) -> bool {
    const TAGS: &[&str] = &[
        "viral",
        "clip",
        "live",
        "mv",
        "pv",
        "official",
        "audio",
        "video",
        "lyric",
        "lyrics",
        "full",
        "hd",
        "4k",
        "karaoke",
        "short",
        "shorts",
        "teaser",
        "fancam",
        "perf",
        "performance",
    ];
    let mut saw_token = false;
    for tok in seg
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
    {
        saw_token = true;
        if !TAGS.contains(&tok) {
            return false;
        }
    }
    saw_token
}

fn split_clean_segments(raw: &str) -> Vec<String> {
    let no_brackets = strip_noise_brackets(raw);
    let source = if no_brackets.is_empty() {
        raw
    } else {
        no_brackets.as_str()
    };
    let normalized = source
        .replace(['|', '｜', '‖', 'ㅣ', '•', '·', '／'], " \x1f ")
        .replace(" - ", " \x1f ")
        .replace(" – ", " \x1f ")
        .replace(" — ", " \x1f ")
        .replace(" // ", " \x1f ");

    let mut out = Vec::new();
    for part in normalized.split('\x1f') {
        let cleaned = strip_noise_phrases(part);
        if !cleaned.is_empty() {
            out.push(cleaned);
        }
    }
    out
}

fn strip_noise_phrases(seg: &str) -> String {
    let mut words: Vec<&str> = seg.split_whitespace().collect();
    const PHRASES: &[&[&str]] = &[
        &["official", "music", "video"],
        &["official", "lyric", "video"],
        &["official", "audio"],
        &["official", "video"],
        &["official", "mv"],
        &["music", "video"],
        &["lyric", "video"],
        &["lyrics"],
        &["m/v"],
    ];
    let mut changed = true;
    while changed && !words.is_empty() {
        changed = false;
        for phrase in PHRASES {
            if words.len() >= phrase.len() {
                let start = words.len() - phrase.len();
                // Compare word-by-word lowercased so byte-length changes (e.g. 'İ', 'K') never
                // panic or corrupt slices of the original string.
                if words[start..]
                    .iter()
                    .zip(phrase.iter())
                    .all(|(w, pw)| w.to_lowercase() == *pw)
                {
                    words.truncate(start);
                    changed = true;
                    break;
                }
            }
        }
    }
    words.join(" ")
}

fn sanitize_artist_field(raw: &str) -> String {
    let mut end = raw.len();
    for sep in [" - ", " – ", " — ", " | ", "|", "｜", "•", "·", ","] {
        if let Some(pos) = raw.find(sep) {
            end = end.min(pos);
        }
    }
    raw[..end]
        .split_whitespace()
        .filter(|tok| {
            let is_date = tok.contains('/')
                || (tok.len() == 4 && tok.bytes().all(|b| b.is_ascii_digit()))
                || (tok.bytes().filter(|b| *b == b'.').count() >= 2
                    && tok.bytes().all(|b| b.is_ascii_digit() || b == b'.'));
            !is_date && !tok.starts_with('#') && !tok.eq_ignore_ascii_case("official")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_noise_lenticular_content(inner: &str) -> bool {
    const NOISE_TOKENS: &[&str] = &[
        "mv", "official", "lyrics", "audio", "full", "pv", "live", "hd", "4k", "playlist",
        "karaoke", "short", "shorts",
    ];
    if inner.contains("歌詞") {
        return true;
    }
    inner
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|tok| NOISE_TOKENS.contains(&tok))
}

fn strip_noise_brackets(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth = 0u32;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '[' | '(' => depth = depth.saturating_add(1),
            ']' | ')' => depth = depth.saturating_sub(1),
            // CJK corner quotes routinely carry the actual song/artist title.
            '「' | '」' | '『' | '』' if depth == 0 => out.push(' '),
            '【' if depth == 0 => {
                let mut inner = String::new();
                let mut nested = 1u32;
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '【' {
                        nested += 1;
                        inner.push(c);
                    } else if c == '】' {
                        nested -= 1;
                        if nested == 0 {
                            closed = true;
                            break;
                        }
                        inner.push(c);
                    } else {
                        inner.push(c);
                    }
                }
                if !closed || !is_noise_lenticular_content(&inner) {
                    out.push(' ');
                    for c in inner.chars() {
                        match c {
                            '「' | '」' | '『' | '』' => out.push(' '),
                            _ => out.push(c),
                        }
                    }
                    out.push(' ');
                }
            }
            '】' if depth == 0 => out.push(' '),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn fetch_itunes_artwork(
    req: &HdCoverRequest,
    query: &str,
    stop_flag: &AtomicBool,
) -> Option<Vec<u8>> {
    let encoded = url_encode(query);
    let url = format!("https://itunes.apple.com/search?term={encoded}&entity=song&limit=5");
    let json_bytes = curl_download(&url, AllowedUrlKind::ItunesSearch, 4, stop_flag)?;
    let root = serde_json::from_slice::<Value>(&json_bytes).ok()?;
    let results = root.get("results").and_then(Value::as_array)?;

    let mut best: Option<(f64, String)> = None;
    for item in results {
        let cand_title = item.get("trackName").and_then(Value::as_str).unwrap_or("");
        let cand_artist = item.get("artistName").and_then(Value::as_str).unwrap_or("");
        let cand_album = item
            .get("collectionName")
            .and_then(Value::as_str)
            .unwrap_or("");
        let cand_dur = item
            .get("trackTimeMillis")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            / 1000.0;
        let Some(art_url) = item.get("artworkUrl100").and_then(Value::as_str) else {
            continue;
        };
        let hd_url = art_url
            .replace("100x100bb.jpg", "1000x1000bb.jpg")
            .replace("100x100bb.png", "1000x1000bb.png");
        if !is_allowed_itunes_url(&hd_url, AllowedUrlKind::AppleArtwork) {
            continue;
        }
        // Require a strong title + artist match so we never show another song's cover.
        let score = score_candidate(req, cand_title, cand_artist, cand_album, cand_dur);
        if score >= 0.85 && best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, hd_url));
        }
    }

    let (_, hd_url) = best?;
    let bytes = curl_download(&hd_url, AllowedUrlKind::AppleArtwork, 5, stop_flag)?;
    is_hd_image(&bytes).then_some(bytes)
}

fn score_candidate(
    req: &HdCoverRequest,
    cand_title: &str,
    cand_artist: &str,
    cand_album: &str,
    cand_dur: f64,
) -> f64 {
    let clean_req_title = strip_noise_brackets(&req.title);
    let req_title = if clean_req_title.is_empty() {
        req.title.as_str()
    } else {
        clean_req_title.as_str()
    };
    let clean_cand_title = strip_noise_brackets(cand_title);
    let cand_title_cmp = if clean_cand_title.is_empty() {
        cand_title
    } else {
        clean_cand_title.as_str()
    };
    let title_score = token_overlap(req_title, cand_title_cmp);
    let has_artist = !normalize_tokens(&req.artist).is_empty();
    let artist_score = if has_artist {
        let overlap =
            token_overlap(&req.artist, cand_artist).max(token_overlap(&req.artist, cand_title_cmp));
        if overlap == 0.0 {
            return 0.0;
        }
        overlap
    } else {
        0.5
    };

    let mut score = title_score * 0.72 + artist_score * 0.28;
    if !req.album.trim().is_empty() && !cand_album.trim().is_empty() {
        score += token_overlap(&req.album, cand_album) * 0.10;
    }

    let req_low = format!("{} {}", req.title, req.artist).to_lowercase();
    let cand_low = format!("{cand_title} {cand_artist}").to_lowercase();
    const PENALTY_TERMS: &[&str] = &[
        "karaoke",
        "instrumental",
        "remix",
        "nightcore",
        "slowed",
        "sped up",
        "8d audio",
        "teaser",
        "trailer",
        "reaction",
        "tutorial",
        "lyric video",
        "subtitles",
    ];
    for term in PENALTY_TERMS {
        if cand_low.contains(term) && !req_low.contains(term) {
            score -= 0.65;
        }
    }
    // Match "cover" as a whole token so words like "discover"/"recovery"/"uncover" are unaffected.
    let req_tokens = normalize_tokens(&req_low);
    let cand_tokens = normalize_tokens(&cand_low);
    if cand_tokens.contains("cover") && !req_tokens.contains("cover") {
        score -= 0.65;
    }

    if req.duration_sec > 5.0 && cand_dur > 5.0 {
        let diff = (req.duration_sec - cand_dur).abs();
        if diff <= 3.0 {
            score += 0.30;
        } else if diff <= 8.0 {
            score += 0.18;
        } else if diff > 45.0 {
            score -= 0.45;
        }
    }
    score
}

fn token_overlap(a: &str, b: &str) -> f64 {
    let ta = normalize_tokens(a);
    let tb = normalize_tokens(b);
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let hits = ta.iter().filter(|t| tb.contains(*t)).count();
    hits as f64 / ta.len().max(tb.len()).max(1) as f64
}

fn is_allowed_itunes_url(url: &str, kind: AllowedUrlKind) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return false;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return false;
    }
    let host = authority.to_ascii_lowercase();
    if host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return false;
    }
    match kind {
        AllowedUrlKind::ItunesSearch => host == "itunes.apple.com",
        AllowedUrlKind::AppleArtwork => {
            host.len() > ".mzstatic.com".len() && host.ends_with(".mzstatic.com")
        }
    }
}

fn normalize_tokens(s: &str) -> HashSet<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn curl_download(
    url: &str,
    kind: AllowedUrlKind,
    max_time_sec: u32,
    stop_flag: &AtomicBool,
) -> Option<Vec<u8>> {
    if !is_allowed_itunes_url(url, kind) {
        return None;
    }
    let curl = Path::new(r"C:\Windows\System32\curl.exe");
    let exe = if curl.is_file() {
        curl
    } else {
        Path::new("curl.exe")
    };
    let mut cmd = Command::new(exe);
    cmd.args([
        "-fsSL",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-redirs",
        "3",
        "--compressed",
        "--max-time",
        &max_time_sec.to_string(),
        "--max-filesize",
        &MAX_IMAGE_BYTES.to_string(),
        "--",
        url,
    ]);
    let mut child = cmd
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        while let Ok(n) = stdout.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if buf.len().saturating_add(n) > MAX_IMAGE_BYTES {
                buf.clear();
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        buf
    });

    let started = Instant::now();
    let deadline = started + CURL_TIMEOUT;
    let exited_ok = loop {
        let now = Instant::now();
        if stop_flag.load(Ordering::Acquire) || now >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return None;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                let sleep_for =
                    if now.saturating_duration_since(started) < Duration::from_millis(80) {
                        Duration::from_millis(2)
                    } else {
                        Duration::from_millis(8)
                    };
                thread::sleep(sleep_for);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };

    let bytes = reader.join().ok()?;
    (exited_ok && !bytes.is_empty()).then_some(bytes)
}

fn is_valid_image(bytes: &[u8]) -> bool {
    if bytes.len() < MIN_IMAGE_BYTES || bytes.len() > MAX_IMAGE_BYTES {
        return false;
    }
    is_jpeg(bytes) || is_png(bytes) || is_webp(bytes)
}

pub(crate) fn image_short_side(bytes: &[u8]) -> Option<u32> {
    image_dimensions(bytes).map(|(w, h)| w.min(h))
}

fn is_hd_image(bytes: &[u8]) -> bool {
    is_valid_image(bytes)
        && image_dimensions(bytes).is_some_and(|(w, h)| w.min(h) >= MIN_HD_SHORT_SIDE)
}

fn is_jpeg(b: &[u8]) -> bool {
    b.len() >= 3 && b[0] == 0xFF && b[1] == 0xD8 && b[2] == 0xFF
}

fn is_png(b: &[u8]) -> bool {
    b.len() >= 8 && &b[0..8] == b"\x89PNG\r\n\x1a\n"
}

fn is_webp(b: &[u8]) -> bool {
    b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP"
}

fn image_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if is_png(b) && b.len() >= 24 {
        let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
        let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
        return (w > 0 && h > 0).then_some((w, h));
    }
    if is_webp(b) {
        return image::ImageReader::with_format(Cursor::new(b), image::ImageFormat::WebP)
            .into_dimensions()
            .ok()
            .filter(|&(w, h)| w > 0 && h > 0);
    }
    if is_jpeg(b) {
        let mut i = 2usize;
        while i + 9 < b.len() {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < b.len() && b[i] == 0xFF {
                i += 1;
            }
            if i >= b.len() {
                break;
            }
            let marker = b[i];
            i += 1;
            if matches!(marker, 0xD8 | 0xD9 | 0x01) || (0xD0..=0xD7).contains(&marker) {
                continue;
            }
            if i + 2 > b.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([b[i], b[i + 1]]) as usize;
            if seg_len < 2 || i + seg_len > b.len() {
                break;
            }
            if matches!(
                marker,
                0xC0 | 0xC1
                    | 0xC2
                    | 0xC3
                    | 0xC5
                    | 0xC6
                    | 0xC7
                    | 0xC9
                    | 0xCA
                    | 0xCB
                    | 0xCD
                    | 0xCE
                    | 0xCF
            ) && seg_len >= 7
            {
                let h = u16::from_be_bytes([b[i + 3], b[i + 4]]) as u32;
                let w = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
                return (w > 0 && h > 0).then_some((w, h));
            }
            i += seg_len;
        }
    }
    None
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{byte:02X}");
            }
        }
    }
    out
}

fn fnv1a_64(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(title: &str, artist: &str, duration_sec: f64) -> HdCoverRequest {
        HdCoverRequest {
            track_key: "k".to_string(),
            source_app_id: "Spotify.exe".to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            album: String::new(),
            duration_sec,
        }
    }

    #[test]
    fn builds_clean_itunes_queries() {
        assert_eq!(
            build_itunes_query(&req("M83 - Midnight City (Official)", "SomeChannel", 243.0)),
            Some("M83 Midnight City".to_string())
        );
        assert_eq!(
            build_itunes_query(&req(
                "Artist - Song | Official Music Video | Channel",
                "Channel",
                210.0
            )),
            Some("Artist Song".to_string())
        );
        assert_eq!(
            build_itunes_query(&req("Artist - Song ／ Subtitle", "Channel", 210.0)),
            Some("Artist Song".to_string())
        );
        assert_eq!(
            build_itunes_query(&req("Superfly「花蔭」", "Superfly", 220.0)),
            Some("Superfly 花蔭".to_string())
        );
        assert_eq!(
            build_itunes_query(&req("【imase】NIGHT DANCER", "imase", 210.0)),
            Some("imase NIGHT DANCER".to_string())
        );
        assert_eq!(
            build_itunes_query(&req("【Official MV】YOASOBI「アイドル」", "", 213.0)),
            Some("YOASOBI アイドル".to_string())
        );
        assert_eq!(
            build_itunes_query(&req("VIRAL CLIP - Artist - Song", "Channel", 200.0)),
            Some("Artist Song".to_string())
        );
        assert_eq!(
            build_itunes_query(&req("Artist A × Artist B - Song", "Channel", 200.0)),
            Some("Artist A × Artist B Song".to_string())
        );
        assert_eq!(
            build_itunes_query(&req("İ official video", "", 180.0)),
            Some("İ".to_string())
        );
        assert_eq!(
            build_itunes_query(&req("aK official video", "", 180.0)),
            Some("aK".to_string())
        );
        assert_eq!(
            build_itunes_query(&req("Midnight City", "M83 - 02/12/2023 #live", 243.0)),
            Some("Midnight City M83".to_string())
        );
        assert_eq!(build_itunes_query(&req("   ", "M83", 100.0)), None);
    }

    #[test]
    fn cover_penalty_uses_whole_token_and_negative_cache_ttl_is_20_minutes() {
        let r_discover = req("Discover", "Artist", 200.0);
        assert!(score_candidate(&r_discover, "Discover", "Artist", "", 200.0) >= 0.85);
        let r_recovery = req("Recovery", "Artist", 200.0);
        assert!(score_candidate(&r_recovery, "Recovery", "Artist", "", 200.0) >= 0.85);
        let r_uncover = req("Uncover", "Artist", 200.0);
        assert!(score_candidate(&r_uncover, "Uncover", "Artist", "", 200.0) >= 0.85);
        let r_song = req("Midnight City", "M83", 243.0);
        assert!(score_candidate(&r_song, "Midnight City (Cover)", "M83", "", 243.0) < 0.85);
        assert_eq!(NEGATIVE_CACHE_TTL, Duration::from_secs(20 * 60));
    }

    #[test]
    fn scores_exact_match_above_threshold_and_penalizes_karaoke() {
        let r = req("Midnight City", "M83", 243.0);
        assert!(score_candidate(&r, "Midnight City", "M83", "Hurry Up", 243.5) >= 0.85);
        assert!(score_candidate(&r, "Midnight City (Karaoke)", "M83", "", 243.5) < 0.85);
        assert!(score_candidate(&r, "Midnight City", "M83", "", 400.0) < 0.85);
        // Non-zero artist overlap required when artist is present.
        assert!(score_candidate(&r, "Midnight City", "Different Artist", "", 243.5) == 0.0);
        // Single-word candidate title must not match a much longer playing title.
        let long_req = req("A Long Song About Love", "", 210.0);
        assert!(score_candidate(&long_req, "Love", "Someone", "", 210.0) < 0.85);
        let short_req = req("Love", "", 210.0);
        assert!(score_candidate(&short_req, "A Long Song About Love", "Someone", "", 210.0) < 0.85);
    }

    #[test]
    fn validates_allowed_itunes_and_artwork_urls() {
        assert!(is_allowed_itunes_url(
            "https://itunes.apple.com/search?term=m83&entity=song",
            AllowedUrlKind::ItunesSearch
        ));
        assert!(!is_allowed_itunes_url(
            "http://itunes.apple.com/search?term=m83",
            AllowedUrlKind::ItunesSearch
        ));
        assert!(!is_allowed_itunes_url(
            "https://itunes.apple.com@evil.com/search",
            AllowedUrlKind::ItunesSearch
        ));
        assert!(!is_allowed_itunes_url(
            "https://itunes.apple.com:8443/search",
            AllowedUrlKind::ItunesSearch
        ));
        assert!(!is_allowed_itunes_url(
            "https://itunes.apple.com/search\n--output=pwn",
            AllowedUrlKind::ItunesSearch
        ));

        assert!(is_allowed_itunes_url(
            "https://is1-ssl.mzstatic.com/image/thumb/Music/1000x1000bb.jpg",
            AllowedUrlKind::AppleArtwork
        ));
        assert!(!is_allowed_itunes_url(
            "https://mzstatic.com/image/1000x1000bb.jpg",
            AllowedUrlKind::AppleArtwork
        ));
        assert!(!is_allowed_itunes_url(
            "https://evilmzstatic.com/image/1000x1000bb.jpg",
            AllowedUrlKind::AppleArtwork
        ));
        assert!(!is_allowed_itunes_url(
            "https://is1-ssl.mzstatic.com.evil.com/image.jpg",
            AllowedUrlKind::AppleArtwork
        ));
        assert!(!is_allowed_itunes_url(
            "https://is1-ssl.mzstatic.com@evil.com/image.jpg",
            AllowedUrlKind::AppleArtwork
        ));
        assert!(!is_allowed_itunes_url(
            "https://is1-ssl.mzstatic.com:443/image.jpg",
            AllowedUrlKind::AppleArtwork
        ));
    }

    #[test]
    fn parses_png_dimensions_fails_closed_on_unparsed_images_and_encodes_urls() {
        let mut png = vec![0u8; MIN_IMAGE_BYTES];
        png[0..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[16..20].copy_from_slice(&1000u32.to_be_bytes());
        png[20..24].copy_from_slice(&1000u32.to_be_bytes());
        assert_eq!(image_dimensions(&png), Some((1000, 1000)));
        assert_eq!(image_short_side(&png), Some(1000));
        assert!(is_hd_image(&png));

        png[16..20].copy_from_slice(&200u32.to_be_bytes());
        png[20..24].copy_from_slice(&200u32.to_be_bytes());
        assert!(!is_hd_image(&png));

        // Corrupt/unparseable JPEG and WebP must fail closed rather than count as HD.
        let mut bad_jpg = vec![0u8; MIN_IMAGE_BYTES];
        bad_jpg[0..3].copy_from_slice(&[0xFF, 0xD8, 0xFF]);
        assert!(!is_hd_image(&bad_jpg));

        let mut bad_webp = vec![0u8; MIN_IMAGE_BYTES];
        bad_webp[0..4].copy_from_slice(b"RIFF");
        bad_webp[8..12].copy_from_slice(b"WEBP");
        assert!(!is_hd_image(&bad_webp));

        assert_eq!(url_encode("M83 & Co"), "M83+%26+Co");
    }
}
