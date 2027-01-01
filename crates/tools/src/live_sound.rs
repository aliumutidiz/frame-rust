//! Live worker changes. One stdin reader handles sound, the manual pause and the saved rules.

use std::io::BufRead;
use std::sync::mpsc::{Receiver, Sender, channel};

use frame_desktop_host::{DesktopHost, FullscreenPauseScope};
use frame_scene::{AppSettings, LIVE_CHANGES_FLAG, WallpaperSound, WorkerChange};

use crate::has_flag;

/// The changes the worker loop has not taken yet.
pub(crate) struct LiveSound(Option<Receiver<WallpaperSound>>);

impl LiveSound {
    /// Listens on stdin when the manager says that it writes there; a worker run from a terminal
    /// leaves it alone. This starts a thread, so the environment has to be set up by now.
    pub(crate) fn start(flags: &[String]) -> Self {
        Self(has_flag(flags, LIVE_CHANGES_FLAG).then(|| {
            let (sender, changes) = channel();
            let never_pauses = has_flag(flags, "--no-pause") || has_flag(flags, "--synthetic");
            std::thread::spawn(move || {
                pass_on(std::io::stdin().lock(), &sender, || {
                    follow_saved_rules(never_pauses);
                });
            });
            changes
        }))
    }

    /// The latest change since the last call. Call it on every pass of the worker loop.
    pub(crate) fn take(&self) -> Option<WallpaperSound> {
        self.0.as_ref()?.try_iter().last()
    }
}

/// Forward sound to the player and pause to the host, even for workers without sound.
fn pass_on(lines: impl BufRead, sender: &Sender<WallpaperSound>, follow_rules: impl Fn()) {
    for line in lines.split(b'\n').map_while(Result::ok) {
        match WorkerChange::parse_line(&line) {
            Some(WorkerChange::Sound(sound)) if sender.send(sound).is_err() => return,
            Some(WorkerChange::Pause(paused)) => DesktopHost::set_manual_pause(paused),
            Some(WorkerChange::Rules) => follow_rules(),
            _ => {}
        }
    }
}

/// Reads the rules for pausing and silence as at the start. Without a readable file the old ones
/// stay.
fn follow_saved_rules(never_pauses: bool) {
    let settings = match AppSettings::load_or_default(&AppSettings::default_path()) {
        Ok(settings) => settings,
        Err(err) => {
            eprintln!("Rules warning: {err}");
            return;
        }
    };
    if !never_pauses {
        let scope = FullscreenPauseScope::PerMonitor;
        DesktopHost::set_pause_policy(crate::build_pause_policy(&settings, scope));
    }
    crate::sound_rules::follow(&settings);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loop_gets_the_latest_change_once() {
        let (sender, changes) = channel();
        let live = LiveSound(Some(changes));
        assert_eq!(live.take(), None);
        let lines = b"{\"sound\":{\"volume\":80,\"muted\":false}}\n\
                      something newer\n\xff\n\"rules\"\n\
                      {\"sound\":{\"volume\":30,\"muted\":true}}\n";
        let rules = std::cell::Cell::new(0);
        pass_on(lines.as_slice(), &sender, || rules.set(rules.get() + 1));
        assert_eq!(rules.get(), 1);
        let latest = WallpaperSound {
            volume: 30,
            muted: true,
        };
        assert_eq!(live.take(), Some(latest));
        assert_eq!(live.take(), None);
        // The manager is gone: the wallpaper keeps playing as it is.
        drop(sender);
        assert_eq!(live.take(), None);
    }

    #[test]
    fn a_worker_run_by_hand_does_not_listen() {
        assert!(LiveSound::start(&["--unmute".to_string()]).0.is_none());
    }
}
