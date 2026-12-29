//! Login auto-start through an XDG autostart entry:
//! `$XDG_CONFIG_HOME/autostart/io.github.frame_rust.Manager.desktop` (Desktop Application
//! Autostart Specification).
//!
//! Nothing is written unless the user toggles **Start at login**, except to repair an existing
//! entry whose executable no longer exists. `Hidden=true` or
//! `X-GNOME-Autostart-enabled=false` mean the user disabled it in their desktop, like Task
//! Manager on Windows, and are preserved.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const FILE_NAME: &str = "io.github.frame_rust.Manager.desktop";
const GROUP: &str = "[Desktop Entry]";

fn entry_path() -> Option<PathBuf> {
    Some(
        frame_scene::linux_paths::config_home()?
            .join("autostart")
            .join(FILE_NAME),
    )
}

/// What to start at login: the running executable, without the ` (deleted)` mark
/// `/proc/self/exe` gets after an upgrade, or the `AppImage` it was started from.
fn current_exe() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let text = exe.to_string_lossy();
    let exe = match text.strip_suffix(" (deleted)") {
        Some(stripped) => PathBuf::from(stripped),
        None => exe,
    };
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    Ok(prefer_appimage(exe, var("APPIMAGE"), var("APPDIR")))
}

/// An `AppImage` runs from a temporary mount (`APPDIR`), so the image file itself must be
/// started. `APPIMAGE` inherited from another application's image is ignored.
fn prefer_appimage(exe: PathBuf, image: Option<PathBuf>, appdir: Option<PathBuf>) -> PathBuf {
    match image {
        Some(image)
            if image.is_absolute()
                && image.is_file()
                && appdir.is_none_or(|dir| exe.starts_with(dir)) =>
        {
            image
        }
        _ => exe,
    }
}

/// Formats the `Exec` value launching `exe_path` hidden. The argument is quoted and escaped per
/// the Desktop Entry Specification (quoting rules, then string escapes, `%` doubled).
#[must_use]
pub fn format_autostart_command(exe_path: &Path) -> String {
    let mut out = String::from("\"");
    for c in exe_path.to_string_lossy().chars() {
        match c {
            // Quoting adds one backslash, which the string escape then doubles.
            '"' | '`' | '$' => {
                out.push_str(r"\\");
                out.push(c);
            }
            '\\' => out.push_str(r"\\\\"),
            '\n' => out.push_str(r"\n"),
            '\t' => out.push_str(r"\t"),
            '\r' => out.push_str(r"\r"),
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push_str("\" --minimized");
    out
}

/// The `TryExec` value: the bare program path with only the string escapes. The session skips
/// the entry once that program is gone, for example after the package was removed.
fn format_try_exec(exe_path: &Path) -> String {
    exe_path
        .to_string_lossy()
        .replace('\\', r"\\")
        .replace('\n', r"\n")
        .replace('\t', r"\t")
        .replace('\r', r"\r")
}

/// Recovers the executable path from an `Exec` value.
fn extract_exe_path(exec: &str) -> Option<PathBuf> {
    // Undo the string escapes of the value type first.
    let mut unescaped = String::new();
    let mut chars = exec.trim().chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            unescaped.push(c);
            continue;
        }
        match chars.next()? {
            's' => unescaped.push(' '),
            'n' => unescaped.push('\n'),
            't' => unescaped.push('\t'),
            'r' => unescaped.push('\r'),
            other => unescaped.push(other),
        }
    }
    let exe = if let Some(rest) = unescaped.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => out.push(chars.next()?),
                c => out.push(c),
            }
        }
        out
    } else {
        unescaped.split_whitespace().next()?.to_string()
    };
    let exe = exe.replace("%%", "%");
    (!exe.is_empty()).then(|| PathBuf::from(exe))
}

fn entry_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let mut in_group = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_group = line == GROUP;
        } else if in_group
            && let Some((name, value)) = line.split_once('=')
            && name.trim_end() == key
        {
            return Some(value.trim_start());
        }
    }
    None
}

fn is_blocked(text: &str) -> bool {
    entry_value(text, "Hidden") == Some("true")
        || entry_value(text, "X-GNOME-Autostart-enabled") == Some("false")
}

/// Renders the entry, keeping the user's disable markers from `previous`.
fn render_entry(exe: &Path, previous: Option<&str>) -> String {
    let mut text = format!(
        "{GROUP}\nType=Application\nName=frame-rust\nComment=Animated wallpaper manager\nComment[vi]=Trình quản lý hình nền động\n\
         TryExec={}\nExec={}\nTerminal=false\nStartupNotify=false\n",
        format_try_exec(exe),
        format_autostart_command(exe)
    );
    for key in ["Hidden", "X-GNOME-Autostart-enabled"] {
        if let Some(value) = previous.and_then(|p| entry_value(p, key)) {
            text.push_str(&format!("{key}={value}\n"));
        }
    }
    text
}

fn write_entry(path: &Path, exe: &Path, previous: Option<&str>) -> io::Result<()> {
    // The specification's `%%` is not honoured by GLib or systemd when they look for the file.
    if exe.to_string_lossy().contains('%') {
        return Err(io::Error::other(
            "the desktop cannot start a program whose path contains `%`",
        ));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, render_entry(exe, previous))
}

fn set_enabled_at(path: &Path, enabled: bool, exe: &Path) -> io::Result<()> {
    if enabled {
        // An explicit enable in the app overrides an earlier disable in the desktop.
        write_entry(path, exe, None)
    } else {
        match fs::remove_file(path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }
}

fn read_entry() -> Option<String> {
    fs::read_to_string(entry_path()?).ok()
}

fn target_exists(text: &str) -> bool {
    entry_value(text, "Exec")
        .and_then(extract_exe_path)
        .is_some_and(|p| p.is_file())
}

/// Returns `true` if the desktop's autostart settings disabled the entry.
pub fn is_task_manager_startup_disabled() -> bool {
    read_entry().is_some_and(|text| is_blocked(&text))
}

/// Returns `true` if the autostart entry exists, is not disabled and its executable exists.
#[must_use]
pub fn is_autostart_enabled() -> bool {
    read_entry().is_some_and(|text| !is_blocked(&text) && target_exists(&text))
}

/// Reconciles the displayed toggle with the entry on launch; never creates a new one and only
/// repairs an enabled entry whose executable is gone.
pub fn reconcile_autostart_on_launch() -> bool {
    let (Some(path), Some(text)) = (entry_path(), read_entry()) else {
        return false;
    };
    if is_blocked(&text) {
        return false;
    }
    if target_exists(&text) {
        return true;
    }
    match current_exe().and_then(|exe| write_entry(&path, &exe, Some(&text))) {
        Ok(()) => is_autostart_enabled(),
        Err(err) => {
            tracing::warn!("could not repair the autostart entry: {err}");
            false
        }
    }
}

/// Creates or removes the autostart entry for the running executable.
pub fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    let path = entry_path().ok_or_else(|| "no configuration directory (HOME unset)".to_string())?;
    let exe =
        current_exe().map_err(|e| format!("Failed to locate the frame-rust executable: {e}"))?;
    set_enabled_at(&path, enabled, &exe).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appimage_is_started_instead_of_its_mount() {
        let exe = PathBuf::from("/tmp/.mount_x/usr/bin/frame-ui");
        let image = Some(PathBuf::from("/bin/sh"));
        let inside = Some(PathBuf::from("/tmp/.mount_x"));
        let other = Some(PathBuf::from("/tmp/.mount_y"));
        assert_eq!(
            prefer_appimage(exe.clone(), image.clone(), inside.clone()),
            Path::new("/bin/sh")
        );
        assert_eq!(prefer_appimage(exe.clone(), image, other), exe);
        let missing = Some(PathBuf::from("/no/such.AppImage"));
        assert_eq!(prefer_appimage(exe.clone(), missing, inside), exe);
    }

    #[test]
    fn exec_quoting_round_trips() {
        assert_eq!(
            format_autostart_command(Path::new(r#"/a"$\%"#)),
            r#""/a\\"\\$\\\\%%" --minimized"#
        );
        for path in [
            "/usr/bin/frame-rust",
            "/opt/my apps/it's $HOME `x` 100%\\n/f",
        ] {
            let exec = format_autostart_command(Path::new(path));
            assert_eq!(extract_exe_path(&exec), Some(PathBuf::from(path)), "{exec}");
        }
    }

    #[test]
    fn enable_disable_and_desktop_block_markers() {
        let dir = std::env::temp_dir().join(format!("frame-autostart-{}", std::process::id()));
        let path = dir.join("autostart").join(FILE_NAME);
        let exe = Path::new("/bin/sh");
        set_enabled_at(&path, true, exe).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!is_blocked(&text) && target_exists(&text));
        assert_eq!(entry_value(&text, "TryExec"), Some("/bin/sh"));
        assert_eq!(format_try_exec(Path::new(r"/a b\c")), r"/a b\\c");
        let disabled = format!("{text}Hidden=true\n");
        assert!(is_blocked(&disabled));
        assert!(is_blocked(&render_entry(exe, Some(&disabled))));
        assert!(is_blocked(&format!(
            "{text}X-GNOME-Autostart-enabled=false\n"
        )));
        set_enabled_at(&path, false, exe).unwrap();
        set_enabled_at(&path, false, exe).unwrap();
        assert!(!path.exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
