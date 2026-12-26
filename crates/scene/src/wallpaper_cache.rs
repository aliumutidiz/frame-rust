//! Where the wallpaper cache is and which wallpapers keep one.
//!
//! Each wallpaper in use has its own folder. Choosing another one deletes the folder of the old
//! one, so the cache never holds more than what is on the monitors.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The compiled shaders of a scene.
pub const SHADERS_FILE: &str = "shaders.bin";

const LAST_FRAME_PREFIX: &str = "last-frame-";

/// Name of the last picture of a wallpaper in a window of this size.
#[must_use]
pub fn last_frame_file(width: u32, height: u32) -> String {
    format!("{LAST_FRAME_PREFIX}{width}x{height}.jpg")
}

/// Folder that holds the cache of every wallpaper.
#[must_use]
pub fn root() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    let base = crate::linux_paths::cache_home()?;
    #[cfg(not(target_os = "linux"))]
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    Some(base.join("frame-rust").join("wallpaper-cache"))
}

/// Folder of one wallpaper: its own name, to recognize it, and a hash of the whole path.
#[must_use]
pub fn dir_for(wallpaper: &Path) -> Option<PathBuf> {
    Some(root()?.join(folder_name(wallpaper)))
}

fn folder_name(wallpaper: &Path) -> String {
    let key = crate::normalize_wallpaper_key(wallpaper);
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    let name: String = key
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(32)
        .collect();
    format!("{name}-{hash:016x}")
}

/// Deletes the cache of every wallpaper that is not in `wallpapers`.
pub fn keep_only<'a>(wallpapers: impl IntoIterator<Item = &'a Path>) {
    if let Some(root) = root() {
        keep_only_in(&root, wallpapers);
    }
}

fn keep_only_in<'a>(root: &Path, wallpapers: impl IntoIterator<Item = &'a Path>) {
    let Ok(folders) = std::fs::read_dir(root) else {
        return;
    };
    let kept: HashSet<String> = wallpapers.into_iter().map(folder_name).collect();
    for folder in folders.flatten() {
        if folder
            .file_name()
            .to_str()
            .is_some_and(|name| kept.contains(name))
        {
            continue;
        }
        // One file at a time and only ours: a folder with anything else in it stays.
        for file in std::fs::read_dir(folder.path()).into_iter().flatten() {
            let Ok(file) = file else { continue };
            let name = file.file_name();
            let name = name.to_string_lossy();
            // With `shaders.`, also a temporary file that was left behind.
            if name.starts_with("shaders.") || name.starts_with(LAST_FRAME_PREFIX) {
                let _ = std::fs::remove_file(file.path());
            }
        }
        let _ = std::fs::remove_dir(folder.path());
    }
    // Goes away with its last folder.
    let _ = std::fs::remove_dir(root);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_wallpaper_has_its_own_folder() {
        let a = folder_name(Path::new("D:/content/431960/2887099508"));
        assert!(a.starts_with("2887099508-"), "{a}");
        #[cfg(windows)]
        assert_eq!(
            a,
            folder_name(Path::new("d:\\content\\431960\\2887099508\\"))
        );
        assert_ne!(a, folder_name(Path::new("D:/other/content/2887099508")));
    }

    #[test]
    fn only_the_wallpapers_in_use_keep_their_cache() {
        let root =
            std::env::temp_dir().join(format!("frame-wallpaper-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (old, new) = (Path::new("w/old"), Path::new("w/new"));
        for wallpaper in [old, new] {
            let dir = root.join(folder_name(wallpaper));
            std::fs::create_dir_all(&dir).unwrap();
            for file in [SHADERS_FILE, "shaders.42.tmp", &last_frame_file(1920, 1080)] {
                std::fs::write(dir.join(file), b"x").unwrap();
            }
        }
        let foreign = root.join("mine");
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(foreign.join("notes.txt"), b"x").unwrap();

        keep_only_in(&root, [new]);
        assert!(!root.join(folder_name(old)).exists());
        assert!(
            root.join(folder_name(new))
                .join(last_frame_file(1920, 1080))
                .exists()
        );
        assert!(foreign.join("notes.txt").exists(), "not ours to delete");

        std::fs::remove_dir_all(&foreign).unwrap();
        keep_only_in(&root, []);
        assert!(!root.exists());
    }
}
