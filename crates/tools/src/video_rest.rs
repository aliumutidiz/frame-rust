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
/// The picture goes at the latest this long after the player is back.
const LONGEST_WAKE: Duration = Duration::from_secs(5);
/// From the first frame being ready until it is on screen.
const ON_SCREEN: Duration = Duration::from_millis(150);

#[derive(Default)]
pub(crate) struct VideoRest {
    paused_since: Option<Instant>,
    /// It was tried in this pause and could not be done.
    refused: bool,
    stills: Vec<StillFrame>,
    /// Where each display's video was, while its player is gone.
    positions: Option<HashMap<String, f64>>,
    waking: Option<(Instant, Option<Instant>)>,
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

    /// Whether the loop should look again soon.
    pub(crate) const fn is_waking(&self) -> bool {
        self.waking.is_some()
    }

    /// Puts the players away when a pause has lasted, and brings them back. Call it on every pass;
    /// `changed` says that the displays did, `free_memory` is "Free GPU memory when paused".
    pub(crate) fn tend(
        &mut self,
        host: &DesktopHost,
        players: &mut HashMap<String, VideoPlayer>,
        changed: bool,
        free_memory: bool,
        (library, config, media): (&Arc<MpvLibrary>, &VideoPlayerConfig, &Path),
    ) {
        let after = rest_after(host.pause_states().values().copied(), free_memory);
        if self.is_asleep() {
            if after.is_none() || changed {
                self.wake(host, players, library, config, media);
            }
            return;
        }
        if let Some((since, ready)) = self.waking {
            let ready = ready.or_else(|| {
                players
                    .values()
                    .all(VideoPlayer::is_video_ready)
                    .then(Instant::now)
            });
            self.waking = Some((since, ready));
            if ready.is_some_and(|at| at.elapsed() >= ON_SCREEN) || since.elapsed() >= LONGEST_WAKE
            {
                self.waking = None;
                self.stills.clear();
                for player in players.values() {
                    let _ = player.start_loops_at_the_beginning();
                }
            }
            return;
        }
        let Some(after) = after else {
            (self.paused_since, self.refused) = (None, false);
            return;
        };
        let since = *self.paused_since.get_or_insert_with(Instant::now);
        if !self.refused && since.elapsed() >= after && !players.is_empty() {
            self.refused = !self.sleep(host, players);
        }
    }

    fn sleep(&mut self, host: &DesktopHost, players: &mut HashMap<String, VideoPlayer>) -> bool {
        let mut positions = HashMap::new();
        for (name, player) in players.iter() {
            let Some(at) = player.position_secs() else {
                return false;
            };
            positions.insert(name.clone(), at);
        }
        let pictures = capture_wallpaper_windows(std::process::id());
        let mut stills = Vec::new();
        for win in host.windows() {
            let bounds = win.monitor().bounds;
            let picture = pictures.iter().find(|p| {
                p.monitor == win.monitor().device_name
                    && (p.width, p.height) == (bounds.width(), bounds.height())
                    // All black: more likely a window that gives nothing away than a dark frame.
                    && p.bgra
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| pixel[..3].iter().any(|c| *c > 6))
            });
            let Some(picture) = picture else {
                return false;
            };
            let picture = Picture {
                width: picture.width,
                height: picture.height,
                bgra: picture.bgra.clone(),
            };
            match StillFrame::show(win.hwnd_isize(), &picture) {
                Ok(still) => stills.push(still),
                Err(err) => {
                    eprintln!("Could not keep the last frame of the video: {err}");
                    return false;
                }
            }
        }
        self.stills = stills;
        self.positions = Some(positions);
        players.clear();
        println!("Paused for a while: the player is put away, its last frame stays.");
        frame_desktop_host::trim_process_working_set();
        true
    }

    fn wake(
        &mut self,
        host: &DesktopHost,
        players: &mut HashMap<String, VideoPlayer>,
        library: &Arc<MpvLibrary>,
        config: &VideoPlayerConfig,
        media: &Path,
    ) {
        let positions = self.positions.take().unwrap_or_default();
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
        self.waking = Some((Instant::now(), None));
        (self.paused_since, self.refused) = (None, false);
    }
}

#[cfg(test)]
mod tests {
    use frame_desktop_host::PauseReason::{Active, AppRulePause, Manual, MaximizedWindow};

    use super::{AFTER, AFTER_TO_FREE_MEMORY, rest_after};

    #[test]
    fn only_a_pause_by_the_user_rests_without_the_setting() {
        let after = |reasons: &[_]| rest_after(reasons.iter().copied(), false);
        assert_eq!(after(&[Manual, Manual]), Some(AFTER));
        assert_eq!(after(&[AppRulePause, AppRulePause]), None);
        assert_eq!(after(&[Manual, MaximizedWindow]), None);
    }

    #[test]
    fn the_setting_frees_memory_in_any_pause_of_every_display() {
        let after = |reasons: &[_]| rest_after(reasons.iter().copied(), true);
        assert_eq!(after(&[Manual]), Some(AFTER_TO_FREE_MEMORY));
        assert_eq!(
            after(&[AppRulePause, MaximizedWindow]),
            Some(AFTER_TO_FREE_MEMORY)
        );
        // A display that still plays needs its player.
        assert_eq!(after(&[MaximizedWindow, Active]), None);
        assert_eq!(after(&[]), None);
    }
}
