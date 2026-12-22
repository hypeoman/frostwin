use std::ffi::c_void;
use std::ptr;
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetLayeredWindowAttributes, GetWindowLongW,
    GetWindowRect, IsIconic, IsWindowVisible, IsZoomed, GWL_EXSTYLE, LWA_ALPHA, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

#[derive(Clone, Copy, Debug)]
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

pub struct WindowSnapshot {
    pub windows: Vec<TrackedWindow>,
    /// Monitor rectangles (in overlay-local coordinates) where snow & frost must be hidden.
    pub suppressed_rects: Vec<RectI>,
    /// True when every display monitor is suppressed.
    pub all_suppressed: bool,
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
    self_hwnd: HWND,
    origin_x: i32,
    origin_y: i32,
    screen_w: i32,
    screen_h: i32,
    monitors: Vec<MonitorEntry>,
    out: Vec<TrackedWindow>,
}

/// Enumerates visible top-level desktop windows in Z-order (front-to-back) and detects
/// monitors occupied by fullscreen, borderless-fullscreen, or maximized applications/games.
pub fn collect_windows(
    self_hwnd: HWND,
    origin_x: i32,
    origin_y: i32,
    screen_w: i32,
    screen_h: i32,
) -> WindowSnapshot {
    let mut mon_ctx = MonitorEnumCtx {
        origin_x,
        origin_y,
        monitors: Vec::with_capacity(4),
    };

    unsafe {
        EnumDisplayMonitors(
            ptr::null_mut(),
            ptr::null(),
            Some(monitor_enum_proc),
            (&mut mon_ctx as *mut MonitorEnumCtx) as LPARAM,
        );
    }

    let mut ctx = EnumCtx {
        self_hwnd,
        origin_x,
        origin_y,
        screen_w,
        screen_h,
        monitors: mon_ctx.monitors,
        out: Vec::with_capacity(24),
    };

    unsafe {
        EnumWindows(Some(enum_proc), (&mut ctx as *mut EnumCtx) as LPARAM);

        // Also check Windows shell notification state to reliably catch exclusive
        // Direct3D/Vulkan fullscreen games and presentation mode.
        // Note: QUNS_BUSY is intentionally ignored because it fires even for normal
        // foreground windows on another monitor when any fullscreen/busy app exists.
        let mut quns = 0i32;
        if SHQueryUserNotificationState(&mut quns) == 0 {
            let is_d3d_or_pres =
                quns == QUNS_RUNNING_D3D_FULL_SCREEN || quns == QUNS_PRESENTATION_MODE;
            if is_d3d_or_pres {
                let fg = GetForegroundWindow();
                let mut matched = false;
                if !fg.is_null() && fg != self_hwnd && !is_shell_or_desktop_window(fg) {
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
    }

    let suppressed_rects: Vec<RectI> = ctx
        .monitors
        .iter()
        .filter(|m| m.suppressed)
        .map(|m| m.local_rect)
        .collect();

    let all_suppressed =
        !ctx.monitors.is_empty() && ctx.monitors.iter().all(|m| m.suppressed);

    let windows = if all_suppressed {
        Vec::new()
    } else if suppressed_rects.is_empty() {
        ctx.out
    } else {
        ctx.out
            .into_iter()
            .filter(|w| !suppressed_rects.iter().any(|s| w.rect.is_contained_in(s)))
            .collect()
    };

    WindowSnapshot {
        windows,
        suppressed_rects,
        all_suppressed,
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

unsafe fn is_shell_or_desktop_window(hwnd: HWND) -> bool {
    let mut class_buf = [0u16; 128];
    let len = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
    if len <= 0 {
        return false;
    }
    let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
    matches!(
        class_name.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "Windows.UI.Core.CoreWindow"
            | "ApplicationFrameInputSinkWindow"
            | "ForegroundStaging"
            | "EdgeUiInputTopWndClass"
            | "MultitaskingViewFrame"
            | "TaskListThumbnailWnd"
            | "Shell_InputSwitchTopLevelWindow"
            | "ImmersiveLauncher"
            | "Windows.UI.Composition.DesktopWindowContentBridge"
    )
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam as *mut EnumCtx);

    if hwnd == ctx.self_hwnd {
        return 1;
    }

    if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
        return 1;
    }

    // Skip cloaked UWP / virtual desktop windows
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

    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW) != 0
        || (ex_style & WS_EX_NOACTIVATE) != 0
        || (ex_style & WS_EX_TRANSPARENT) != 0
    {
        return 1;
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

    // Skip shell/desktop/taskbar/system overlays
    if is_shell_or_desktop_window(hwnd) {
        return 1;
    }

    // Raw window bounds (used together with DWM bounds to detect fullscreen/borderless)
    let mut win_rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let has_win_rect = GetWindowRect(hwnd, &mut win_rect) != 0;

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
