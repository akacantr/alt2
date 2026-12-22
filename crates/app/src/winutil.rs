use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, FindWindowW, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsIconic, SetForegroundWindow, SetWindowLongPtrW, ShowWindow,
    SystemParametersInfoW, GWL_EXSTYLE, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SW_RESTORE,
    SW_SHOWNORMAL, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn work_area() -> (i32, i32, i32, i32) {
    let mut r = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let ok =
        unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut r as *mut RECT as *mut c_void, 0) };
    if ok == 0 {
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        return (0, 0, w, h);
    }
    (r.left, r.top, r.right, r.bottom)
}

pub fn force_foreground(title: &str) -> bool {
    let title = wide(title);
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if hwnd.is_null() {
            return false;
        }

        ShowWindow(hwnd, SW_RESTORE);
        let foreground = GetForegroundWindow();
        let current_thread = GetCurrentThreadId();
        let foreground_thread = if foreground.is_null() {
            0
        } else {
            GetWindowThreadProcessId(foreground, std::ptr::null_mut())
        };
        let attached = foreground_thread != 0
            && foreground_thread != current_thread
            && AttachThreadInput(current_thread, foreground_thread, 1) != 0;

        BringWindowToTop(hwnd);
        let activated = SetForegroundWindow(hwnd) != 0;
        SetFocus(hwnd);

        if attached {
            AttachThreadInput(current_thread, foreground_thread, 0);
        }

        activated || GetForegroundWindow() == hwnd
    }
}

/// Applies `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` to the floating download HUD
/// so it never steals focus or clutters Alt+Tab/taskbar.
pub fn set_no_activate(title: &str) {
    let title = wide(title);
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if hwnd.is_null() {
            return;
        }
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let desired = ex_style | (WS_EX_NOACTIVATE as isize) | (WS_EX_TOOLWINDOW as isize);
        if desired != ex_style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired);
        }
    }
}

pub fn is_minimized(title: &str) -> bool {
    let title = wide(title);
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        !hwnd.is_null() && IsIconic(hwnd) != 0
    }
}

pub fn is_foreground(title: &str) -> bool {
    let title = wide(title);
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        !hwnd.is_null() && GetForegroundWindow() == hwnd
    }
}

/// Opens a downloaded media file in the system's default player via `ShellExecuteW`.
pub fn open_file_default(path: &Path) {
    if !path.is_file() {
        return;
    }
    let op = wide("open");
    let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Opens Windows Explorer with `file_path` highlighted if it still exists on disk,
/// otherwise opens `fallback_dir`.
pub fn open_in_explorer_select(file_path: Option<&Path>, fallback_dir: &Path) {
    if let Some(path) = file_path {
        if path.is_file() {
            let arg = format!("/select,\"{}\"", path.display());
            let _ = std::process::Command::new("explorer.exe").arg(arg).spawn();
            return;
        }
    }
    let _ = std::fs::create_dir_all(fallback_dir);
    let _ = std::process::Command::new("explorer.exe")
        .arg(fallback_dir)
        .spawn();
}

/// Reads Windows' `AppsUseLightTheme` DWORD from
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`.
/// Returns `true` for Light mode, `false` for Dark mode (or if unreadable).
pub fn windows_uses_light_theme() -> bool {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
        REG_DWORD,
    };

    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value_name = wide("AppsUseLightTheme");
    unsafe {
        let mut hkey = std::ptr::null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        ) != 0
        {
            return false;
        }
        let mut value_type = 0u32;
        let mut data = 0u32;
        let mut byte_len = std::mem::size_of::<u32>() as u32;
        let status = RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            std::ptr::null(),
            &mut value_type,
            (&mut data as *mut u32).cast(),
            &mut byte_len,
        );
        RegCloseKey(hkey);
        status == 0 && value_type == REG_DWORD && data != 0
    }
}
