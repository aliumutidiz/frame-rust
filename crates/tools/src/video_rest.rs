//! A video that the user paused can stay paused for hours, and a game wants the graphics memory of
//! one that it paused. After a while its last frame is left in the window and the player goes, with
//! everything it holds; going on builds it again where it was.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use frame_desktop_host::transition::capture_wallpaper_windows;
use frame_desktop_host::{DesktopHost, PauseReason};
use frame_render::still_frame::{Picture, StillFrame};
use frame_video::{MpvLibrary, VideoPlayer, VideoPlayerConfig};

/// How long the player waits, so that a short pause ends at once.
const AFTER: Duration = Duration::from_secs(10);
/// The same with "Free GPU memory when paused", as long as scenes wait.
const AFTER_TO_FREE_MEMORY: Duration = Duration::from_secs(2);
/// How long a player that comes back may take before it is built again; the next one gets longer.
const LONGEST_WAKE: Duration = Duration::from_secs(5);
const LONGEST_PATIENCE: Duration = Duration::from_secs(60);
/// From the first frame being ready until it is on screen.
const ON_SCREEN: Duration = Duration::from_millis(150);

/// What a player is built from.
type Source<'a> = (&'a Arc<MpvLibrary>, &'a VideoPlayerConfig, &'a Path);

#[derive(Default)]
pub(crate) struct VideoRest {
    paused_since: Option<Instant>,
    /// How often it could not be done in this pause, and when to try again.
    refusals: u32,
    try_at: Option<Instant>,
    /// The last frame of each display, until its video shows again.
    stills: HashMap<String, StillFrame>,
    /// Where each display's video was, while its player is gone.
    positions: Option<HashMap<String, f64>>,
    waking: Option<Waking>,
}

struct Waking {
    /// When the players that are still missing were built last, and how often before.
    since: Instant,
    tries: u32,
    positions: HashMap<String, f64>,
    /// Since when each display's first frame is ready.
    ready: HashMap<String, Instant>,
}

/// How long the players of one try get until they are built again.
fn patience(tries: u32) -> Duration {
    let longer = LONGEST_WAKE * 2u32.pow(tries.min(4));
    longer.min(LONGEST_PATIENCE)
}

/// How long to wait after a pause in which the players could not be put away `refusals` times
/// before. A dark frame or a display that changes its resolution is over by then.
fn retry_after(refusals: u32) -> Duration {
    Duration::from_secs(match refusals {
        0 => 10,
        1 => 30,
        _ => 60,
    })
}

/// How long a pause has to last before the players go, or `None` if they stay: while a display
/// plays, and in a pause that is not by the user unless `free_memory` asks for it.
fn rest_after(
    mut reasons: impl Iterator<Item = PauseReason> + Clone,
    free_memory: bool,
) -> Option<Duration> {
    if reasons.clone().next().is_none() || !reasons.clone().all(PauseReason::is_paused) {
        return None;
    }
    if free_memory {
        return Some(AFTER_TO_FREE_MEMORY);
    }
    reasons
        .all(|reason| reason == PauseReason::Manual)
        .then_some(AFTER)
}

impl VideoRest {
    /// Whether the players are gone.
    pub(crate) const fn is_asleep(&self) -> bool {
        self.positions.is_some()
    }

    /// How long the loop may sleep: someone waits for the video to come back, as with scenes.
    pub(crate) fn poll_ms(&self) -> u32 {
        match &self.waking {
            Some(waking) if waking.tries == 0 => 15,
            Some(_) => 100,
            None if self.is_asleep() => 100,
            None => 500,
        }
    }

    /// Puts the players away when a pause has lasted, and brings them back. Call it on every pass;
    /// `changed` says that the displays did, `free_memory` is "Free GPU memory when paused".
    pub(crate) fn tend(
        &mut self,
        host: &DesktopHost,
        players: &mut HashMap<String, VideoPlayer>,
        changed: bool,
        free_memory: bool,
        source: Source<'_>,
    ) {
        let after = rest_after(host.pause_states().values().copied(), free_memory);
        if self.is_asleep() {
            if after.is_none() || changed {
                self.wake(host, players, source);
            }
            return;
        }
        if self.waking.is_some() {
            self.finish_waking(host, players, after.is_some(), source);
            return;
        }
        let Some(after) = after else {
            self.paused_since = None;
            (self.refusals, self.try_at) = (0, None);
            return;
        };
        if changed {
            (self.refusals, self.try_at) = (0, None);
        }
        let since = *self.paused_since.get_or_insert_with(Instant::now);
        let due = self.try_at.unwrap_or(since + after);
        if players.is_empty() || Instant::now() < due {
            return;
        }
        if let Err(why) = self.sleep(host, players) {
            if self.refusals == 0 {
                eprintln!("The paused video keeps its player for now: {why}");
            }
            self.try_at = Some(Instant::now() + retry_after(self.refusals));
            self.refusals += 1;
        }
    }

    fn sleep(
        &mut self,
        host: &DesktopHost,
        players: &mut HashMap<String, VideoPlayer>,
    ) -> Result<(), String> {
        let mut positions = HashMap::new();
        for (name, player) in players.iter() {
            let Some(at) = player.position_secs() else {
                return Err(format!("[{name}] it has no position yet"));
            };
            positions.insert(name.clone(), at);
        }
        let pictures = capture_wallpaper_windows(std::process::id());
        let mut stills = HashMap::new();
        for win in host.windows() {
            let name = &win.monitor().device_name;
            let bounds = win.monitor().bounds;
            let picture = pictures.iter().find(|p| {
                p.monitor == *name
                    && (p.width, p.height) == (bounds.width(), bounds.height())
                    // All black: more likely a window that gives nothing away than a dark frame.
                    && p.bgra
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| pixel[..3].iter().any(|c| *c > 6))
            });
            let Some(picture) = picture else {
                return Err(format!("[{name}] its last frame is dark or cannot be read"));
            };
            let picture = Picture {
                width: picture.width,
                height: picture.height,
                bgra: picture.bgra.clone(),
            };
            let still = StillFrame::show(win.hwnd_isize(), &picture)
                .map_err(|err| format!("[{name}] could not keep its last frame: {err}"))?;
            stills.insert(name.clone(), still);
        }
        self.stills = stills;
        self.positions = Some(positions);
        players.clear();
        eprintln!("Paused for a while: the player is put away, its last frame stays.");
        frame_desktop_host::trim_process_working_set();
        Ok(())
    }

    fn wake(
        &mut self,
        host: &DesktopHost,
        players: &mut HashMap<String, VideoPlayer>,
        source: Source<'_>,
    ) {
        let positions = self.positions.take().unwrap_or_default();
        build_missing(host, players, &positions, source);
        self.waking = Some(Waking {
            since: Instant::now(),
            tries: 0,
            positions,
            ready: HashMap::new(),
        });
        self.paused_since = None;
        (self.refusals, self.try_at) = (0, None);
    }

    /// Takes the last frame off each display whose video shows again. A player that does not come
    /// back is built again: until then its last frame is better than a black display.
    fn finish_waking(
        &mut self,
        host: &DesktopHost,
        players: &mut HashMap<String, VideoPlayer>,
        paused: bool,
        source: Source<'_>,
    ) {
        let Some(waking) = self.waking.as_mut() else {
            return;
        };
        self.stills.retain(|name, _| {
            let Some(player) = players.get(name) else {
                // The display may be gone.
                return host
                    .windows()
                    .iter()
                    .any(|win| win.monitor().device_name == *name);
            };
            if !player.is_video_ready() {
                waking.ready.remove(name);
                return true;
            }
            let at = *waking
                .ready
                .entry(name.clone())
                .or_insert_with(Instant::now);
            if at.elapsed() < ON_SCREEN {
                return true;
            }
            let _ = player.start_loops_at_the_beginning();
            false
        });
        if self.stills.is_empty() {
            self.waking = None;
            return;
        }
        if waking.since.elapsed() < patience(waking.tries) {
            return;
        }
        players.retain(|name, player| !self.stills.contains_key(name) || player.is_video_ready());
        // A game that runs again needs the memory more; the next try is due when it ends.
        if paused {
            return;
        }
        waking.since = Instant::now();
        waking.tries += 1;
        build_missing(host, players, &waking.positions, source);
    }
}

/// Builds a player for each display that has none, where its video was.
fn build_missing(
    host: &DesktopHost,
    players: &mut HashMap<String, VideoPlayer>,
    positions: &HashMap<String, f64>,
    (library, config, media): Source<'_>,
) {
    for win in host.windows() {
        let name = &win.monitor().device_name;
        // The displays may have made one for a new window already.
        if players.contains_key(name) {
            continue;
        }
        let at = positions
            .get(name)
            .or_else(|| positions.values().next())
            .copied()
            .unwrap_or_default();
        let made = crate::attach_video(library, win, config.clone()).and_then(|player| {
            let bounds = win.monitor().bounds;
            player.fit_to_display(bounds.width(), bounds.height());
            player.load_file_at(media, at).map(|()| player)
        });
        match made {
            Ok(player) => {
                players.insert(name.clone(), player);
            }
            Err(err) => eprintln!("[{name}] could not build the player again: {err}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use frame_desktop_host::PauseReason::{
        self, Active, AppFocused, AppRulePause, BatterySaver, BorderlessFullscreen, EnergySaver,
        ExclusiveFullscreen, Manual, MaximizedWindow, OnBattery, SessionLocked,
    };

    use super::{AFTER, AFTER_TO_FREE_MEMORY, patience, rest_after, retry_after};

    /// Every pause that is not by the user.
    const AUTOMATIC: [PauseReason; 9] = [
        SessionLocked,
        BatterySaver,
        EnergySaver,
        OnBattery,
        AppRulePause,
        ExclusiveFullscreen,
        BorderlessFullscreen,
        MaximizedWindow,
        AppFocused,
    ];

    #[test]
    fn only_a_pause_by_the_user_rests_without_the_setting() {
        let after = |reasons: &[_]| rest_after(reasons.iter().copied(), false);
        assert_eq!(after(&[Manual, Manual]), Some(AFTER));
        for reason in AUTOMATIC {
            assert_eq!(after(&[reason, reason]), None, "{reason:?}");
            assert_eq!(after(&[Manual, reason]), None, "{reason:?}");
        }
        assert_eq!(after(&[Active]), None);
        assert_eq!(after(&[]), None);
    }

    #[test]
    fn the_setting_frees_memory_in_any_pause_of_every_display() {
        let after = |reasons: &[_]| rest_after(reasons.iter().copied(), true);
        assert_eq!(after(&[Manual]), Some(AFTER_TO_FREE_MEMORY));
        for reason in AUTOMATIC {
            let both = [reason, Manual];
            assert_eq!(after(&both), Some(AFTER_TO_FREE_MEMORY), "{reason:?}");
        }
        // A display that still plays needs its player.
        assert_eq!(after(&[MaximizedWindow, Active]), None);
        assert_eq!(after(&[]), None);
    }

    #[test]
    fn tries_get_rarer_and_never_stop() {
        let secs = |of: fn(u32) -> Duration| [0, 1, 2, 3, 4, u32::MAX].map(|n| of(n).as_secs());
        assert_eq!(secs(patience), [5, 10, 20, 40, 60, 60]);
        assert_eq!(secs(retry_after), [10, 30, 60, 60, 60, 60]);
    }
}
