use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_ACCEPTS_NOTIFICATIONS, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetLayeredWindowAttributes, GetWindowLongW,
    GetWindowRect, IsIconic, IsWindowVisible, IsZoomed, GWL_EXSTYLE, LWA_ALPHA, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectI {
    #[inline]
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    #[inline]
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    pub fn relative_to(self, origin: RectI) -> Self {
        Self {
            left: self.left - origin.left,
            top: self.top - origin.top,
            right: self.right - origin.left,
            bottom: self.bottom - origin.top,
        }
    }

    #[inline]
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    #[inline]
    pub fn is_contained_in(&self, outer: &RectI) -> bool {
        self.left >= outer.left
            && self.top >= outer.top
            && self.right <= outer.right
            && self.bottom <= outer.bottom
    }
}

#[derive(Clone, Debug)]
pub struct TrackedWindow {
    pub hwnd: isize,
    /// Coordinates relative to the overlay virtual-screen origin (0, 0).
    pub rect: RectI,
}

#[derive(Default)]
pub struct WindowSnapshot {
    pub windows: Vec<TrackedWindow>,
    /// Only monitors where an overlay is allowed, relative to the virtual desktop.
    pub visible_monitors: Vec<RectI>,
}

const MAX_AGE: Duration = Duration::from_millis(500);
const REFRESH: Duration = Duration::from_millis(64);
const IDLE_REFRESH: Duration = Duration::from_millis(200);

/// The UI never waits for a shell query, a DWM call or a thread join. Keep at most
/// one scan in flight, including while changing displays or locking the session.
pub struct WindowTracker {
    requests: SyncSender<(Instant, RectI)>,
    results: Receiver<(Instant, WindowSnapshot)>,
    pending: bool,
    valid_after: Instant,
    latest: Option<(Instant, WindowSnapshot)>,
}

impl WindowTracker {
    pub fn new() -> Self {
        let (requests, scans) = sync_channel::<(Instant, RectI)>(1);
        let (results_tx, results) = sync_channel(1);
        std::thread::spawn(move || {
            let mut quns = QUNS_ACCEPTS_NOTIFICATIONS;
            let mut next_query = Instant::now();
            while let Ok((started, desktop)) = scans.recv() {
                if Instant::now() >= next_query {
                    let mut state = QUNS_ACCEPTS_NOTIFICATIONS;
                    if unsafe { SHQueryUserNotificationState(&mut state) } == 0 {
                        quns = state;
                    }
                    next_query = Instant::now() + Duration::from_secs(1);
                }
                let snapshot = collect_windows(desktop, quns);
                if results_tx.send((started, snapshot)).is_err() {
                    break;
                }
            }
        });
        Self {
            requests,
            results,
            pending: false,
            valid_after: Instant::now(),
            latest: None,
        }
    }

    pub fn reset(&mut self, now: Instant) {
        self.latest = None;
        self.valid_after = now;
    }

    pub fn poll(&mut self, now: Instant, desktop: RectI) -> Option<&WindowSnapshot> {
        if let Ok((started, snapshot)) = self.results.try_recv() {
            self.pending = false;
            if started >= self.valid_after {
                self.latest = Some((started, snapshot));
            }
        }
        let refresh_due = match &self.latest {
            None => true,
            Some((started, snapshot)) => {
                let interval = if snapshot.visible_monitors.is_empty() {
                    IDLE_REFRESH
                } else {
                    REFRESH
                };
                now.duration_since(*started) >= interval
            }
        };
        if !self.pending && refresh_due {
            self.pending = self.requests.try_send((now, desktop)).is_ok();
        }
        // Fail closed on a stalled worker. Never show snow over stale screen bounds.
        self.latest
            .as_ref()
            .filter(|(started, _)| now.duration_since(*started) < MAX_AGE)
            .map(|(_, snapshot)| snapshot)
    }
}

struct MonitorEntry {
    hmon: HMONITOR,
    screen_rect: RECT,
    work_rect: RECT,
    local_rect: RectI,
    suppressed: bool,
}

struct MonitorEnumCtx {
    origin_x: i32,
    origin_y: i32,
    monitors: Vec<MonitorEntry>,
}

struct EnumCtx {
    origin_x: i32,
    origin_y: i32,
    screen_w: i32,
    screen_h: i32,
    monitors: Vec<MonitorEntry>,
    out: Vec<TrackedWindow>,
}

/// Enumerates visible top-level desktop windows in Z-order (front-to-back) and detects
/// monitors occupied by fullscreen, borderless-fullscreen, or maximized applications/games.
fn collect_windows(desktop: RectI, quns: i32) -> WindowSnapshot {
    let (origin_x, origin_y) = (desktop.left, desktop.top);
    let mut mon_ctx = MonitorEnumCtx {
        origin_x,
        origin_y,
        monitors: Vec::with_capacity(4),
    };

    unsafe {
        if EnumDisplayMonitors(
            ptr::null_mut(),
            ptr::null(),
            Some(monitor_enum_proc),
            (&mut mon_ctx as *mut MonitorEnumCtx) as LPARAM,
        ) == 0
            || mon_ctx.monitors.is_empty()
        {
            return WindowSnapshot::default();
        }
    }

    let mut ctx = EnumCtx {
        origin_x,
        origin_y,
        screen_w: desktop.width(),
        screen_h: desktop.height(),
        monitors: mon_ctx.monitors,
        out: Vec::with_capacity(24),
    };

    unsafe {
        if EnumWindows(Some(enum_proc), (&mut ctx as *mut EnumCtx) as LPARAM) == 0 {
            return WindowSnapshot::default();
        }

        // Apply cached Windows shell notification state to catch exclusive
        // Direct3D/Vulkan fullscreen games and presentation mode without blocking on Explorer.
        // Note: QUNS_BUSY is intentionally ignored because it fires even for normal
        // foreground windows on another monitor when any fullscreen/busy app exists.
        let is_d3d_or_pres = quns == QUNS_RUNNING_D3D_FULL_SCREEN || quns == QUNS_PRESENTATION_MODE;
        if is_d3d_or_pres {
            let fg = GetForegroundWindow();
            let mut matched = false;
            if !fg.is_null() && !is_shell_or_desktop_window(fg) {
                let fg_hmon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
                for mon in &mut ctx.monitors {
                    if mon.hmon == fg_hmon {
                        mon.suppressed = true;
                        matched = true;
                    }
                }
            }
            if !matched {
                for mon in &mut ctx.monitors {
                    mon.suppressed = true;
                }
            }
        }
    }

    let visible_monitors: Vec<_> = ctx
        .monitors
        .iter()
        .filter(|m| !m.suppressed)
        .map(|m| m.local_rect)
        .collect();
    if visible_monitors.is_empty() {
        return WindowSnapshot::default();
    }
    ctx.out.retain(|w| {
        !ctx.monitors
            .iter()
            .any(|m| m.suppressed && w.rect.is_contained_in(&m.local_rect))
    });

    WindowSnapshot {
        windows: ctx.out,
        visible_monitors,
    }
}

unsafe extern "system" fn monitor_enum_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let ctx = &mut *(lparam as *mut MonitorEnumCtx);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(hmon, &mut info) != 0 {
        let r = info.rcMonitor;
        ctx.monitors.push(MonitorEntry {
            hmon,
            screen_rect: r,
            work_rect: info.rcWork,
            local_rect: RectI {
                left: r.left - ctx.origin_x,
                top: r.top - ctx.origin_y,
                right: r.right - ctx.origin_x,
                bottom: r.bottom - ctx.origin_y,
            },
            suppressed: false,
        });
    }
    1
}

#[inline]
fn covers_rect(window: &RECT, target: &RECT, tol: i32) -> bool {
    window.left <= target.left + tol
        && window.top <= target.top + tol
        && window.right >= target.right - tol
        && window.bottom >= target.bottom - tol
}

#[inline]
fn utf16_eq_ascii(wide: &[u16], ascii: &str) -> bool {
    let bytes = ascii.as_bytes();
    if wide.len() != bytes.len() {
        return false;
    }
    for (&w, &b) in wide.iter().zip(bytes.iter()) {
        if w != b as u16 {
            return false;
        }
    }
    true
}

const SHELL_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "Windows.UI.Core.CoreWindow",
    "ApplicationFrameInputSinkWindow",
    "ForegroundStaging",
    "EdgeUiInputTopWndClass",
    "MultitaskingViewFrame",
    "TaskListThumbnailWnd",
    "Shell_InputSwitchTopLevelWindow",
    "ImmersiveLauncher",
    "Windows.UI.Composition.DesktopWindowContentBridge",
    "XamlExplorerHostIslandWindow",
    "TopLevelWindowForOverflowXamlIsland",
];

unsafe fn is_shell_or_desktop_window(hwnd: HWND) -> bool {
    let mut class_buf = [0u16; 128];
    let len = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
    if len <= 0 {
        return false;
    }
    let slice = &class_buf[..len as usize];
    SHELL_CLASSES
        .iter()
        .any(|&name| utf16_eq_ascii(slice, name))
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam as *mut EnumCtx);

    if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
        return 1;
    }

    // Cheap local style checks BEFORE any cross-process DWM ALPC calls
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW) != 0
        || (ex_style & WS_EX_NOACTIVATE) != 0
        || (ex_style & WS_EX_TRANSPARENT) != 0
    {
        return 1;
    }

    // Raw window bounds check BEFORE DWM calls — filters out tiny/off-screen helper windows
    let mut win_rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let has_win_rect = GetWindowRect(hwnd, &mut win_rect) != 0;
    if has_win_rect {
        let rw = win_rect.right - win_rect.left;
        let rh = win_rect.bottom - win_rect.top;
        if rw < 140 || rh < 80 {
            return 1;
        }
        let local_l = win_rect.left - ctx.origin_x;
        let local_t = win_rect.top - ctx.origin_y;
        let local_r = win_rect.right - ctx.origin_x;
        let local_b = win_rect.bottom - ctx.origin_y;
        if local_r <= 0 || local_b <= 0 || local_l >= ctx.screen_w || local_t >= ctx.screen_h {
            return 1;
        }
    }

    // Skip completely invisible layered helper windows (alpha == 0)
    if (ex_style & WS_EX_LAYERED) != 0 {
        let mut alpha: u8 = 255;
        let mut flags: u32 = 0;
        if GetLayeredWindowAttributes(hwnd, ptr::null_mut(), &mut alpha, &mut flags) != 0
            && (flags & LWA_ALPHA) != 0
            && alpha == 0
        {
            return 1;
        }
    }

    // Skip shell/desktop/taskbar/system overlays (zero-allocation check)
    if is_shell_or_desktop_window(hwnd) {
        return 1;
    }

    // Only real candidate windows reach DWM ALPC queries
    let mut cloaked: u32 = 0;
    let hr = DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED as u32,
        (&mut cloaked as *mut u32) as *mut c_void,
        std::mem::size_of::<u32>() as u32,
    );
    if hr == 0 && cloaked != 0 {
        return 1;
    }

    // Visible DWM extended frame bounds (excludes invisible resize borders)
    let mut ext_rect = win_rect;
    let hr_bounds = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS as u32,
        (&mut ext_rect as *mut RECT) as *mut c_void,
        std::mem::size_of::<RECT>() as u32,
    );
    if hr_bounds != 0 && !has_win_rect {
        return 1;
    }

    let w = ext_rect.right - ext_rect.left;
    let h = ext_rect.bottom - ext_rect.top;
    if w < 140 || h < 80 {
        return 1;
    }

    // Convert to overlay coordinates
    let local = RectI {
        left: ext_rect.left - ctx.origin_x,
        top: ext_rect.top - ctx.origin_y,
        right: ext_rect.right - ctx.origin_x,
        bottom: ext_rect.bottom - ctx.origin_y,
    };

    // Completely off-screen
    if local.right <= 0
        || local.bottom <= 0
        || local.left >= ctx.screen_w
        || local.top >= ctx.screen_h
    {
        return 1;
    }

    // Detect maximized, fullscreen, or borderless-fullscreen windows on any monitor
    let is_zoomed = IsZoomed(hwnd) != 0;
    let win_hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut is_suppressing = false;

    for mon in &mut ctx.monitors {
        let zoomed_here = is_zoomed && mon.hmon == win_hmon;
        let covers_full = covers_rect(&ext_rect, &mon.screen_rect, 2)
            || (has_win_rect && covers_rect(&win_rect, &mon.screen_rect, 2));
        let covers_work = covers_rect(&ext_rect, &mon.work_rect, 2)
            || (has_win_rect && covers_rect(&win_rect, &mon.work_rect, 2));

        if zoomed_here || covers_full || covers_work {
            mon.suppressed = true;
            is_suppressing = true;
        }
    }

    if is_suppressing {
        return 1;
    }

    ctx.out.push(TrackedWindow {
        hwnd: hwnd as isize,
        rect: local,
    });

    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_scan_expires_without_a_request_backlog_and_can_recover() {
        let desktop = RectI {
            left: -1920,
            top: 0,
            right: 4480,
            bottom: 1440,
        };
        let start = Instant::now();
        let (requests, scans) = sync_channel(1);
        let (worker, results) = sync_channel(1);
        let mut tracker = WindowTracker {
            requests,
            results,
            pending: false,
            valid_after: start,
            latest: None,
        };
        let snapshot = || WindowSnapshot {
            visible_monitors: vec![desktop.relative_to(desktop)],
            ..Default::default()
        };
        assert!(tracker.poll(start, desktop).is_none());
        assert_eq!(scans.try_recv().unwrap(), (start, desktop));
        worker.send((start, snapshot())).unwrap();
        assert!(tracker.poll(start + REFRESH, desktop).is_some());
        let (blocked, _) = scans.try_recv().unwrap();
        assert!(tracker.poll(start + MAX_AGE, desktop).is_none());
        assert!(scans.try_recv().is_err());

        // A result from before a display change must never revive the old layout.
        let resumed = start + MAX_AGE;
        tracker.reset(resumed);
        worker.send((blocked, snapshot())).unwrap();
        assert!(tracker.poll(resumed, desktop).is_none());
        assert_eq!(scans.try_recv().unwrap(), (resumed, desktop));
        worker.send((resumed, snapshot())).unwrap();
        assert!(tracker.poll(resumed, desktop).is_some());
    }
}
