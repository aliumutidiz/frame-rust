//! What the manager tells a wallpaper worker while it runs, so that a change needs no new worker.

use std::io::{self, Write};

use serde::{Deserialize, Serialize};

/// Start argument of a worker whose manager writes a [`WorkerChange`] per line to its stdin.
pub const LIVE_CHANGES_FLAG: &str = "--live-changes";

/// How loud a wallpaper is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallpaperSound {
    /// `0..=100`.
    pub volume: u8,
    pub muted: bool,
}

impl WallpaperSound {
    /// The volume as a factor (`0.0..=1.0`).
    #[must_use]
    pub fn factor(self) -> f32 {
        f32::from(self.volume.min(100)) / 100.0
    }
}

/// One change, sent as a line of JSON such as `{"sound":{"volume":40,"muted":false}}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkerChange {
    Sound(WallpaperSound),
    Pause(bool),
    /// The rules for pausing and silence changed in the saved settings.
    Rules,
}

impl WorkerChange {
    /// Writes the change to the stdin of a worker.
    pub fn send(self, worker: &mut impl Write) -> io::Result<()> {
        let mut line = serde_json::to_vec(&self)?;
        line.push(b'\n');
        worker.write_all(&line)
    }

    /// Reads one line; `None` for a change this version does not know.
    #[must_use]
    pub fn parse_line(line: &[u8]) -> Option<Self> {
        serde_json::from_slice(line).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_one_line_of_json_and_unknown_ones_are_skipped() {
        let quieter = WorkerChange::Sound(WallpaperSound {
            volume: 40,
            muted: false,
        });
        let mut sent = Vec::new();
        quieter.send(&mut sent).unwrap();
        assert_eq!(sent, b"{\"sound\":{\"volume\":40,\"muted\":false}}\n");
        assert_eq!(WorkerChange::parse_line(&sent), Some(quieter));
        sent.clear();
        WorkerChange::Rules.send(&mut sent).unwrap();
        assert_eq!(sent, b"\"rules\"\n");
        assert_eq!(WorkerChange::parse_line(&sent), Some(WorkerChange::Rules));
        assert_eq!(WorkerChange::parse_line(b"{\"fps\":60}"), None);
        assert_eq!(WorkerChange::parse_line(b""), None);
    }

    #[test]
    fn the_factor_never_exceeds_full_volume() {
        let factor = |volume| {
            WallpaperSound {
                volume,
                muted: false,
            }
            .factor()
        };
        assert_eq!([factor(0), factor(50), factor(200)], [0.0, 0.5, 1.0]);
    }
}
