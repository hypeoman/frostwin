use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::ERROR_TIMEOUT;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

// Only the UI thread reports progress. Zero means no progress in the last sample.
static PROGRESS: AtomicU8 = AtomicU8::new(0);
pub const MESSAGES: u8 = 1;
pub const TRAY: u8 = 2;
pub const FRAME: u8 = 3;
pub const PRESENT: u8 = 4;

pub fn pulse(stage: u8) {
    PROGRESS.store(stage, Ordering::Relaxed);
}

pub fn start() {
    std::thread::spawn(|| {
        let mut last_stage = MESSAGES;
        let mut missed = 0;
        loop {
            // Count consecutive checks, not wall time spanning suspend/resume.
            std::thread::sleep(Duration::from_millis(500));
            let stage = PROGRESS.swap(0, Ordering::Relaxed);
            if stage != 0 {
                last_stage = stage;
                missed = 0;
                continue;
            }
            missed += 1;
            if missed == 6 {
                // Never wait on the filesystem to release the desktop.
                let _ = std::thread::Builder::new().spawn(move || record_stall(last_stage));
            }
            if missed >= 8 {
                // A blocked GUI call cannot process WM_CLOSE. Only terminate this
                // process, without depending on user32, Explorer or DLL cleanup.
                unsafe { TerminateProcess(GetCurrentProcess(), ERROR_TIMEOUT) };
            }
        }
    });
}

fn record_stall(stage: u8) {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dir = std::path::PathBuf::from(base).join("FrostWin");
    let label = match stage {
        TRAY => "system tray",
        FRAME => "frame preparation",
        PRESENT => "UpdateLayeredWindow",
        _ => "window messages",
    };
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(
        dir.join("last-stall.log"),
        format!(
            "FrostWin {}: no UI progress for 3s at {label}\n",
            env!("CARGO_PKG_VERSION")
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_ui_exits_only_in_the_child_process() {
        const CHILD: &str = "FROSTWIN_WATCHDOG_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            start();
            pulse(PRESENT);
            std::thread::sleep(Duration::from_secs(8));
            panic!("watchdog did not stop the stalled process");
        }

        let dir = std::env::temp_dir().join(format!("frostwin-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "watchdog::tests::stalled_ui_exits_only_in_the_child_process",
            ])
            .env(CHILD, "1")
            .env("LOCALAPPDATA", &dir)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(ERROR_TIMEOUT as i32));
        let log = dir.join("FrostWin").join("last-stall.log");
        assert!(std::fs::read_to_string(&log)
            .unwrap()
            .contains("UpdateLayeredWindow"));
        std::fs::remove_file(log).unwrap();
        std::fs::remove_dir(dir.join("FrostWin")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
