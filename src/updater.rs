use std::io::{self, BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const RELEASES_API_URL: &str = "https://api.github.com/repos/hypeoman/frostwin/releases/latest";
const CHECK_INTERVAL: Duration = Duration::from_secs(3600);
const STARTUP_DELAY: Duration = Duration::from_secs(5);
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

enum Progress {
    Current,
    Downloading,
    Ready(ChildStdin),
}

struct Check {
    manual: bool,
    cancelled: bool,
    downloading: bool,
    progress: Receiver<Progress>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Restart,
    Current,
    Failed,
}

// Owned by the tray thread. Only the worker touches the network or waits for the helper.
pub struct Updater {
    pub auto_enabled: bool,
    next_check: Instant,
    failed: bool,
    active: Option<Check>,
}

impl Updater {
    pub fn new(auto_enabled: bool) -> Self {
        // Never get into an immediate close/relaunch loop if setup failed or a
        // release was accidentally packaged with the old binary.
        let previous = std::env::args_os().nth(1);
        let (failed, delay) = match previous.as_deref().and_then(|s| s.to_str()) {
            Some("--update-failed") => (true, CHECK_INTERVAL),
            Some("--updated") => (false, CHECK_INTERVAL),
            _ => (false, STARTUP_DELAY),
        };
        Self {
            auto_enabled,
            next_check: Instant::now() + delay,
            failed,
            active: None,
        }
    }

    pub fn toggle_auto(&mut self) {
        self.auto_enabled = !self.auto_enabled;
        if self.auto_enabled {
            self.next_check = Instant::now();
        } else if let Some(check) = &mut self.active {
            check.cancelled = !check.manual;
        }
    }

    pub fn menu_item(&self) -> (String, bool) {
        let label = match &self.active {
            Some(check) if check.downloading => "Updating... (Обновление...)".into(),
            Some(_) => "Checking for updates... (Проверка...)".into(),
            None if self.failed => "Update failed — retry (Повторить обновление)".into(),
            None => format!("Check and update (Проверить и обновить) v{CURRENT_VERSION}"),
        };
        (label, self.active.is_some())
    }

    fn begin_check(&mut self, manual: bool) -> Option<mpsc::Sender<Progress>> {
        if self.active.is_some() || (!manual && !self.auto_enabled) {
            return None;
        }
        let (tx, progress) = mpsc::channel();
        self.active = Some(Check {
            manual,
            cancelled: false,
            downloading: false,
            progress,
        });
        Some(tx)
    }

    pub fn start(&mut self, manual: bool) {
        let Some(tx) = self.begin_check(manual) else {
            return;
        };
        // A failed check, spawn or download disconnects the channel.
        let _ = std::thread::Builder::new().spawn(move || -> io::Result<()> {
            let result = if let Some(version) = latest_version()? {
                if tx.send(Progress::Downloading).is_err() {
                    return Ok(());
                }
                Progress::Ready(prepare_update(&version)?)
            } else {
                Progress::Current
            };
            let _ = tx.send(result);
            Ok(())
        });
    }

    pub fn poll(&mut self) -> Action {
        let Some(check) = &mut self.active else {
            if self.auto_enabled && Instant::now() >= self.next_check {
                self.start(false);
            }
            return Action::None;
        };
        let result = match check.progress.try_recv() {
            Err(TryRecvError::Empty) => return Action::None,
            Ok(Progress::Downloading) => {
                check.downloading = true;
                return Action::None;
            }
            other => other,
        };

        let manual = check.manual;
        let cancelled = check.cancelled;
        self.active = None;
        self.next_check = Instant::now() + CHECK_INTERVAL;
        if cancelled {
            // Dropping the pipe without an acknowledgement cancels installation.
            return Action::None;
        }
        let action = match result {
            Ok(Progress::Current) => Action::Current,
            Ok(Progress::Ready(mut pipe)) => {
                if pipe.write_all(b"install\n").is_ok() {
                    return Action::Restart;
                }
                Action::Failed
            }
            _ => Action::Failed,
        };
        self.failed = action == Action::Failed;
        if manual {
            action
        } else {
            Action::None
        }
    }
}

fn system_dir() -> io::Result<PathBuf> {
    let root = std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("No SystemRoot"))?;
    Ok(PathBuf::from(root).join("System32"))
}

fn latest_version() -> io::Result<Option<String>> {
    let output = Command::new(system_dir()?.join("curl.exe"))
        .args([
            "-q",
            "--proto",
            "=https",
            "-fsSL",
            "--max-time",
            "15",
            "-H",
            "User-Agent: frostwin-updater",
            "-H",
            "Accept: application/vnd.github+json",
            RELEASES_API_URL,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("Release check failed"));
    }
    parse_release(&String::from_utf8_lossy(&output.stdout), CURRENT_VERSION)
}

fn parse_release(body: &str, current: &str) -> io::Result<Option<String>> {
    let invalid = || io::Error::other("Invalid release version");
    let version = body
        .split_once("\"tag_name\"")
        .and_then(|(_, rest)| rest.trim_start().strip_prefix(':'))
        .and_then(|rest| rest.trim_start().strip_prefix("\"v"))
        .and_then(|rest| rest.split_once('"'))
        .map(|(version, _)| version)
        .ok_or_else(invalid)?;
    let parse = |s: &str| -> Option<[u32; 3]> {
        let mut parts = s.split('.');
        let mut result = [0; 3];
        for part in &mut result {
            let n = parts.next()?;
            if !n.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *part = n.parse().ok()?;
        }
        parts.next().is_none().then_some(result)
    };
    let newer = parse(version).ok_or_else(invalid)? > parse(current).ok_or_else(invalid)?;
    Ok(newer.then(|| version.to_owned()))
}

fn powershell(script: &str) -> io::Result<Command> {
    let mut command = Command::new(system_dir()?.join(r"WindowsPowerShell\v1.0\powershell.exe"));
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    Ok(command)
}

fn prepare_update(version: &str) -> io::Result<ChildStdin> {
    // The script is embedded in the binary. Paths and release data are never
    // interpolated into a command line or evaluated as PowerShell code.
    let mut helper = powershell(include_str!("update.ps1"))?
        .env("FROSTWIN_PARENT", std::process::id().to_string())
        .env("FROSTWIN_VERSION", version)
        .stderr(Stdio::null())
        .spawn()?;
    let mut response = String::new();
    BufReader::new(helper.stdout.take().unwrap()).read_line(&mut response)?;
    if response.trim() != "ready" {
        return Err(io::Error::other("Update preparation failed"));
    }
    Ok(helper.stdin.take().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_newer_numeric_release_can_be_installed() {
        let parse = |tag: &str| parse_release(&format!(r#"{{"tag_name": "{tag}"}}"#), "1.2.9");
        assert_eq!(parse("v1.2.10").unwrap().as_deref(), Some("1.2.10"));
        assert_eq!(parse("v1.2.9").unwrap(), None);
        assert_eq!(parse("v1.1.20").unwrap(), None);
        for bad in [
            "v2",
            "v2.0.0-beta",
            "v2.0.0/../other",
            "v2.0.+1",
            "v2.0.0.1",
        ] {
            assert!(parse(bad).is_err());
        }
        assert!(parse_release("{}", "1.2.9").is_err());
    }

    // Use the same pipe and acknowledgement as the real helper, without installing.
    fn ready_helper(tx: &mpsc::Sender<Progress>) -> std::process::Child {
        let mut child = powershell("if ([Console]::ReadLine() -ne 'install') { exit 1 }")
            .unwrap()
            .spawn()
            .unwrap();
        tx.send(Progress::Ready(child.stdin.take().unwrap()))
            .unwrap();
        child
    }

    #[test]
    fn both_modes_authorize_one_install_after_preparation() {
        for manual in [true, false] {
            let mut updates = Updater::new(!manual);
            let tx = updates.begin_check(manual).unwrap();
            assert!(updates.begin_check(true).is_none());
            tx.send(Progress::Downloading).unwrap();
            assert_eq!(updates.poll(), Action::None);
            assert!(updates.menu_item().1);
            let mut helper = ready_helper(&tx);
            assert_eq!(updates.poll(), Action::Restart);
            assert!(helper.wait().unwrap().success());
            assert_eq!(updates.poll(), Action::None);
        }
    }

    #[test]
    fn disabling_auto_cancels_only_automatic_installs() {
        for manual in [true, false] {
            let mut updates = Updater::new(true);
            let tx = updates.begin_check(manual).unwrap();
            let mut helper = ready_helper(&tx);
            updates.toggle_auto();
            let action = updates.poll();
            assert_eq!(action == Action::Restart, manual);
            assert_eq!(helper.wait().unwrap().success(), manual);
            assert!(updates.begin_check(false).is_none());
        }
    }

    #[test]
    fn failed_preparation_is_retryable_and_background_checks_are_quiet() {
        for manual in [true, false] {
            let mut updates = Updater::new(true);
            drop(updates.begin_check(manual).unwrap());
            assert_eq!(updates.poll() == Action::Failed, manual);
            assert!(updates.failed);
            let tx = updates.begin_check(manual).unwrap();
            tx.send(Progress::Current).unwrap();
            assert_eq!(updates.poll() == Action::Current, manual);
            assert!(!updates.failed);
            assert!(!updates.menu_item().1);
        }
    }

    #[test]
    fn losing_the_helper_does_not_close_the_app() {
        let mut updates = Updater::new(false);
        let tx = updates.begin_check(true).unwrap();
        let mut helper = ready_helper(&tx);
        helper.kill().unwrap();
        helper.wait().unwrap();
        assert_eq!(updates.poll(), Action::Failed);
    }
}
