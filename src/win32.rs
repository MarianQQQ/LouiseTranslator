use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::time::Duration;
use arboard::Clipboard;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, GetMonitorInfoW, MonitorFromPoint, SetWindowRgn, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_C,
    VK_CONTROL, VK_MENU, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, EnumWindows, GetCursorPos, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    RegisterClassW, SetForegroundWindow, SetWindowLongPtrW, SetWindowLongW, SetWindowPos,
    ShowWindow, GWLP_HWNDPARENT, GWL_EXSTYLE, GWL_STYLE, HWND_NOTOPMOST, HWND_TOPMOST,
    SM_CXSCREEN, SM_CYSCREEN, SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, WINDOW_EX_STYLE, WNDCLASSW, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW, WS_POPUP, WS_SYSMENU,
};

const AUTOSTART_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const AUTOSTART_VALUE_NAME: &str = "Louise Translator";
const DIAG_LOG_MAX_BYTES: u64 = 256 * 1024;

pub static MAIN_THREAD_ID: AtomicU32 = AtomicU32::new(0);
pub static CACHED_HWND: AtomicIsize = AtomicIsize::new(0);
pub static POPUP_MODE: AtomicBool = AtomicBool::new(false);
pub static ALWAYS_ON_TOP: AtomicBool = AtomicBool::new(false);
pub static HIDDEN_OWNER_HWND: AtomicIsize = AtomicIsize::new(0);
pub static WINDOW_SHOWN: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn owner_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

pub fn get_or_create_hidden_owner() -> HWND {
    let raw = HIDDEN_OWNER_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        return HWND(raw as *mut core::ffi::c_void);
    }
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class_name: Vec<u16> = "Louise.HiddenOwner\0".encode_utf16().collect();
        let win_name: Vec<u16> = "LouiseOwner\0".encode_utf16().collect();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(owner_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        if let Ok(owner) = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(win_name.as_ptr()),
            WS_POPUP,
            0, 0, 0, 0,
            None,
            None,
            Some(hinst.into()),
            None,
        ) {
            HIDDEN_OWNER_HWND.store(owner.0 as isize, Ordering::Relaxed);
            log_diag(&format!("Created hidden owner window: {:?}", owner));
            return owner;
        }
    }
    HWND(core::ptr::null_mut())
}

unsafe extern "system" fn enum_windows_callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
    if pid == unsafe { GetCurrentProcessId() } {
        let raw_owner = HIDDEN_OWNER_HWND.load(Ordering::Relaxed);
        if raw_owner != 0 && hwnd.0 as isize == raw_owner {
            return BOOL(1);
        }
        let target = lparam.0 as *mut HWND;
        unsafe { *target = hwnd; }
        return BOOL(0);
    }
    BOOL(1)
}

pub fn get_app_hwnd() -> HWND {
    let raw = CACHED_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        return HWND(raw as *mut core::ffi::c_void);
    }
    let mut found = HWND(core::ptr::null_mut());
    unsafe {
        let _ = EnumWindows(
            Some(enum_windows_callback),
            LPARAM(&mut found as *mut HWND as isize),
        );
    }
    if !found.0.is_null() {
        CACHED_HWND.store(found.0 as isize, Ordering::Relaxed);
        log_diag(&format!("get_app_hwnd: Found HWND by PID/Title: {:?}", found));
        return found;
    }
    HWND(core::ptr::null_mut())
}

pub fn log_diag(msg: &str) {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    crate::config::AppConfig::append_bounded_log(
        "diag.log",
        &format!("[{}] {}", ts, msg),
        DIAG_LOG_MAX_BYTES,
    );
}

pub fn cache_hwnd_from_window(w: &slint::Window) -> HWND {
    if let Ok(handle) = w.window_handle().window_handle() {
        if let RawWindowHandle::Win32(win32) = handle.as_raw() {
            let hwnd = HWND(win32.hwnd.get() as *mut core::ffi::c_void);
            CACHED_HWND.store(win32.hwnd.get() as isize, Ordering::Relaxed);
            log_diag(&format!("cache_hwnd_from_window SUCCESS: hwnd={:?}", hwnd));
            return hwnd;
        }
    }
    get_app_hwnd()
}

pub unsafe fn set_ex(hwnd: HWND, add: u32, remove: u32) {
    unsafe {
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let new = (cur & !remove) | add;
        let res = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new as isize);
        let after = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        log_diag(&format!("set_ex: cur=0x{:X}, target=0x{:X}, res=0x{:X}, after=0x{:X}", cur, new, res, after));
    }
}

pub fn update_taskbar_presence(hwnd: HWND, popup_mode: bool) {
    log_diag(&format!("update_taskbar_presence: hwnd={:?}, popup_mode={}", hwnd, popup_mode));
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        if popup_mode {
            let owner = get_or_create_hidden_owner();
            if !owner.0.is_null() {
                let _ = SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner.0 as isize);
            }
            set_ex(hwnd, WS_EX_TOOLWINDOW.0, WS_EX_APPWINDOW.0);
            match CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER) {
                Ok(taskbar) => {
                    let hr_init = taskbar.HrInit();
                    let hr_del = taskbar.DeleteTab(hwnd);
                    log_diag(&format!("TaskbarList: HrInit={:?}, DeleteTab={:?}", hr_init, hr_del));
                }
                Err(err) => {
                    log_diag(&format!("TaskbarList: CoCreateInstance FAILED: {:?}", err));
                }
            }
        } else {
            let _ = SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, 0);
            set_ex(hwnd, WS_EX_APPWINDOW.0, WS_EX_TOOLWINDOW.0);
            if let Ok(taskbar) = CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER) {
                let _ = taskbar.HrInit();
                let _ = taskbar.AddTab(hwnd);
            }
        }
        let swp_res = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        log_diag(&format!("SetWindowPos SWP_FRAMECHANGED: {:?}", swp_res));
    }
}

/// Rounds the borderless HWND natively via DWM on Windows 11 (anti-aliased 8 DIP corners + shadow),
/// eliminating opaque black corner triangles; falls back to `SetWindowRgn` on Windows 10.
pub fn apply_rounded_corners(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let pref: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let dwm_res = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        if dwm_res.is_ok() {
            // Suppress DWM's extra grey outline so only Slint's crisp #282828 border is visible.
            let border_color: u32 = DWMWA_COLOR_NONE;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border_color as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            log_diag("apply_rounded_corners: DWM DWMWCP_ROUND applied");
        } else {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() {
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, 16, 16);
                let _ = SetWindowRgn(hwnd, Some(rgn), true);
                log_diag("apply_rounded_corners: Windows 10 SetWindowRgn fallback applied");
            }
        }
    }
}

pub fn apply_window_styles(popup_mode: bool, always_on_top: bool) {
    POPUP_MODE.store(popup_mode, Ordering::Relaxed);
    ALWAYS_ON_TOP.store(always_on_top, Ordering::Relaxed);
    let hwnd = get_app_hwnd();
    if !hwnd.0.is_null() {
        unsafe {
            let mut style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            style |= WS_SYSMENU.0;
            SetWindowLongW(hwnd, GWL_STYLE, style as i32);

            update_taskbar_presence(hwnd, popup_mode);
            apply_rounded_corners(hwnd);

            let topmost = if always_on_top {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            let _ = SetWindowPos(
                hwnd,
                Some(topmost),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

pub fn is_window_shown() -> bool {
    let raw = CACHED_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        let hwnd = HWND(raw as *mut core::ffi::c_void);
        if unsafe { IsWindowVisible(hwnd).as_bool() } {
            return true;
        }
    }
    WINDOW_SHOWN.load(Ordering::Relaxed)
}

/// Computes the physical top-left `(x, y)` so the cursor lands inside the Source editor box,
/// clamped to the active monitor's work area and scaled by the window's DPI factor.
pub fn compute_cursor_window_pos(w: &slint::Window) -> Option<(i32, i32)> {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt).is_err() {
            return None;
        }
        let scale = w.scale_factor().max(1.0);
        let win_w = (500.0 * scale).round() as i32;
        let win_h = (540.0 * scale).round() as i32;
        let input_center_x = (250.0 * scale).round() as i32;
        let input_center_y = (200.0 * scale).round() as i32;

        let mut x = pt.x - input_center_x;
        let mut y = pt.y - input_center_y;

        let hmonitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            rcMonitor: Default::default(),
            rcWork: Default::default(),
            dwFlags: 0,
        };

        if GetMonitorInfoW(hmonitor, &mut mi).as_bool() {
            let margin = (10.0 * scale).round() as i32;
            let min_x = mi.rcWork.left + margin;
            let max_x = (mi.rcWork.right - win_w - margin).max(min_x);
            let min_y = mi.rcWork.top + margin;
            let max_y = (mi.rcWork.bottom - win_h - margin).max(min_y);

            x = x.clamp(min_x, max_x);
            y = y.clamp(min_y, max_y);
        } else {
            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let screen_h = GetSystemMetrics(SM_CYSCREEN);
            x = x.clamp(10, (screen_w - win_w - 10).max(10));
            y = y.clamp(10, (screen_h - win_h - 10).max(10));
        }

        Some((x, y))
    }
}

/// Atomically positions the window (synchronously on the Win32 HWND while still hidden)
/// before calling `w.show()`, preventing the 1-frame flash/teleport at the previous coordinates.
pub fn show_app_window_at(w: &slint::Window, target: Option<(i32, i32)>) {
    let pos = target.or_else(|| compute_cursor_window_pos(w));
    let on_top = ALWAYS_ON_TOP.load(Ordering::Relaxed);
    let topmost = if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST };

    if let Some((x, y)) = pos {
        w.set_position(slint::PhysicalPosition::new(x, y));
    }

    let raw_hwnd = CACHED_HWND.load(Ordering::Relaxed);
    if raw_hwnd != 0 {
        let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
        apply_rounded_corners(hwnd);
        unsafe {
            let (px, py, flags) = if let Some((x, y)) = pos {
                (x, y, SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED)
            } else {
                (0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED)
            };
            let _ = SetWindowPos(hwnd, Some(topmost), px, py, 0, 0, flags);
        }
    }

    WINDOW_SHOWN.store(true, Ordering::Relaxed);
    let _ = w.show();
    let hwnd = cache_hwnd_from_window(w);

    if !hwnd.0.is_null() {
        if raw_hwnd == 0 {
            apply_rounded_corners(hwnd);
        }
        unsafe {
            let (px, py, flags) = if raw_hwnd == 0 {
                if let Some((x, y)) = pos {
                    (x, y, SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED)
                } else {
                    (0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED)
                }
            } else {
                (0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)
            };
            let _ = SetWindowPos(hwnd, Some(topmost), px, py, 0, 0, flags);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

pub fn show_app_window_at_cursor(w: &slint::Window) {
    show_app_window_at(w, None);
}

pub fn hide_app_window(w: &slint::Window) {
    WINDOW_SHOWN.store(false, Ordering::Relaxed);
    let hwnd = cache_hwnd_from_window(w);
    if !hwnd.0.is_null() {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    let _ = w.hide();
}

/// Immediately moves the translator window off-screen (-32000, -32000) and hides it,
/// completely bypassing Windows DWM's ~200ms fade-out animation so screen capture never sees a ghost window.
/// Returns the previous physical `(x, y)` position so it can be restored if snipping is cancelled.
pub fn hide_app_window_for_snip(w: &slint::Window) -> (i32, i32) {
    let pos = w.position();
    let prev_pos = (pos.x, pos.y);
    WINDOW_SHOWN.store(false, Ordering::Relaxed);
    let hwnd = cache_hwnd_from_window(w);
    if !hwnd.0.is_null() {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                -32000,
                -32000,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_HIDEWINDOW,
            );
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    let _ = w.hide();
    prev_pos
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Adds or removes the application from Windows Startup (`HKCU\...\Run`) via native Win32 Registry API.
pub fn set_autostart(enable: bool) -> bool {
    let subkey = to_wide_null(AUTOSTART_SUBKEY);
    let value_name = to_wide_null(AUTOSTART_VALUE_NAME);
    let mut hkey = HKEY::default();

    unsafe {
        if enable {
            let exe_path = match std::env::current_exe() {
                Ok(p) => p.to_string_lossy().to_string(),
                Err(_) => return false,
            };
            let val = format!("\"{}\" --autostart", exe_path);
            let wide_val = to_wide_null(&val);
            let bytes = std::slice::from_raw_parts(
                wide_val.as_ptr() as *const u8,
                wide_val.len() * std::mem::size_of::<u16>(),
            );

            let open_res = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            );
            if open_res.is_err() {
                return false;
            }
            let set_res = RegSetValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                Some(0),
                REG_SZ,
                Some(bytes),
            );
            let _ = RegCloseKey(hkey);
            set_res.is_ok()
        } else {
            let open_res = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                Some(0),
                KEY_SET_VALUE,
                &mut hkey,
            );
            if open_res.is_err() {
                return true;
            }
            let del_res = RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr()));
            let _ = RegCloseKey(hkey);
            del_res.is_ok()
        }
    }
}

/// Checks if autostart is enabled in the registry via native Win32 Registry API.
pub fn is_autostart_enabled() -> bool {
    let subkey = to_wide_null(AUTOSTART_SUBKEY);
    let value_name = to_wide_null(AUTOSTART_VALUE_NAME);
    let mut hkey = HKEY::default();

    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let query_res = RegQueryValueExW(
            hkey,
            PCWSTR(value_name.as_ptr()),
            None,
            None,
            None,
            None,
        );
        let _ = RegCloseKey(hkey);
        query_res.is_ok()
    }
}

/// Sends a neutral Ctrl tap to prevent Chromium/Electron browsers from focusing the Alt menu bar.
pub fn send_cancel_alt_menu() {
    let cancel_menu = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(&cancel_menu, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Focuses the previous window and simulates Ctrl+V on a background thread so Slint UI never stalls.
pub fn paste_to_window_async(raw_hwnd: isize) {
    std::thread::spawn(move || unsafe {
        let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
        let _ = SetForegroundWindow(hwnd);
        std::thread::sleep(Duration::from_millis(50));
        simulate_ctrl_key(VK_V);
    });
}

// Safe key press emulation via Win32 SendInput
pub unsafe fn simulate_ctrl_key(key: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) {
    // 1. Release Alt
    let release_alt = [INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_MENU,
                wScan: 0,
                dwFlags: KEYEVENTF_KEYUP,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }];
    let _ = unsafe { SendInput(&release_alt, std::mem::size_of::<INPUT>() as i32) };
    std::thread::sleep(Duration::from_millis(25));

    // 2. Ctrl + Key Down
    let inputs_down = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: key,
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    let _ = unsafe { SendInput(&inputs_down, std::mem::size_of::<INPUT>() as i32) };

    std::thread::sleep(Duration::from_millis(30));

    // 3. Key + Ctrl Up
    let inputs_up = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: key,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    let _ = unsafe { SendInput(&inputs_up, std::mem::size_of::<INPUT>() as i32) };
}

// Captures selected text via system clipboard
pub fn capture_selected_text() -> String {
    unsafe {
        // Prevent triggering the Alt menu bar in Chrome/browsers
        send_cancel_alt_menu();
        std::thread::sleep(Duration::from_millis(35));

        let mut clip = match Clipboard::new() {
            Ok(c) => c,
            Err(_) => return String::new(),
        };

        let backup = clip.get_text().unwrap_or_default();
        let seq_before = GetClipboardSequenceNumber();

        // Emulate Ctrl+C
        simulate_ctrl_key(VK_C);

        // Wait for clipboard update (Ctrl+C to take effect in active window)
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(15));
            let seq_after = GetClipboardSequenceNumber();
            if seq_after != seq_before {
                // Clipboard sequence number changed: an actual copy occurred!
                if let Ok(new_text) = clip.get_text() {
                    if !new_text.trim().is_empty() {
                        return new_text;
                    }
                }
            } else if let Ok(new_text) = clip.get_text() {
                // Fallback check if text content changed
                if new_text != backup && !new_text.trim().is_empty() {
                    return new_text;
                }
            }
        }

        // No new text was selected or copied -> return empty string (never fallback to stale clipboard!)
        String::new()
    }
}
