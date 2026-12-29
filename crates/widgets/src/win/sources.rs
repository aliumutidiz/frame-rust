//! What the widgets show. A source is read only while a shown widget asks for it.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use frame_audio::{
    MediaPlaybackState, MediaTransportCommand, SmtcMediaMonitor, WasapiLoopbackCapture,
};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Globalization::{
    GetLocaleInfoEx, LOCALE_S1159, LOCALE_S2359, LOCALE_SABBREVDAYNAME1, LOCALE_SABBREVMONTHNAME1,
    LOCALE_SDAYNAME1, LOCALE_SMONTHNAME1, LOCALE_SNAME, LOCALE_SSHORTESTDAYNAME1,
};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, MIB_IF_TABLE2,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GetSystemTime, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation,
    SystemTimeToTzSpecificLocalTimeEx,
};
use windows::core::PCWSTR;

use super::gpu::Gpu;
use super::weather::Weather;
use crate::library;
use crate::value::{Clock, Names, Value, Values};

/// Of the locale called `name`, or of the user's.
fn locale_text(name: Option<&str>, kind: u32) -> Option<String> {
    let mut buffer = [0u16; 128];
    let name: Option<Vec<u16>> = name.map(|n| n.encode_utf16().chain(Some(0)).collect());
    let name = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
    // SAFETY: the buffer is given with its length and the name ends with a zero; a null one is the
    // user's.
    let length = unsafe { GetLocaleInfoEx(name, kind, Some(&mut buffer)) };
    (length > 1).then(|| String::from_utf16_lossy(&buffer[..length as usize - 1]))
}

/// The user's locale, such as `tr-TR`.
#[must_use]
pub fn user_language() -> String {
    locale_text(None, LOCALE_SNAME).unwrap_or_else(|| "en".into())
}

/// Month and day names in the app's `language`, which need not be Windows'.
#[must_use]
pub fn names(language: &str) -> Names {
    let first = |tag: &str| tag.split(['-', '_']).next().unwrap_or("").to_lowercase();
    // The user's own region of the same language stays: British days are not American ones.
    let own = language.is_empty() || first(&user_language()) == first(language);
    let locale = (!own).then_some(match first(language).as_str() {
        "tr" => "tr-TR",
        "es" => "es-ES",
        "fr" => "fr-FR",
        "vi" => "vi-VN",
        "ru" => "ru-RU",
        "zh" => "zh-CN",
        "ar" => "ar-SA",
        "fa" => "fa-IR",
        // As the words are for a language the app does not have.
        _ => "en-US",
    });
    let mut names = Names::default();
    let fill = |slot: &mut String, kind: u32| {
        if let Some(text) = locale_text(locale, kind) {
            *slot = text;
        }
    };
    for (i, slot) in names.months.iter_mut().enumerate() {
        fill(slot, LOCALE_SMONTHNAME1 + i as u32);
    }
    for (i, slot) in names.short_months.iter_mut().enumerate() {
        fill(slot, LOCALE_SABBREVMONTHNAME1 + i as u32);
    }
    // Windows counts the days from Monday, as `Names` does.
    for (i, slot) in names.days.iter_mut().enumerate() {
        fill(slot, LOCALE_SDAYNAME1 + i as u32);
    }
    for (i, slot) in names.short_days.iter_mut().enumerate() {
        fill(slot, LOCALE_SABBREVDAYNAME1 + i as u32);
    }
    for (i, slot) in names.shortest_days.iter_mut().enumerate() {
        fill(slot, LOCALE_SSHORTESTDAYNAME1 + i as u32);
    }
    fill(&mut names.am, LOCALE_S1159);
    fill(&mut names.pm, LOCALE_S2359);
    names
}

#[must_use]
pub fn local_time() -> Clock {
    // SAFETY: a plain read of the system clock.
    clock_from(unsafe { GetLocalTime() })
}

fn clock_from(t: windows::Win32::Foundation::SYSTEMTIME) -> Clock {
    Clock {
        year: t.wYear,
        month: t.wMonth as u8,
        day: t.wDay as u8,
        // Windows counts from Sunday.
        weekday: ((t.wDayOfWeek + 6) % 7) as u8,
        hour: t.wHour as u8,
        minute: t.wMinute as u8,
        second: t.wSecond as u8,
    }
}

/// The time in a city of `cities`, by Windows' own rules for its zone.
#[must_use]
pub fn city_time(city: &str) -> Option<Clock> {
    thread_local! {
        static ZONES: std::cell::RefCell<std::collections::HashMap<&'static str, DYNAMIC_TIME_ZONE_INFORMATION>> =
            std::cell::RefCell::default();
    }
    let key = crate::cities::zone(city)?;
    let zone = ZONES.with_borrow_mut(|zones| {
        if let Some(zone) = zones.get(key) {
            return Some(*zone);
        }
        let wanted: Vec<u16> = key.encode_utf16().collect();
        let found = (0..400).map_while(|index| {
            let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
            // SAFETY: an out parameter of the right type; past the last index it reports so.
            (unsafe { EnumDynamicTimeZoneInformation(index, &mut zone) } == 0).then_some(zone)
        });
        let zone = found.into_iter().find(|zone| {
            let name = &zone.TimeZoneKeyName;
            let length = name.iter().position(|c| *c == 0).unwrap_or(name.len());
            name[..length] == wanted[..]
        })?;
        zones.insert(key, zone);
        Some(zone)
    })?;
    let mut there = windows::Win32::Foundation::SYSTEMTIME::default();
    // SAFETY: a zone Windows gave, its own clock and an out parameter.
    unsafe {
        SystemTimeToTzSpecificLocalTimeEx(Some(&zone), &GetSystemTime(), &mut there).ok()?;
    }
    Some(clock_from(there))
}

/// Sets the clocks of the cities a widget's settings name.
pub fn set_cities(widget: &crate::format::Widget, values: &mut Values) {
    for setting in &widget.settings {
        if !matches!(setting.kind, crate::format::SettingKind::City { .. }) {
            continue;
        }
        let Some(Value::Text(city)) = values.get(&format!("settings.{}", setting.key)) else {
            continue;
        };
        if let Some(clock) = city_time(&city) {
            values.clocks.insert(setting.key.clone(), clock);
        }
    }
}

fn ticks(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

/// Busy and total processor time since start.
fn processor_times() -> Option<(u64, u64)> {
    let (mut idle, mut kernel, mut user) = Default::default();
    // SAFETY: three out parameters of the right type.
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()? };
    // Kernel time includes the idle time.
    let total = ticks(kernel) + ticks(user);
    Some((total.saturating_sub(ticks(idle)), total))
}

/// Bytes received and sent by the network adapters since start.
fn network_bytes() -> Option<(u64, u64)> {
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: the table is read within its `NumEntries` rows and freed once.
    unsafe {
        if GetIfTable2(&mut table).is_err() || table.is_null() {
            return None;
        }
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        let (mut down, mut up) = (0u64, 0u64);
        for row in rows {
            // Real adapters only: filters and virtual layers count the same bytes again.
            let hardware = row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
            if hardware && row.OperStatus == IfOperStatusUp && row.Type != IF_TYPE_SOFTWARE_LOOPBACK
            {
                down = down.wrapping_add(row.InOctets);
                up = up.wrapping_add(row.OutOctets);
            }
        }
        FreeMibTable(table.cast());
        Some((down, up))
    }
}

struct Media {
    monitor: SmtcMediaMonitor,
    revision: u64,
    cover_revision: u64,
}

/// How long after the last sound bars are still followed closely.
const QUIET_AFTER: Duration = Duration::from_secs(2);

/// What a read brought.
#[derive(Debug, Clone, Copy, Default)]
pub struct Changed {
    /// Time, readings or the player: any widget may show something new.
    pub readings: bool,
    /// The sound's bars only.
    pub sound: bool,
}

/// Every source, with what it needs running.
pub struct Sources {
    needed: BTreeSet<String>,
    language: String,
    processor: Option<(u64, u64)>,
    network: Option<((u64, u64), Instant)>,
    gpu: Option<Gpu>,
    media: Option<Media>,
    audio: Option<WasapiLoopbackCapture>,
    pub weather: Weather,
    last_second: Option<Instant>,
    last_disk: Option<Instant>,
    last_gpu: Option<Instant>,
    heard: Option<Instant>,
    /// Loudness left and right, as shown.
    needles: [f32; 2],
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            needed: BTreeSet::new(),
            language: user_language(),
            processor: None,
            network: None,
            gpu: None,
            media: None,
            audio: None,
            weather: Weather::default(),
            last_second: None,
            last_disk: None,
            last_gpu: None,
            heard: None,
            needles: [0.0; 2],
        }
    }
}

/// Which groups of sources a set of paths reads.
fn groups(paths: &BTreeSet<String>) -> BTreeSet<String> {
    paths
        .iter()
        .filter_map(|path| path.split('.').next())
        .map(str::to_string)
        .collect()
}

impl Sources {
    #[must_use]
    pub fn language(&self) -> &str {
        &self.language
    }

    /// Starts what the paths ask for and stops the rest.
    pub fn require(&mut self, paths: &BTreeSet<String>) {
        self.needed = groups(paths);
        if self.needed.contains("media") {
            if self.media.is_none() {
                let monitor = SmtcMediaMonitor::start_with_options(
                    frame_audio::media::MediaSourceFilter::All,
                    true,
                    false,
                );
                self.media = Some(Media {
                    monitor,
                    revision: u64::MAX,
                    cover_revision: u64::MAX,
                });
            }
        } else {
            self.media = None;
        }
        if self.needed.contains("audio") {
            if self.audio.is_none() {
                self.audio = Some(WasapiLoopbackCapture::start());
            }
        } else {
            self.audio = None;
        }
        if !self.needed.contains("gpu") {
            self.gpu = None;
        }
        // A newly asked source is read at once.
        self.last_second = None;
        self.last_disk = None;
        self.last_gpu = None;
    }

    /// Whether bars are moving with sound, which wants drawing many times a second. In silence
    /// they are looked at as often as everything else.
    #[must_use]
    pub fn animates(&self) -> bool {
        self.audio.is_some() && self.heard.is_some_and(|at| at.elapsed() < QUIET_AFTER)
    }

    /// Pauses capturing while nothing is shown.
    pub fn pause(&self, paused: bool) {
        if let Some(audio) = &self.audio {
            audio.set_paused(paused);
        }
    }

    pub fn media_command(&self, command: MediaTransportCommand) {
        if let Some(media) = &self.media {
            media.monitor.send_transport(command);
        }
    }

    /// Reads what is due into `values`.
    pub fn read(&mut self, values: &mut Values) -> Changed {
        let mut changed = false;
        let mut sound = false;
        let now = Instant::now();
        let clock = local_time();
        if clock != values.clock {
            values.clock = clock;
            changed = true;
        }
        if let Some(audio) = &self.audio {
            let snapshot = audio.snapshot();
            let spectrum: Vec<f32> = snapshot
                .left_64
                .iter()
                .zip(&snapshot.right_64)
                .map(|(l, r)| (l + r) / 2.0)
                .collect();
            if spectrum.iter().any(|v| *v > 0.005) {
                self.heard = Some(now);
            }
            sound = spectrum.len() != values.spectrum.len()
                || spectrum
                    .iter()
                    .zip(&values.spectrum)
                    .any(|(a, b)| (a - b).abs() > 0.004);
            // As a needle moves: up at once, down slowly.
            let loud = |bands: &[f32]| {
                let sum: f32 = bands.iter().map(|v| v.min(1.0)).sum();
                (sum / bands.len().max(1) as f32 * 260.0).min(100.0)
            };
            let sides = [
                ("audio.left", loud(&snapshot.left_64)),
                ("audio.right", loud(&snapshot.right_64)),
            ];
            for ((key, now), held) in sides.into_iter().zip(&mut self.needles) {
                let before = *held;
                *held = if now > *held {
                    now
                } else {
                    *held * 0.86 + now * 0.14
                };
                if *held < 0.2 {
                    *held = 0.0;
                }
                sound |= (before - *held).abs() > 0.3;
                values.number(key, f64::from(held.round()));
            }
            values.number(
                "audio.level",
                f64::from(((self.needles[0] + self.needles[1]) / 2.0).round()),
            );
            if sound {
                values.spectrum = spectrum;
            }
        }
        changed |= self.read_media(values);
        if self
            .last_second
            .is_none_or(|at| now - at >= Duration::from_millis(990))
        {
            self.last_second = Some(now);
            self.read_system(values, now);
            changed = true;
        }
        Changed {
            readings: changed,
            sound,
        }
    }

    fn read_media(&mut self, values: &mut Values) -> bool {
        let Some(media) = &mut self.media else {
            return false;
        };
        let changed = media.monitor.snapshot_if_changed(&mut media.revision);
        let playing = changed.is_some();
        let snapshot = changed.unwrap_or_else(|| media.monitor.latest());
        let present = snapshot.state != MediaPlaybackState::Stopped || !snapshot.title.is_empty();
        values.flag("media.present", present);
        values.flag(
            "media.playing",
            snapshot.state == MediaPlaybackState::Playing,
        );
        values.text("media.title", snapshot.title.clone());
        values.text("media.artist", snapshot.artist.clone());
        values.text("media.album", snapshot.album_title.clone());
        values.number("media.position", snapshot.position_sec);
        values.number("media.duration", snapshot.duration_sec);
        let progress = if snapshot.duration_sec > 0.0 {
            snapshot.position_sec / snapshot.duration_sec * 100.0
        } else {
            0.0
        };
        values.number("media.progress", progress.clamp(0.0, 100.0));
        if snapshot.thumbnail_rev != media.cover_revision {
            media.cover_revision = snapshot.thumbnail_rev;
            values.cover = snapshot
                .thumbnail_bytes
                .as_deref()
                .and_then(|bytes| library::decode_picture(bytes).ok())
                .map(Arc::new);
            return true;
        }
        playing
    }

    fn read_system(&mut self, values: &mut Values, now: Instant) {
        let needs = |group: &str| self.needed.contains(group);
        if needs("cpu")
            && let Some((busy, total)) = processor_times()
        {
            if let Some((last_busy, last_total)) = self.processor {
                let span = total.saturating_sub(last_total);
                if span > 0 {
                    let share = busy.saturating_sub(last_busy) as f64 / span as f64;
                    values.sample("cpu.usage", (share * 100.0).clamp(0.0, 100.0));
                }
            } else {
                values.number("cpu.usage", 0.0);
            }
            self.processor = Some((busy, total));
        }
        if needs("memory") {
            let mut status = MEMORYSTATUSEX {
                dwLength: size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            // SAFETY: `dwLength` is set as the function requires.
            if unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok() {
                let used = status.ullTotalPhys.saturating_sub(status.ullAvailPhys);
                values.sample("memory.usage", f64::from(status.dwMemoryLoad));
                values.number("memory.used", used as f64);
                values.number("memory.total", status.ullTotalPhys as f64);
                values.number("memory.free", status.ullAvailPhys as f64);
            }
        }
        if needs("network")
            && let Some(bytes) = network_bytes()
        {
            if let Some(((down, up), then)) = self.network {
                let seconds = (now - then).as_secs_f64().max(0.001);
                values.sample(
                    "network.down",
                    bytes.0.saturating_sub(down) as f64 / seconds,
                );
                values.sample("network.up", bytes.1.saturating_sub(up) as f64 / seconds);
            } else {
                values.number("network.down", 0.0);
                values.number("network.up", 0.0);
            }
            self.network = Some((bytes, now));
        }
        // Every other second: it costs a call per engine of the card.
        if self.needed.contains("gpu")
            && self
                .last_gpu
                .is_none_or(|at| now - at >= Duration::from_millis(1900))
        {
            self.last_gpu = Some(now);
            match &mut self.gpu {
                Some(gpu) => {
                    if let Some(load) = gpu.sample() {
                        values.sample("gpu.usage", load);
                    }
                }
                None => {
                    self.gpu = Some(Gpu::new());
                    values.number("gpu.usage", 0.0);
                }
            }
        }
        if self.needed.contains("disk")
            && self
                .last_disk
                .is_none_or(|at| now - at >= Duration::from_secs(30))
        {
            self.last_disk = Some(now);
            read_disk(values);
        }
        if self.needed.contains("battery") {
            let mut status = SYSTEM_POWER_STATUS::default();
            // SAFETY: an out parameter of the right type.
            if unsafe { GetSystemPowerStatus(&mut status) }.is_ok() {
                let present = status.BatteryFlag & 128 == 0 && status.BatteryLifePercent <= 100;
                values.flag("battery.present", present);
                values.number(
                    "battery.level",
                    if present {
                        f64::from(status.BatteryLifePercent)
                    } else {
                        0.0
                    },
                );
                values.flag("battery.charging", status.ACLineStatus == 1);
            }
        }
        if self.needed.contains("system") {
            // SAFETY: a plain read.
            values.number("system.uptime", unsafe { GetTickCount64() } as f64 / 1000.0);
            let env = |name: &str| std::env::var(name).unwrap_or_default();
            values.set("system.user", Value::Text(env("USERNAME")));
            values.set("system.computer", Value::Text(env("COMPUTERNAME")));
        }
    }
}

fn read_disk(values: &mut Values) {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let path: Vec<u16> = format!("{drive}\\").encode_utf16().chain(Some(0)).collect();
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: the path is nul-terminated; the out parameters are u64.
    let read = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(path.as_ptr()),
            None,
            Some(&mut total),
            Some(&mut free),
        )
    };
    if read.is_ok() && total > 0 {
        let used = total.saturating_sub(free);
        values.number("disk.usage", used as f64 / total as f64 * 100.0);
        values.number("disk.used", used as f64);
        values.number("disk.free", free as f64);
        values.number("disk.total", total as f64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_machine_is_read() {
        let mut sources = Sources::default();
        let paths = [
            "cpu.usage",
            "memory.usage",
            "network.down",
            "disk.usage",
            "system.uptime",
            "gpu.usage",
        ]
        .map(String::from)
        .into();
        sources.require(&paths);
        let mut values = Values::default();
        assert!(sources.read(&mut values).readings);
        let number = |key: &str| match values.get(key) {
            Some(Value::Number(n)) => n,
            other => panic!("{key}: {other:?}"),
        };
        assert!(number("memory.usage") > 1.0);
        assert!(number("disk.usage") > 0.0);
        assert!(number("system.uptime") > 1.0);
        assert!(values.clock.year >= 2026);
        // Whatever the language of this Windows is.
        for (language, monday, december) in [
            ("en", "Monday", "December"),
            ("tr", "Pazartesi", "Aralık"),
            ("es", "lunes", "diciembre"),
            ("fr", "lundi", "décembre"),
            ("vi", "Thứ Hai", "Tháng Mười Hai"),
            ("ru", "понедельник", "декабрь"),
            ("zh-CN", "星期一", "十二月"),
        ] {
            let names = names(language);
            assert_eq!(names.days[0].to_lowercase(), monday.to_lowercase());
            assert_eq!(names.months[11].to_lowercase(), december.to_lowercase());
        }
        for language in ["ar", "fa"] {
            assert!(!names(language).days[0].is_ascii(), "{language}");
        }
        assert!(!user_language().is_empty());
        for (city, _) in crate::cities::CITIES {
            assert!(city_time(city).is_some(), "{city}");
        }
    }
}
