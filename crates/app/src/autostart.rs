use std::io;
use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "alt2";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn current_exe_command() -> io::Result<String> {
    let exe = std::env::current_exe()?;
    Ok(format!("\"{}\"", exe.display()))
}

/// Checks whether the `alt2` autostart entry exists in
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn is_enabled() -> bool {
    let subkey = wide(RUN_SUBKEY);
    let value = wide(VALUE_NAME);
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
        let mut byte_len = 0u32;
        let status = RegQueryValueExW(
            hkey,
            value.as_ptr(),
            std::ptr::null(),
            &mut value_type,
            std::ptr::null_mut(),
            &mut byte_len,
        );
        RegCloseKey(hkey);

        status == 0 && value_type == REG_SZ && byte_len >= 2
    }
}

/// Enables or disables starting `alt2` with Windows by writing or removing the
/// `alt2` value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn set_enabled(enabled: bool) -> io::Result<()> {
    let subkey = wide(RUN_SUBKEY);
    let value = wide(VALUE_NAME);

    if enabled {
        let cmd = current_exe_command()?;
        let data = wide(&cmd);
        unsafe {
            let mut hkey = std::ptr::null_mut();
            let opened = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            );
            if opened != 0 {
                return Err(io::Error::from_raw_os_error(opened as i32));
            }
            let status = RegSetValueExW(
                hkey,
                value.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            );
            RegCloseKey(hkey);
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
        }
    } else {
        unsafe {
            let mut hkey = std::ptr::null_mut();
            let opened = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            );
            if opened == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            if opened != 0 {
                return Err(io::Error::from_raw_os_error(opened as i32));
            }
            let status = RegDeleteValueW(hkey, value.as_ptr());
            RegCloseKey(hkey);
            if status != 0 && status != ERROR_FILE_NOT_FOUND {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
        }
    }
    Ok(())
}
