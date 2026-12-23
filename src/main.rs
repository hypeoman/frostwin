#![windows_subsystem = "windows"]

mod frost;
mod icon;
mod renderer;
mod rng;
mod settings;
mod snow;
mod tracker;
mod updater;

use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::{
    RegisterPowerSettingNotification, UnregisterPowerSettingNotification, POWERBROADCAST_SETTING,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, GetCursorPos, GetForegroundWindow, GetSystemMetrics,
    GetWindow, LoadIconW, MsgWaitForMultipleObjects, PeekMessageW, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetWindowPos, ShowWindow,
    TrackPopupMenu, TranslateMessage, DEVICE_NOTIFY_WINDOW_HANDLE, GW_HWNDPREV, HWND_TOPMOST,
    IDI_APPLICATION, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE, PM_REMOVE, QS_ALLINPUT,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER,
    SW_HIDE, SW_SHOWNA, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_APP, WM_COMMAND, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_NULL, WM_POWERBROADCAST, WM_QUIT, WM_RBUTTONUP,
    WM_WTSSESSION_CHANGE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE, WTS_CONSOLE_CONNECT,
    WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
    WTS_SESSION_UNLOCK,
};

use frost::FrostAtlas;
use renderer::OverlayRenderer;
use snow::SnowSystem;
use tracker::{
    collect_windows, is_shell_or_desktop_window, NotificationStateMonitor, WindowSnapshot,
};
use updater::Updater;

const WM_TRAY: u32 = WM_APP + 1;
const WM_DWMCOMPOSITIONCHANGED: u32 = 0x031E;
const ID_TRAY_SNOW: usize = 1001;
const ID_TRAY_FROST: usize = 1002;
const ID_TRAY_SHAKE: usize = 1003;
const ID_TRAY_EXIT: usize = 1004;
const ID_TRAY_AUTO_UPDATE: usize = 1005;
const ID_TRAY_UPDATE_ACTION: usize = 1006;

// GUID_CONSOLE_DISPLAY_STATE: {6fe69556-704a-47a0-8f24-c28d936fda47}
const GUID_CONSOLE_DISPLAY_STATE: GUID = GUID {
    data1: 0x6fe6_9556,
    data2: 0x704a,
    data3: 0x47a0,
    data4: [0x8f, 0x24, 0xc2, 0x8d, 0x93, 0x6f, 0xda, 0x47],
};

static SNOW_ENABLED: AtomicBool = AtomicBool::new(true);
static FROST_ENABLED: AtomicBool = AtomicBool::new(true);
static CLEAR_REQUESTED: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(true);
static SESSION_LOCKED: AtomicBool = AtomicBool::new(false);
static DISPLAY_OFF: AtomicBool = AtomicBool::new(false);
static SYSTEM_SUSPENDED: AtomicBool = AtomicBool::new(false);
static DISPLAY_CHANGED: AtomicBool = AtomicBool::new(false);
static TRAY_RECREATE_REQUESTED: AtomicBool = AtomicBool::new(false);
static MENU_OPEN: AtomicBool = AtomicBool::new(false);
static WM_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static UPDATER: OnceLock<Updater> = OnceLock::new();

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn calc_flake_count(vw: i32, vh: i32) -> usize {
    ((vw.max(1) as usize * vh.max(1) as usize) / 14_000).clamp(90, 280)
}

fn save_settings() {
    settings::Settings {
        snow: SNOW_ENABLED.load(Ordering::Relaxed),
        frost: FROST_ENABLED.load(Ordering::Relaxed),
        auto_update: UPDATER.get().map(|u| u.is_auto_enabled()).unwrap_or(true),
    }
    .save();
}

/// Sleeps up to `dur` while waking immediately if any Win32 message arrives,
/// so top-level system broadcasts (`WM_DISPLAYCHANGE`, `WM_POWERBROADCAST`, etc.)
/// are never stalled by the render loop.
unsafe fn wait_for_frame(dur: Duration) {
    let ms = dur.as_millis().min(u32::MAX as u128) as u32;
    if ms > 0 {
        MsgWaitForMultipleObjects(0, ptr::null(), 0, ms, QS_ALLINPUT);
    }
}

fn main() {
    unsafe {
        let cfg = settings::Settings::load();
        SNOW_ENABLED.store(cfg.snow, Ordering::Relaxed);
        FROST_ENABLED.store(cfg.frost, Ordering::Relaxed);

        // Per-Monitor V2 DPI awareness so window rects match physical pixels 1:1
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let mut vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let mut vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let mut vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let mut vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

        let hinstance = GetModuleHandleW(ptr::null());
        let class_name = to_wide("FrostWinOverlayClass");

        WM_TASKBAR_CREATED.store(
            RegisterWindowMessageW(to_wide("TaskbarCreated").as_ptr()),
            Ordering::Relaxed,
        );

        let custom_icon = icon::create_snowflake_icon();
        let tray_icon = if custom_icon.is_null() {
            LoadIconW(ptr::null_mut(), IDI_APPLICATION)
        } else {
            custom_icon
        };

        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: tray_icon,
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };

        if RegisterClassW(&wc) == 0 {
            if !custom_icon.is_null() {
                DestroyIcon(custom_icon);
            }
            return;
        }

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;

        let hwnd = CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            to_wide("FrostWin").as_ptr(),
            WS_POPUP | WS_VISIBLE,
            vx,
            vy,
            vw,
            vh,
            ptr::null_mut(),
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        );

        if hwnd.is_null() {
            if !custom_icon.is_null() {
                DestroyIcon(custom_icon);
            }
            return;
        }

        // Subscribe to session lock/unlock and monitor power state so we pause rendering
        // instead of hammering DWM while the desktop is locked, sleeping, or powered off.
        let wts_registered = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) != 0;
        let power_notify = RegisterPowerSettingNotification(
            hwnd as _,
            &GUID_CONSOLE_DISPLAY_STATE,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        );

        // Add system tray icon for easy toggle / exit
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = tray_icon;
        let tip = to_wide("FrostWin — Snow & Frost on Windows (Right-click)");
        for (i, &c) in tip.iter().take(nid.szTip.len() - 1).enumerate() {
            nid.szTip[i] = c;
        }
        Shell_NotifyIconW(NIM_ADD, &nid);

        let mut renderer = match OverlayRenderer::new(vw, vh) {
            Ok(r) => r,
            Err(_) => {
                if power_notify != 0 {
                    UnregisterPowerSettingNotification(power_notify);
                }
                if wts_registered {
                    WTSUnRegisterSessionNotification(hwnd);
                }
                Shell_NotifyIconW(NIM_DELETE, &nid);
                if !custom_icon.is_null() {
                    DestroyIcon(custom_icon);
                }
                DestroyWindow(hwnd);
                return;
            }
        };

        let frost_atlas = FrostAtlas::generate();
        let mut snow_sys = SnowSystem::new(vw, vh, calc_flake_count(vw, vh));
        let quns_monitor = NotificationStateMonitor::new();

        let _ = UPDATER.set(Updater::new(cfg.auto_update));

        let target_frame = Duration::from_millis(28); // ~35 FPS — smooth & very low CPU
        let idle_frame = Duration::from_millis(200);
        let mut last_tick = Instant::now();
        let mut frame_counter: u64 = 0;
        let mut overlay_hidden = false;
        let mut cached_snapshot = WindowSnapshot::default();
        let mut force_window_refresh = true;

        let mut msg: MSG = std::mem::zeroed();
        while RUNNING.load(Ordering::Relaxed) {
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    RUNNING.store(false, Ordering::Relaxed);
                    break;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if !RUNNING.load(Ordering::Relaxed) {
                break;
            }

            if TRAY_RECREATE_REQUESTED.swap(false, Ordering::Relaxed) {
                Shell_NotifyIconW(NIM_ADD, &nid);
            }

            if DISPLAY_CHANGED.swap(false, Ordering::Relaxed) {
                let new_vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let new_vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let new_vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
                let new_vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
                if new_vw > 1 && new_vh > 1 {
                    let size_changed = new_vw != vw || new_vh != vh;
                    let pos_changed = new_vx != vx || new_vy != vy;
                    vx = new_vx;
                    vy = new_vy;
                    if size_changed {
                        if let Ok(new_renderer) = OverlayRenderer::new(new_vw, new_vh) {
                            renderer = new_renderer;
                            vw = new_vw;
                            vh = new_vh;
                            snow_sys.resize(vw, vh, calc_flake_count(vw, vh));
                        }
                    }
                    if size_changed || pos_changed {
                        SetWindowPos(
                            hwnd,
                            ptr::null_mut(),
                            vx,
                            vy,
                            vw,
                            vh,
                            SWP_NOACTIVATE
                                | SWP_NOZORDER
                                | SWP_NOSENDCHANGING
                                | SWP_ASYNCWINDOWPOS,
                        );
                    }
                    force_window_refresh = true;
                }
            }

            let snow_on = SNOW_ENABLED.load(Ordering::Relaxed);
            let frost_on = FROST_ENABLED.load(Ordering::Relaxed);
            let paused = SESSION_LOCKED.load(Ordering::Relaxed)
                || DISPLAY_OFF.load(Ordering::Relaxed)
                || SYSTEM_SUSPENDED.load(Ordering::Relaxed)
                || (!snow_on && !frost_on)
                || vw <= 1
                || vh <= 1;

            quns_monitor.set_paused(paused);

            if paused {
                if !overlay_hidden {
                    ShowWindow(hwnd, SW_HIDE);
                    overlay_hidden = true;
                }
                last_tick = Instant::now();
                force_window_refresh = true;
                wait_for_frame(idle_frame);
                continue;
            }

            let now = Instant::now();
            let dt = now.duration_since(last_tick).as_secs_f32().min(0.1);
            last_tick = now;
            frame_counter += 1;

            if CLEAR_REQUESTED.swap(false, Ordering::Relaxed) {
                snow_sys.clear_snow();
            }

            // Refresh window Z-order every 2nd frame (~18 Hz) or immediately after state changes
            // to keep DWM ALPC load minimal while still tracking window drags smoothly.
            if force_window_refresh || overlay_hidden || frame_counter % 2 == 0 {
                cached_snapshot =
                    collect_windows(hwnd, vx, vy, vw, vh, quns_monitor.state());
                force_window_refresh = false;
            }

            if cached_snapshot.all_suppressed {
                if !overlay_hidden {
                    ShowWindow(hwnd, SW_HIDE);
                    overlay_hidden = true;
                }
                let elapsed = now.elapsed();
                if elapsed < idle_frame {
                    wait_for_frame(idle_frame - elapsed);
                }
                continue;
            }

            snow_sys.update(dt, &cached_snapshot.windows, snow_on);
            renderer.render(
                &cached_snapshot.windows,
                &cached_snapshot.suppressed_rects,
                &snow_sys,
                &frost_atlas,
                snow_on,
                frost_on,
            );
            let presented = renderer.present(hwnd, vx, vy);

            if !presented {
                // DWM may be restarting, in a GPU TDR, or on a secure desktop (UAC).
                // Back off instead of hammering UpdateLayeredWindow.
                wait_for_frame(idle_frame);
                continue;
            }

            if overlay_hidden {
                ShowWindow(hwnd, SW_SHOWNA);
                overlay_hidden = false;
            }

            // Periodically re-assert topmost ONLY if another non-shell window moved above us,
            // using async/non-blocking flags so we never stall or fight Explorer/Start menu.
            if frame_counter % 180 == 0
                && cached_snapshot.suppressed_rects.is_empty()
                && !MENU_OPEN.load(Ordering::Relaxed)
            {
                let prev_win = GetWindow(hwnd, GW_HWNDPREV);
                if !prev_win.is_null() {
                    let fg = GetForegroundWindow();
                    let fg_is_shell = !fg.is_null() && is_shell_or_desktop_window(fg);
                    if !fg_is_shell {
                        SetWindowPos(
                            hwnd,
                            HWND_TOPMOST,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE
                                | SWP_NOSIZE
                                | SWP_NOACTIVATE
                                | SWP_NOSENDCHANGING
                                | SWP_ASYNCWINDOWPOS,
                        );
                    }
                }
            }

            let elapsed = now.elapsed();
            if elapsed < target_frame {
                wait_for_frame(target_frame - elapsed);
            }
        }

        quns_monitor.stop();
        if let Some(u) = UPDATER.get() {
            u.stop();
        }
        if power_notify != 0 {
            UnregisterPowerSettingNotification(power_notify);
        }
        if wts_registered {
            WTSUnRegisterSessionNotification(hwnd);
        }
        Shell_NotifyIconW(NIM_DELETE, &nid);
        if !custom_icon.is_null() {
            DestroyIcon(custom_icon);
        }
        DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_msg = WM_TASKBAR_CREATED.load(Ordering::Relaxed);
    if taskbar_msg != 0 && msg == taskbar_msg {
        TRAY_RECREATE_REQUESTED.store(true, Ordering::Relaxed);
        return 0;
    }

    match msg {
        WM_ERASEBKGND => 1,
        WM_DISPLAYCHANGE | WM_DWMCOMPOSITIONCHANGED => {
            DISPLAY_CHANGED.store(true, Ordering::Relaxed);
            0
        }
        WM_WTSSESSION_CHANGE => {
            match wparam as u32 {
                WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => {
                    SESSION_LOCKED.store(true, Ordering::Relaxed);
                }
                WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => {
                    SESSION_LOCKED.store(false, Ordering::Relaxed);
                    DISPLAY_CHANGED.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
            0
        }
        WM_POWERBROADCAST => {
            match wparam as u32 {
                PBT_APMSUSPEND => {
                    SYSTEM_SUSPENDED.store(true, Ordering::Relaxed);
                }
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                    SYSTEM_SUSPENDED.store(false, Ordering::Relaxed);
                    DISPLAY_CHANGED.store(true, Ordering::Relaxed);
                }
                PBT_POWERSETTINGCHANGE => {
                    let setting = lparam as *const POWERBROADCAST_SETTING;
                    if !setting.is_null()
                        && guid_eq(&(*setting).PowerSetting, &GUID_CONSOLE_DISPLAY_STATE)
                        && (*setting).DataLength >= std::mem::size_of::<u32>() as u32
                    {
                        let state = ptr::read_unaligned((*setting).Data.as_ptr() as *const u32);
                        DISPLAY_OFF.store(state == 0, Ordering::Relaxed);
                        if state != 0 {
                            DISPLAY_CHANGED.store(true, Ordering::Relaxed);
                        }
                    }
                }
                _ => {}
            }
            1
        }
        WM_TRAY => {
            if lparam as u32 == WM_RBUTTONUP {
                show_tray_menu(hwnd);
            }
            0
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            match id {
                ID_TRAY_SNOW => {
                    let prev = SNOW_ENABLED.load(Ordering::Relaxed);
                    SNOW_ENABLED.store(!prev, Ordering::Relaxed);
                    save_settings();
                }
                ID_TRAY_FROST => {
                    let prev = FROST_ENABLED.load(Ordering::Relaxed);
                    FROST_ENABLED.store(!prev, Ordering::Relaxed);
                    save_settings();
                }
                ID_TRAY_SHAKE => {
                    CLEAR_REQUESTED.store(true, Ordering::Relaxed);
                }
                ID_TRAY_AUTO_UPDATE => {
                    if let Some(u) = UPDATER.get() {
                        u.toggle_auto();
                        save_settings();
                    }
                }
                ID_TRAY_UPDATE_ACTION => {
                    if let Some(u) = UPDATER.get() {
                        if let Some(info) = u.available_update() {
                            u.start_update(info);
                        } else if !u.is_checking() {
                            u.request_manual_check();
                        }
                    }
                }
                ID_TRAY_EXIT => {
                    RUNNING.store(false, Ordering::Relaxed);
                    PostQuitMessage(0);
                }
                _ => {}
            }
            0
        }
        WM_DESTROY => {
            RUNNING.store(false, Ordering::Relaxed);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_tray_menu(hwnd: HWND) {
    if MENU_OPEN.swap(true, Ordering::Relaxed) {
        return;
    }

    let menu = CreatePopupMenu();
    if menu.is_null() {
        MENU_OPEN.store(false, Ordering::Relaxed);
        return;
    }

    let snow_flag = if SNOW_ENABLED.load(Ordering::Relaxed) {
        MF_CHECKED
    } else {
        MF_UNCHECKED
    };
    let frost_flag = if FROST_ENABLED.load(Ordering::Relaxed) {
        MF_CHECKED
    } else {
        MF_UNCHECKED
    };

    AppendMenuW(menu, MF_STRING | snow_flag, ID_TRAY_SNOW, to_wide("Snow (Снег)").as_ptr());
    AppendMenuW(menu, MF_STRING | frost_flag, ID_TRAY_FROST, to_wide("Frost (Иней)").as_ptr());
    AppendMenuW(menu, MF_STRING, ID_TRAY_SHAKE, to_wide("Shake (Стряхнуть снег)").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    if let Some(u) = UPDATER.get() {
        let auto_flag = if u.is_auto_enabled() {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        AppendMenuW(
            menu,
            MF_STRING | auto_flag,
            ID_TRAY_AUTO_UPDATE,
            to_wide("Auto-update (Автообновление)").as_ptr(),
        );

        let action_label = if let Some(info) = u.available_update() {
            format!("Update to v{} (Обновить)", info.version)
        } else if u.is_checking() {
            "Checking updates... (Проверка...)".to_string()
        } else {
            format!("Check updates (v{})", updater::CURRENT_VERSION)
        };
        AppendMenuW(
            menu,
            MF_STRING,
            ID_TRAY_UPDATE_ACTION,
            to_wide(&action_label).as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    }

    AppendMenuW(menu, MF_STRING, ID_TRAY_EXIT, to_wide("Exit (Выход)").as_ptr());

    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd, ptr::null());
    // Per MSDN KB135788, post WM_NULL so the next menu dismissal works reliably
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
    MENU_OPEN.store(false, Ordering::Relaxed);
}
