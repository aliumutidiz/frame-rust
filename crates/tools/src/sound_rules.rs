//! When a wallpaper with sound has to be silent: another application plays, or a fullscreen or
//! maximized window is open on any monitor.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use frame_audio::OtherAudioMonitor;
use frame_scene::{AppRuleAction, AppSettings};

/// A worker asks at least twice a second while its wallpaper runs. After a longer gap (a pause)
/// nobody listened, so the wait for silence starts again.
const LONGEST_GAP: Duration = Duration::from_secs(3);

/// How long a new monitor may need to hear what the one before it heard.
const MONITOR_STARTS: Duration = Duration::from_secs(1);

/// What the saved settings say about sound, without the part that the desktop host answers.
#[derive(Clone, PartialEq, Eq)]
struct Rules {
    mute_on_other_audio: bool,
    /// Play again behind a window once the PC has been silent for this long.
    resume_after: Option<Duration>,
    /// Programs with a `Keep Running` rule, whose sound does not count.
    exempt: Vec<String>,
}

impl Rules {
    fn of(settings: &AppSettings) -> Self {
        Self {
            mute_on_other_audio: settings.mute_on_other_audio,
            resume_after: (settings.mute_on_fullscreen || settings.mute_on_maximized)
                .then_some(settings.resume_audio_minutes)
                .filter(|&minutes| minutes > 0)
                .map(|minutes| Duration::from_secs(u64::from(minutes) * 60)),
            exempt: settings
                .app_rules
                .iter()
                .filter(|rule| rule.action == AppRuleAction::KeepRunning)
                .map(|rule| rule.exe_name.clone())
                .collect(),
        }
    }
}

/// Rules saved while the wallpaper runs, until its loop takes them.
fn new_rules() -> MutexGuard<'static, Option<Rules>> {
    static NEW_RULES: Mutex<Option<Rules>> = Mutex::new(None);
    NEW_RULES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Has the running wallpaper follow the sound rules of `settings`, from any thread.
pub(crate) fn follow(settings: &AppSettings) {
    *new_rules() = Some(Rules::of(settings));
}

/// Applies the saved sound rules to one wallpaper.
pub(crate) struct SoundRules {
    rules: Rules,
    audible: bool,
    other_audio: Option<OtherAudioMonitor>,
    /// When new rules replaced a monitor that heard another application.
    heard_before: Option<Instant>,
    silence: Silence,
}

impl SoundRules {
    /// Starts listening to other applications when a rule needs it and the wallpaper is `audible`
    /// at all.
    pub(crate) fn start(settings: &AppSettings, audible: bool) -> Self {
        Self::with(Rules::of(settings), audible)
    }

    fn with(rules: Rules, audible: bool) -> Self {
        let listens = audible && (rules.mute_on_other_audio || rules.resume_after.is_some());
        Self {
            other_audio: listens.then(|| OtherAudioMonitor::start_ignoring(rules.exempt.clone())),
            heard_before: None,
            silence: Silence::new(
                rules.mute_on_other_audio,
                rules.resume_after,
                Instant::now(),
            ),
            rules,
            audible,
        }
    }

    /// Whether the wallpaper must be silent now. `window_mute` comes from the desktop host.
    pub(crate) fn silenced(&mut self, window_mute: bool) -> bool {
        let saved = new_rules().take();
        if let Some(rules) = saved
            && rules != self.rules
        {
            let heard_before = self.other_app_plays().then(Instant::now);
            let new = Self {
                heard_before,
                ..Self::with(rules, self.audible)
            };
            let old = std::mem::replace(self, new);
            // The picture does not wait for the old monitor to end.
            std::thread::spawn(move || drop(old));
        }
        let playing = self.other_app_plays();
        self.silence.update(Instant::now(), window_mute, playing)
    }

    fn other_app_plays(&self) -> bool {
        self.other_audio
            .as_ref()
            .is_some_and(OtherAudioMonitor::is_other_app_playing)
            || self
                .heard_before
                .is_some_and(|at| at.elapsed() < MONITOR_STARTS)
    }

    pub(crate) fn stop(&mut self) {
        if let Some(monitor) = self.other_audio.as_mut() {
            monitor.stop();
        }
    }
}

/// The decision itself, without clocks or devices.
struct Silence {
    mute_on_other_audio: bool,
    /// Play again behind a window once the PC has been silent for this long.
    resume_after: Option<Duration>,
    /// Since when a window covers a monitor and no other application has played.
    quiet_since: Instant,
    last_update: Instant,
    covered: bool,
}

impl Silence {
    const fn new(mute_on_other_audio: bool, resume_after: Option<Duration>, now: Instant) -> Self {
        Self {
            mute_on_other_audio,
            resume_after,
            quiet_since: now,
            last_update: now,
            covered: false,
        }
    }

    fn update(&mut self, now: Instant, covered: bool, playing: bool) -> bool {
        let just_covered = covered && !self.covered;
        if playing || just_covered || now.duration_since(self.last_update) > LONGEST_GAP {
            self.quiet_since = now;
        }
        self.covered = covered;
        self.last_update = now;
        let waited = self
            .resume_after
            .is_some_and(|wait| now.duration_since(self.quiet_since) >= wait);
        self.mute_on_other_audio && playing || covered && !waited
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_secs(300);

    /// Updates twice a second for `secs` and returns the last answer.
    fn run(
        rules: &mut Silence,
        now: &mut Instant,
        secs: u64,
        covered: bool,
        playing: bool,
    ) -> bool {
        let mut silenced = false;
        for _ in 0..secs * 2 {
            *now += Duration::from_millis(500);
            silenced = rules.update(*now, covered, playing);
        }
        silenced
    }

    #[test]
    fn rules_saved_while_it_runs_are_followed_and_the_same_ones_change_nothing() {
        let mut settings = AppSettings::default();
        // A muted wallpaper listens to nobody, so this needs no sound server.
        let mut sound = SoundRules::start(&settings, false);
        assert!(sound.silenced(true));
        let since = sound.silence.quiet_since;
        settings.pause_on_maximized = !settings.pause_on_maximized;
        follow(&settings);
        assert!(sound.silenced(true));
        assert_eq!(sound.silence.quiet_since, since);

        settings.mute_on_maximized = true;
        settings.resume_audio_minutes = 5;
        settings.app_rules = vec![frame_scene::AppRule {
            exe_name: "obs64.exe".into(),
            action: AppRuleAction::KeepRunning,
        }];
        follow(&settings);
        assert!(sound.silenced(true));
        assert_eq!(sound.silence.resume_after, Some(WAIT));
        assert_eq!(sound.rules.exempt, ["obs64.exe"]);
        assert!(sound.other_audio.is_none());

        // What the last monitor heard counts until the next one had time to listen.
        sound.heard_before = Some(Instant::now());
        settings.mute_on_other_audio = true;
        follow(&settings);
        assert!(sound.silenced(false));
        sound.heard_before = Some(Instant::now() - MONITOR_STARTS);
        assert!(!sound.silenced(false));
    }

    #[test]
    fn a_quiet_moment_in_a_film_stays_silent() {
        let mut now = Instant::now();
        let mut rules = Silence::new(true, None, now);
        assert!(!run(&mut rules, &mut now, 600, false, false));
        assert!(run(&mut rules, &mut now, 60, true, true));
        assert!(run(&mut rules, &mut now, 3600, true, false));
        assert!(!run(&mut rules, &mut now, 1, false, false));
    }

    #[test]
    fn sound_returns_after_the_wait_and_leaves_when_another_app_plays() {
        let mut now = Instant::now();
        let mut rules = Silence::new(false, Some(WAIT), now);
        // The silence before the window opened does not count.
        assert!(!run(&mut rules, &mut now, 900, false, false));
        assert!(run(&mut rules, &mut now, 299, true, false));
        assert!(!run(&mut rules, &mut now, 2, true, false));
        assert!(run(&mut rules, &mut now, 1, true, true));
        assert!(run(&mut rules, &mut now, 299, true, false));
        assert!(!run(&mut rules, &mut now, 2, true, false));
    }

    #[test]
    fn a_pause_starts_the_wait_again() {
        let mut now = Instant::now();
        let mut rules = Silence::new(false, Some(WAIT), now);
        assert!(run(&mut rules, &mut now, 200, true, false));
        now += Duration::from_secs(600);
        assert!(rules.update(now, true, false));
        assert!(run(&mut rules, &mut now, 299, true, false));
        assert!(!run(&mut rules, &mut now, 2, true, false));
    }

    #[test]
    fn without_windows_only_the_other_app_rule_applies() {
        let mut now = Instant::now();
        let mut on = Silence::new(true, Some(WAIT), now);
        assert!(run(&mut on, &mut now, 5, false, true));
        assert!(!run(&mut on, &mut now, 1, false, false));
        let mut off = Silence::new(false, Some(WAIT), now);
        assert!(!run(&mut off, &mut now, 5, false, true));
    }
}
