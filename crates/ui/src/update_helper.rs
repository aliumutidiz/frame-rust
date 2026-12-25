//! The second process of a self-update: a copy of the manager, run from the updates folder, that
//! waits for the manager to close, runs Windows Installer and starts the program again.
//!
//! It is a copy because the installer replaces the installed program, and it has a file name of
//! its own because the installer closes every running `frame-rust.exe`.

use std::ffi::OsString;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

/// First argument of the helper process.
const APPLY_UPDATE_FLAG: &str = "--apply-update";
/// Installs an `.msi` that is already on disk, the way the update button does.
pub const INSTALL_UPDATE_FLAG: &str = "--install-update";
/// Starts the program in the tray, without its window.
const MINIMIZED_FLAG: &str = "--minimized";
/// File name of the copy. It must differ from the names the installer closes.
const HELPER_STEM: &str = "frame-rust-updater";
/// How long the manager is given to close before the installer starts anyway.
const MANAGER_EXIT_TIMEOUT: Duration = Duration::from_secs(15);
/// `CREATE_NEW_PROCESS_GROUP`: the helper outlives the manager and its console.
const HELPER_CREATION_FLAGS: u32 = 0x0000_0200;

/// What the helper was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperRequest {
    msi: PathBuf,
    wait_pid: u32,
    relaunch: Option<PathBuf>,
    /// Start the program again in the tray only.
    minimized: bool,
}

impl HelperRequest {
    /// `--apply-update <msi> <pid> [--minimized] [<exe>]`
    fn to_args(&self) -> Vec<OsString> {
        let mut args = vec![
            OsString::from(APPLY_UPDATE_FLAG),
            self.msi.clone().into_os_string(),
            OsString::from(self.wait_pid.to_string()),
        ];
        args.extend(self.minimized.then(|| OsString::from(MINIMIZED_FLAG)));
        args.extend(self.relaunch.clone().map(PathBuf::into_os_string));
        args
    }

    /// Reads the arguments of a helper process; `None` for a normal start.
    #[must_use]
    pub fn from_args(args: &[OsString]) -> Option<Self> {
        let [flag, msi, pid, rest @ ..] = args else {
            return None;
        };
        if flag != APPLY_UPDATE_FLAG {
            return None;
        }
        let (minimized, rest) = match rest {
            [flag, rest @ ..] if flag == MINIMIZED_FLAG => (true, rest),
            _ => (false, rest),
        };
        Some(Self {
            msi: PathBuf::from(msi),
            wait_pid: pid.to_str()?.parse().ok()?,
            relaunch: rest.first().map(PathBuf::from),
            minimized,
        })
    }
}

fn updates_dir(msi: &Path) -> PathBuf {
    msi.parent()
        .map_or_else(std::env::temp_dir, Path::to_path_buf)
}

/// Copies `program` next to the installer, to be started as the helper with [`spawn`].
pub(crate) fn prepare(program: &Path, msi: &Path) -> Result<PathBuf, String> {
    let dir = updates_dir(msi);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("failed to prepare updater dir `{}`: {e}", dir.display()))?;
    copy_helper(program, &dir)
}

/// Starts the copy made by [`prepare`]. It returns at once; the caller has to exit for the
/// installation to go on.
pub(crate) fn spawn(
    helper: &Path,
    msi: &Path,
    wait_pid: u32,
    relaunch: Option<&Path>,
    minimized: bool,
) -> Result<(), String> {
    let request = HelperRequest {
        msi: msi.to_path_buf(),
        wait_pid,
        relaunch: relaunch.map(Path::to_path_buf),
        minimized,
    };
    Command::new(helper)
        .args(request.to_args())
        // Not the install folder, which the installer is about to change.
        .current_dir(updates_dir(msi))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(HELPER_CREATION_FLAGS)
        .spawn()
        .map_err(|e| format!("failed to start the updater: {e}"))?;
    Ok(())
}

fn copy_helper(program: &Path, dir: &Path) -> Result<PathBuf, String> {
    let mut helper = dir.join(format!("{HELPER_STEM}.exe"));
    if std::fs::copy(program, &helper).is_err() {
        // An earlier helper may still be running and holding the file.
        helper = dir.join(format!("{HELPER_STEM}-{}.exe", std::process::id()));
        std::fs::copy(program, &helper)
            .map_err(|e| format!("failed to prepare the updater: {e}"))?;
    }
    Ok(helper)
}

/// Does the helper's work. The program is started again even if the installation fails, so the
/// user is not left without it.
pub fn run(request: &HelperRequest) {
    let logs = crate::logs_dir();
    let _ = std::fs::create_dir_all(&logs);
    let log = Log(logs.join("update.log"));
    log.line(&format!(
        "Updater started (waitPid={}, msi={})",
        request.wait_pid,
        request.msi.display()
    ));

    wait_for_exit(request.wait_pid, MANAGER_EXIT_TIMEOUT);
    std::thread::sleep(Duration::from_millis(300));

    if request.msi.is_file() {
        let args = msiexec_args(&request.msi, &logs.join("msi-upgrade.log"));
        match Command::new(msiexec_path()).args(args).status() {
            Ok(status) => {
                log.line(&format!(
                    "msiexec exited with code {}",
                    status.code().unwrap_or(-1)
                ));
                if status.success() {
                    let _ = std::fs::remove_file(&request.msi);
                }
            }
            Err(err) => log.line(&format!("msiexec failed: {err}")),
        }
    } else {
        log.line(&format!(
            "MSI path missing or not found: {}",
            request.msi.display()
        ));
    }

    let installed = std::env::var_os("LOCALAPPDATA").map(|base| {
        PathBuf::from(base)
            .join("Programs")
            .join("frame-rust")
            .join("frame-rust.exe")
    });
    let target = [installed, request.relaunch.clone()]
        .into_iter()
        .flatten()
        .find(|path| path.is_file());
    if let Some(exe) = target {
        log.line(&format!("Relaunching {}", exe.display()));
        let mut command = Command::new(&exe);
        if request.minimized {
            command.arg(MINIMIZED_FLAG);
        }
        if let Some(dir) = exe.parent() {
            command.current_dir(dir);
        }
        if let Err(err) = command.spawn() {
            log.line(&format!("relaunch failed: {err}"));
        }
    }
}

/// Windows Installer: upgrade with only a progress bar and never restart the computer.
fn msiexec_args(msi: &Path, log: &Path) -> [OsString; 6] {
    [
        "/i".into(),
        msi.into(),
        "/passive".into(),
        "/norestart".into(),
        "/l*v".into(),
        log.into(),
    ]
}

fn msiexec_path() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("msiexec.exe"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("msiexec.exe"))
}

struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: the handle came from `OpenProcess` and is closed only here.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Waits until the process has ended; returns at once if there is none with that id.
fn wait_for_exit(pid: u32, timeout: Duration) {
    // SAFETY: asks only for the right to wait; the result is checked and the handle is owned.
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else {
        return;
    };
    let process = Process(handle);
    let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: the handle stays open while `process` lives.
    let _ = unsafe { WaitForSingleObject(process.0, millis) };
}

/// `update.log`, one time-stamped line per step.
struct Log(PathBuf);

impl Log {
    fn line(&self, message: &str) {
        // SAFETY: `GetLocalTime` only fills the structure it returns.
        let now = unsafe { GetLocalTime() };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0);
        if let Ok(mut file) = file {
            let _ = writeln!(
                file,
                "[{:04}-{:02}-{:02} {:02}:{:02}:{:02}] {message}",
                now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_reads_back_what_the_manager_passes() {
        for minimized in [false, true] {
            let request = HelperRequest {
                msi: PathBuf::from(r"C:\Users\A B\Temp\frame-rust-updates\new.msi"),
                wait_pid: 4321,
                relaunch: Some(PathBuf::from(r"C:\Program Files\x\frame-rust.exe")),
                minimized,
            };
            assert_eq!(HelperRequest::from_args(&request.to_args()), Some(request));
        }
        let normal: Vec<OsString> = vec!["--hidden".into()];
        assert_eq!(HelperRequest::from_args(&normal), None);
    }

    #[test]
    fn the_installer_runs_without_questions_or_restart() {
        let args = msiexec_args(Path::new("new.msi"), Path::new("msi.log"));
        assert_eq!(
            args,
            ["/i", "new.msi", "/passive", "/norestart", "/l*v", "msi.log"].map(OsString::from)
        );
    }

    #[test]
    fn the_helper_is_not_named_like_a_program_the_installer_closes() {
        let dir = std::env::temp_dir().join(format!("frame-rust-helper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = std::env::current_exe().unwrap();
        let helper = copy_helper(&program, &dir).unwrap();
        let name = helper.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(HELPER_STEM) && name != "frame-rust.exe");
        assert!(helper.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn waiting_for_a_finished_process_returns() {
        let mut child = Command::new("cmd.exe")
            .args(["/c", "exit"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let _ = child.wait();
        let started = std::time::Instant::now();
        wait_for_exit(pid, Duration::from_secs(10));
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
