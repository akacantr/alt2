use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, FindWindowW, GetWindowLongPtrW, SetWindowLongPtrW, GWLP_WNDPROC, GWL_EXSTYLE,
    MNC_CLOSE, SC_KEYMENU, WM_MENUCHAR, WM_SYSCHAR, WM_SYSCOMMAND, WS_EX_NOACTIVATE,
};

type WndProcFn = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

static ORIGINAL_WNDPROCS: LazyLock<Mutex<HashMap<isize, isize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Installs an idempotent Win32 WndProc subclass on the frameless window identified
/// by `title` to silence the classic Windows "ding" beep triggered by `SC_KEYMENU`,
/// `WM_MENUCHAR`, and `WM_SYSCHAR` after `Double-Alt` activation.
///
/// Normal keyboard messages (`WM_CHAR`, `WM_KEYDOWN`, `WM_KEYUP`, `WM_SYSKEYDOWN`)
/// are forwarded untouched to the original WndProc so Slint `TextInput`, `Ctrl+V`,
/// Turkish characters, and `Alt+F4` continue working seamlessly.
pub fn install_beep_fix(title: &str) {
    let title_w = wide(title);
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title_w.as_ptr());
        if hwnd.is_null() {
            return;
        }

        // Ensure interactive windows (Quick Bar, Settings, History) never have WS_EX_NOACTIVATE
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if (ex_style & (WS_EX_NOACTIVATE as isize)) != 0 {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style & !(WS_EX_NOACTIVATE as isize));
        }

        let key = hwnd as isize;
        let mut map = ORIGINAL_WNDPROCS.lock().unwrap();
        if map.contains_key(&key) {
            return;
        }
        let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, beep_free_wndproc as *const () as isize);
        if prev != 0 {
            map.insert(key, prev);
        }
    }
}

unsafe extern "system" fn beep_free_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SYSCOMMAND => {
            // Suppress Alt-triggered invisible menu bar loop on frameless windows
            if (wparam & 0xFFF0) == SC_KEYMENU as usize {
                return 0;
            }
        }
        WM_MENUCHAR => {
            // Return MNC_CLOSE in high word to completely suppress Windows' DefWindowProc beep
            return ((MNC_CLOSE as usize) << 16) as LRESULT;
        }
        WM_SYSCHAR => {
            // Suppress Alt+key system character beep on frameless windows
            return 0;
        }
        _ => {}
    }

    let orig = {
        let map = ORIGINAL_WNDPROCS.lock().unwrap();
        map.get(&(hwnd as isize)).copied()
    };
    if let Some(orig_ptr) = orig {
        let orig_fn: WndProcFn = std::mem::transmute(orig_ptr);
        CallWindowProcW(Some(orig_fn), hwnd, msg, wparam, lparam)
    } else {
        0
    }
}
