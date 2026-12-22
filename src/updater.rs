use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x08000000;
const RELEASES_API_URL: &str = "https://api.github.com/repos/hypeoman/frostwin/releases/latest";
const RELEASES_PAGE_URL: &str = "https://github.com/hypeoman/frostwin/releases/latest";
const CHECK_INTERVAL: Duration = Duration::from_secs(3600); // 1 hour

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub version: String,
    pub download_url: String,
    pub html_url: String,
    pub is_installer: bool,
}

pub struct Updater {
    auto_enabled: Arc<AtomicBool>,
    manual_check: Arc<AtomicBool>,
    checking: Arc<AtomicBool>,
    available: Arc<Mutex<Option<UpdateInfo>>>,
    running: Arc<AtomicBool>,
}

impl Updater {
    pub fn new(initial_auto: bool) -> Self {
        let updater = Self {
            auto_enabled: Arc::new(AtomicBool::new(initial_auto)),
            manual_check: Arc::new(AtomicBool::new(false)),
            checking: Arc::new(AtomicBool::new(false)),
            available: Arc::new(Mutex::new(None)),
            running: Arc::new(AtomicBool::new(true)),
        };
        updater.spawn_worker();
        updater
    }

    pub fn is_auto_enabled(&self) -> bool {
        self.auto_enabled.load(Ordering::Relaxed)
    }

    pub fn toggle_auto(&self) {
        let prev = self.auto_enabled.load(Ordering::Relaxed);
        self.auto_enabled.store(!prev, Ordering::Relaxed);
    }

    pub fn request_manual_check(&self) {
        self.manual_check.store(true, Ordering::Relaxed);
    }

    pub fn is_checking(&self) -> bool {
        self.checking.load(Ordering::Relaxed)
    }

    pub fn available_update(&self) -> Option<UpdateInfo> {
        self.available.lock().ok().and_then(|g| g.clone())
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
    }

    /// Starts downloading and launching the update (or opens the release page in browser).
    pub fn start_update(&self, info: UpdateInfo) {
        std::thread::spawn(move || {
            if info.is_installer && !info.download_url.is_empty() {
                let tmp = std::env::temp_dir().join(format!("frostwin-{}-setup.exe", info.version));
                let tmp_str = tmp.to_string_lossy().to_string();
                let status = Command::new("curl.exe")
                    .args([
                        "-s",
                        "-L",
                        "--fail",
                        "-o",
                        &tmp_str,
                        &info.download_url,
                    ])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();

                if let Ok(s) = status {
                    if s.success() && tmp.exists() {
                        let _ = Command::new(&tmp).spawn();
                        return;
                    }
                }
            }

            // Fallback: open the release page in the default browser
            let url = if !info.html_url.is_empty() {
                &info.html_url
            } else {
                RELEASES_PAGE_URL
            };
            let _ = Command::new("cmd.exe")
                .args(["/c", "start", "", url])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        });
    }

    fn spawn_worker(&self) {
        let auto_enabled = Arc::clone(&self.auto_enabled);
        let manual_check = Arc::clone(&self.manual_check);
        let checking = Arc::clone(&self.checking);
        let available = Arc::clone(&self.available);
        let running = Arc::clone(&self.running);

        std::thread::spawn(move || {
            // Brief delay after app startup before first check
            let mut next_check = Instant::now() + Duration::from_secs(5);

            while running.load(Ordering::Relaxed) {
                let manual = manual_check.swap(false, Ordering::Relaxed);
                let auto_due = auto_enabled.load(Ordering::Relaxed) && Instant::now() >= next_check;

                if manual || auto_due {
                    checking.store(true, Ordering::Relaxed);
                    if let Some(info) = check_latest_release() {
                        if let Ok(mut guard) = available.lock() {
                            *guard = Some(info);
                        }
                    }
                    checking.store(false, Ordering::Relaxed);
                    next_check = Instant::now() + CHECK_INTERVAL;
                }

                std::thread::sleep(Duration::from_millis(500));
            }
        });
    }
}

fn check_latest_release() -> Option<UpdateInfo> {
    let output = Command::new("curl.exe")
        .args([
            "-s",
            "-L",
            "--max-time",
            "15",
            "-H",
            "User-Agent: frostwin-updater",
            "-H",
            "Accept: application/vnd.github+json",
            RELEASES_API_URL,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let body = String::from_utf8_lossy(&output.stdout);
    let tag = extract_json_string(&body, "tag_name")?;
    let remote_ver = tag.trim().trim_start_matches('v').to_string();

    if !is_newer_version(&remote_ver, CURRENT_VERSION) {
        return None;
    }

    let html_url = extract_json_string(&body, "html_url")
        .unwrap_or_else(|| RELEASES_PAGE_URL.to_string());

    // Look for setup.exe asset first, then portable .zip
    let urls = extract_all_json_strings(&body, "browser_download_url");
    let mut download_url = String::new();
    let mut is_installer = false;

    if let Some(setup) = urls.iter().find(|u| u.ends_with("-setup.exe")) {
        download_url = setup.clone();
        is_installer = true;
    } else if let Some(zip) = urls.iter().find(|u| u.ends_with(".zip")) {
        download_url = zip.clone();
        is_installer = false;
    }

    Some(UpdateInfo {
        version: remote_ver,
        download_url,
        html_url,
        is_installer,
    })
}

fn is_newer_version(remote: &str, current: &str) -> bool {
    let parse = |s: &str| -> (u32, u32, u32) {
        let mut parts = s.trim_start_matches('v').split('.').map(|p| {
            p.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse::<u32>()
                .unwrap_or(0)
        });
        (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        )
    };
    parse(remote) > parse(current)
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{}\"", key);
    let idx = json.find(&pattern)?;
    let rest = &json[idx + pattern.len()..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let rest = &rest[1..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_all_json_strings(json: &str, key: &str) -> Vec<String> {
    let pattern = format!("\"{}\"", key);
    let mut results = Vec::new();
    let mut rest = json;
    while let Some(idx) = rest.find(&pattern) {
        rest = &rest[idx + pattern.len()..];
        if let Some(colon) = rest.find(':') {
            let after_colon = rest[colon + 1..].trim_start();
            if let Some(stripped) = after_colon.strip_prefix('"') {
                if let Some(end) = stripped.find('"') {
                    results.push(stripped[..end].to_string());
                    rest = &stripped[end + 1..];
                    continue;
                }
            }
        }
    }
    results
}
