#![windows_subsystem = "windows"]

mod frost;
mod icon;
mod renderer;
mod rng;
mod settings;
mod snow;
mod tracker;
mod updater;
mod watchdog;

use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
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
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND,
    NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DisableProcessWindowsGhosting, DispatchMessageW, GetCursorPos, GetSystemMetrics,
    KillTimer, LoadIconW, MsgWaitForMultipleObjectsEx, PeekMessageW, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetTimer, TrackPopupMenu,
    TranslateMessage, DEVICE_NOTIFY_WINDOW_HANDLE, IDI_APPLICATION, MF_CHECKED, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, MWMO_INPUTAVAILABLE, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE, PM_REMOVE, QS_ALLINPUT,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_ERASEBKGND,
    WM_NULL, WM_POWERBROADCAST, WM_QUIT, WM_RBUTTONUP, WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_POPUP, WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT,
    WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};

use frost::FrostAtlas;
use renderer::Surface;
use snow::SnowSystem;
use tracker::{RectI, WindowTracker};
use updater::Updater;

const MENU_TIMER: usize = 1;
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
static UPDATER: OnceLock<Mutex<Updater>> = OnceLock::new();

fn updater() -> MutexGuard<'static, Updater> {
    UPDATER.get().unwrap().lock().unwrap()
}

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
        auto_update: updater().auto_enabled,
    }
    .save();
}

fn desktop_rect() -> RectI {
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RectI {
            left,
            top,
            right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

fn frame_interval(monitors: &[RectI]) -> Duration {
    // Limit full-bitmap traffic on high-resolution and multi-monitor desktops.
    let pixels: u64 = monitors
        .iter()
        .map(|m| m.width() as u64 * m.height() as u64)
        .sum();
    Duration::from_millis(pixels.div_ceil(160_000).clamp(28, 100))
}

unsafe fn wait_for_frame(dur: Duration) {
    let ms = dur.as_millis().clamp(1, 200) as u32;
    MsgWaitForMultipleObjectsEx(0, ptr::null(), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
}

fn main() {
    unsafe {
        let cfg = settings::Settings::load();
        SNOW_ENABLED.store(cfg.snow, Ordering::Relaxed);
        FROST_ENABLED.store(cfg.frost, Ordering::Relaxed);
        let _ = UPDATER.set(Mutex::new(Updater::new(cfg.auto_update)));

        // Per-Monitor V2 DPI awareness so window rects match physical pixels 1:1
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        // A system ghost of a desktop-sized window can obscure the applications
        // underneath. Our own watchdog handles a stalled message pump instead.
        DisableProcessWindowsGhosting();
        if !Surface::register_class() {
            return;
        }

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

        // A permanently hidden controller owns the tray and receives broadcasts
        // even when there are no active monitor surfaces.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            to_wide("FrostWin").as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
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
        watchdog::start();
        watchdog::pulse(watchdog::TRAY);
        Shell_NotifyIconW(NIM_ADD, &nid);

        let frost_atlas = FrostAtlas::generate();
        let mut desktop = desktop_rect();
        let mut snow_sys = SnowSystem::new(
            desktop.width(),
            desktop.height(),
            calc_flake_count(desktop.width(), desktop.height()),
        );
        let mut tracker = WindowTracker::new();
        let mut surfaces = Vec::new();
        let mut last_tick = Instant::now();
        let mut next_frame = last_tick;
        let mut next_update_poll = last_tick;
        let idle_frame = Duration::from_millis(200);
        let mut msg: MSG = std::mem::zeroed();

        while RUNNING.load(Ordering::Relaxed) {
            watchdog::pulse(watchdog::MESSAGES);
            // Bound each batch so a busy queue cannot starve the frame deadline.
            for _ in 0..128 {
                if PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) == 0 {
                    break;
                }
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
                surfaces.clear();
                watchdog::pulse(watchdog::TRAY);
                Shell_NotifyIconW(NIM_ADD, &nid);
            }

            let now = Instant::now();
            if now >= next_update_poll {
                next_update_poll = now + Duration::from_millis(500);
                let action = updater().poll();
                match action {
                    updater::Action::Restart => break,
                    updater::Action::Current | updater::Action::Failed => {
                        notify_update(hwnd, action == updater::Action::Failed);
                    }
                    updater::Action::None => {}
                }
            }
            let snow_on = SNOW_ENABLED.load(Ordering::Relaxed);
            let frost_on = FROST_ENABLED.load(Ordering::Relaxed);
            if SESSION_LOCKED.load(Ordering::Relaxed)
                || DISPLAY_OFF.load(Ordering::Relaxed)
                || SYSTEM_SUSPENDED.load(Ordering::Relaxed)
                || (!snow_on && !frost_on)
            {
                surfaces.clear();
                tracker.reset(now);
                last_tick = now;
                wait_for_frame(idle_frame);
                continue;
            }

            if DISPLAY_CHANGED.swap(false, Ordering::Relaxed) {
                surfaces.clear();
                tracker.reset(now);
                desktop = desktop_rect();
                let (w, h) = (desktop.width(), desktop.height());
                if (w, h) != (snow_sys.width, snow_sys.height) {
                    snow_sys.resize(w, h, calc_flake_count(w, h));
                }
                // Give mode changes and DWM restarts time to settle.
                next_frame = next_frame.max(now + idle_frame);
            }

            // Receiving a message must not bypass frame pacing or a failed
            // presentation's retry deadline.
            if now < next_frame {
                wait_for_frame(next_frame - now);
                continue;
            }
            if desktop.width() <= 1 || desktop.height() <= 1 {
                DISPLAY_CHANGED.store(true, Ordering::Relaxed);
                continue;
            }

            watchdog::pulse(watchdog::FRAME);
            let Some(snapshot) = tracker.poll(now, desktop) else {
                surfaces.clear();
                next_frame = now + Duration::from_millis(32);
                continue;
            };
            if snapshot.visible_monitors.is_empty() {
                surfaces.clear();
                next_frame = now + Duration::from_millis(100);
                continue;
            }

            if CLEAR_REQUESTED.swap(false, Ordering::Relaxed) {
                snow_sys.clear_snow();
            }
            let dt = now.duration_since(last_tick).as_secs_f32().min(0.1);
            last_tick = now;
            snow_sys.update(dt, &snapshot.windows, snow_on);
            let result = Surface::draw_all(
                &mut surfaces,
                desktop,
                snapshot,
                &snow_sys,
                &frost_atlas,
                snow_on,
                frost_on,
            );
            let finished = Instant::now();
            if result.is_err() || finished.duration_since(now) >= idle_frame {
                // Drop stale pixels and GDI resources on failure or severe stalls.
                surfaces.clear();
                tracker.reset(finished);
                next_frame = finished + Duration::from_secs(1);
            } else {
                next_frame = (now + frame_interval(&snapshot.visible_monitors))
                    .max(finished + Duration::from_millis(5));
            }
        }

        drop(surfaces);
        drop(tracker);
        if power_notify != 0 {
            UnregisterPowerSettingNotification(power_notify);
        }
        if wts_registered {
            WTSUnRegisterSessionNotification(hwnd);
        }
        watchdog::pulse(watchdog::TRAY);
        Shell_NotifyIconW(NIM_DELETE, &nid);
        DestroyWindow(hwnd);
        if !custom_icon.is_null() {
            DestroyIcon(custom_icon);
        }
    }
}

unsafe fn notify_update(hwnd: HWND, failed: bool) {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_NOSOUND | if failed { NIIF_WARNING } else { NIIF_INFO };
    let message = if failed {
        "Update failed. Try again from the tray menu.\nНе удалось обновить FrostWin. Повторите попытку через меню в трее."
    } else {
        "FrostWin is up to date.\nУстановлена последняя версия FrostWin."
    };
    let title = to_wide("FrostWin");
    let info = to_wide(message);
    nid.szInfoTitle[..title.len()].copy_from_slice(&title);
    nid.szInfo[..info.len()].copy_from_slice(&info);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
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
                    updater().toggle_auto();
                    save_settings();
                }
                ID_TRAY_UPDATE_ACTION => {
                    updater().start(true);
                }
                ID_TRAY_EXIT => {
                    RUNNING.store(false, Ordering::Relaxed);
                    PostQuitMessage(0);
                }
                _ => {}
            }
            0
        }
        WM_TIMER if wparam == MENU_TIMER => {
            watchdog::pulse(watchdog::TRAY);
            0
        }
        WM_CLOSE | WM_DESTROY => {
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

    AppendMenuW(
        menu,
        MF_STRING | snow_flag,
        ID_TRAY_SNOW,
        to_wide("Snow (Снег)").as_ptr(),
    );
    AppendMenuW(
        menu,
        MF_STRING | frost_flag,
        ID_TRAY_FROST,
        to_wide("Frost (Иней)").as_ptr(),
    );
    AppendMenuW(
        menu,
        MF_STRING,
        ID_TRAY_SHAKE,
        to_wide("Shake (Стряхнуть снег)").as_ptr(),
    );
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    let (auto_enabled, (action_label, busy)) = {
        let u = updater();
        (u.auto_enabled, u.menu_item())
    };
    AppendMenuW(
        menu,
        MF_STRING
            | if auto_enabled {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            },
        ID_TRAY_AUTO_UPDATE,
        to_wide("Auto-update (Автообновление)").as_ptr(),
    );
    AppendMenuW(
        menu,
        MF_STRING | if busy { MF_GRAYED } else { 0 },
        ID_TRAY_UPDATE_ACTION,
        to_wide(&action_label).as_ptr(),
    );
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    AppendMenuW(
        menu,
        MF_STRING,
        ID_TRAY_EXIT,
        to_wide("Exit (Выход)").as_ptr(),
    );

    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    // TrackPopupMenu runs a nested message loop while the user is deciding.
    if SetTimer(hwnd, MENU_TIMER, 500, None) != 0 {
        TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            ptr::null(),
        );
        KillTimer(hwnd, MENU_TIMER);
    }
    // Per MSDN KB135788, post WM_NULL so the next menu dismissal works reliably
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
    MENU_OPEN.store(false, Ordering::Relaxed);
}
