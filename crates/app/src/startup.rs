use std::io;
use std::path::Path;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Alt2";

#[cfg(windows)]
pub(super) fn sync_registration(enabled: bool) -> io::Result<()> {
    let executable = if enabled {
        Some(std::env::current_exe()?)
    } else {
        None
    };
    #[cfg(debug_assertions)]
    let key_path =
        std::env::var("ALT2_TEST_STARTUP_REGISTRY_KEY").unwrap_or_else(|_| RUN_KEY.into());
    #[cfg(not(debug_assertions))]
    let key_path = RUN_KEY.to_string();
    sync_registration_at(
        windows_sys::Win32::System::Registry::HKEY_CURRENT_USER,
        &key_path,
        enabled,
        executable.as_deref(),
    )
}

#[cfg(windows)]
fn registration_matches_at(
    root: windows_sys::Win32::System::Registry::HKEY,
    key_path: &str,
    executable: &Path,
) -> io::Result<bool> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, KEY_QUERY_VALUE, REG_SZ,
    };

    let key_name: Vec<u16> = key_path.encode_utf16().chain(Some(0)).collect();
    let value_name: Vec<u16> = RUN_VALUE.encode_utf16().chain(Some(0)).collect();
    let mut key = std::ptr::null_mut();
    let opened = unsafe { RegOpenKeyExW(root, key_name.as_ptr(), 0, KEY_QUERY_VALUE, &mut key) };
    if opened == 2 {
        return Ok(false);
    }
    if opened != 0 {
        return Err(io::Error::from_raw_os_error(opened as i32));
    }

    let matches = (|| {
        let mut value_type = 0;
        let mut byte_count = 0;
        let queried = unsafe {
            RegQueryValueExW(
                key,
                value_name.as_ptr(),
                std::ptr::null(),
                &mut value_type,
                std::ptr::null_mut(),
                &mut byte_count,
            )
        };
        if queried == 2 {
            return Ok(false);
        }
        if queried != 0 {
            return Err(io::Error::from_raw_os_error(queried as i32));
        }
        if value_type != REG_SZ || byte_count < 2 || byte_count % 2 != 0 {
            return Ok(false);
        }
        let mut value = vec![0u16; (byte_count / 2) as usize];
        let queried = unsafe {
            RegQueryValueExW(
                key,
                value_name.as_ptr(),
                std::ptr::null(),
                &mut value_type,
                value.as_mut_ptr().cast(),
                &mut byte_count,
            )
        };
        if queried != 0 {
            return Err(io::Error::from_raw_os_error(queried as i32));
        }
        let mut expected = quoted_executable_command(executable);
        expected.push(0);
        Ok(value == expected)
    })();
    let closed = unsafe { RegCloseKey(key) };
    let matches = matches?;
    if closed != 0 {
        return Err(io::Error::from_raw_os_error(closed as i32));
    }
    Ok(matches)
}

#[cfg(windows)]
fn sync_registration_at(
    root: windows_sys::Win32::System::Registry::HKEY,
    key_path: &str,
    enabled: bool,
    executable: Option<&Path>,
) -> io::Result<()> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
        KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    let key_name: Vec<u16> = key_path.encode_utf16().chain(Some(0)).collect();
    let value_name: Vec<u16> = RUN_VALUE.encode_utf16().chain(Some(0)).collect();
    if enabled && executable.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing executable path",
        ));
    }
    if enabled && registration_matches_at(root, key_path, executable.expect("enabled path"))? {
        return Ok(());
    }
    let mut key = std::ptr::null_mut();
    let result = unsafe {
        if enabled {
            RegCreateKeyExW(
                root,
                key_name.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut key,
                std::ptr::null_mut(),
            )
        } else {
            RegOpenKeyExW(root, key_name.as_ptr(), 0, KEY_SET_VALUE, &mut key)
        }
    };
    if result == 2 && !enabled {
        return Ok(());
    }
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }

    let operation = if enabled {
        let mut command_wide = quoted_executable_command(executable.expect("enabled path"));
        command_wide.push(0);
        let bytes = (command_wide.len() * std::mem::size_of::<u16>()) as u32;
        let result = unsafe {
            RegSetValueExW(
                key,
                value_name.as_ptr(),
                0,
                REG_SZ,
                command_wide.as_ptr().cast(),
                bytes,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(result as i32))
        }
    } else {
        let result = unsafe { RegDeleteValueW(key, value_name.as_ptr()) };
        // ERROR_FILE_NOT_FOUND means the desired disabled state is already met.
        if result == 0 || result == 2 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(result as i32))
        }
    };

    let close_result = unsafe { RegCloseKey(key) };
    operation?;
    if close_result != 0 {
        return Err(io::Error::from_raw_os_error(close_result as i32));
    }
    Ok(())
}

#[cfg(not(windows))]
pub(super) fn sync_registration(_enabled: bool) -> io::Result<()> {
    Ok(())
}

#[cfg(windows)]
fn quoted_executable_command(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut command = vec![b'"' as u16];
    command.extend(path.as_os_str().encode_wide());
    command.push(b'"' as u16);
    command
}

#[cfg(test)]
mod tests {
    use super::quoted_executable_command;
    use std::path::Path;

    #[test]
    fn startup_command_quotes_paths_with_spaces() {
        let command = quoted_executable_command(Path::new(r"C:\Program Files\Alt2\alt2-app.exe"));
        assert_eq!(
            String::from_utf16(&command).unwrap(),
            r#""C:\Program Files\Alt2\alt2-app.exe""#
        );

        let unicode_path = Path::new(r"C:\Users\İbrahim Ateş\Alt2\alt2-app.exe");
        let unicode_command = quoted_executable_command(unicode_path);
        assert_eq!(
            String::from_utf16(&unicode_command).unwrap(),
            r#""C:\Users\İbrahim Ateş\Alt2\alt2-app.exe""#
        );
    }

    #[cfg(windows)]
    mod registry_lifecycle {
        use super::super::{registration_matches_at, sync_registration_at};
        use std::path::Path;
        use windows_sys::Win32::System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW,
            RegSetValueExW, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY,
            REG_OPTION_NON_VOLATILE, REG_SZ,
        };

        struct IsolatedRegistryKey(String);

        impl std::ops::Deref for IsolatedRegistryKey {
            type Target = str;
            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }

        impl Drop for IsolatedRegistryKey {
            fn drop(&mut self) {
                let key_name: Vec<u16> = self.0.encode_utf16().chain(Some(0)).collect();
                // Never panic from Drop (including while unwinding a failed assertion).
                let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key_name.as_ptr()) };
            }
        }

        fn isolated_key() -> IsolatedRegistryKey {
            IsolatedRegistryKey(format!(
                r"Software\Alt2-Startup-Test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ))
        }

        fn read_value(key_path: &str) -> Option<(u32, Vec<u16>)> {
            let key_name: Vec<u16> = key_path.encode_utf16().chain(Some(0)).collect();
            let value_name: Vec<u16> = "Alt2".encode_utf16().chain(Some(0)).collect();
            let mut key = std::ptr::null_mut();
            let opened = unsafe {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    key_name.as_ptr(),
                    0,
                    KEY_QUERY_VALUE,
                    &mut key,
                )
            };
            if opened != 0 {
                return None;
            }
            let mut value_type = 0;
            let mut byte_count = 0;
            let queried = unsafe {
                RegQueryValueExW(
                    key,
                    value_name.as_ptr(),
                    std::ptr::null(),
                    &mut value_type,
                    std::ptr::null_mut(),
                    &mut byte_count,
                )
            };
            if queried != 0 || byte_count < 2 || byte_count % 2 != 0 {
                unsafe { RegCloseKey(key) };
                return None;
            }
            let mut data = vec![0u16; (byte_count / 2) as usize];
            let queried = unsafe {
                RegQueryValueExW(
                    key,
                    value_name.as_ptr(),
                    std::ptr::null(),
                    &mut value_type,
                    data.as_mut_ptr().cast(),
                    &mut byte_count,
                )
            };
            unsafe { RegCloseKey(key) };
            if queried == 0 {
                Some((value_type, data))
            } else {
                None
            }
        }

        fn key_exists(key_path: &str) -> bool {
            let key_name: Vec<u16> = key_path.encode_utf16().chain(Some(0)).collect();
            let mut key = std::ptr::null_mut();
            let opened = unsafe {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    key_name.as_ptr(),
                    0,
                    KEY_QUERY_VALUE,
                    &mut key,
                )
            };
            if opened == 0 {
                unsafe { RegCloseKey(key) };
                true
            } else {
                false
            }
        }

        fn seed_binary_value(key_path: &str) {
            let key_name: Vec<u16> = key_path.encode_utf16().chain(Some(0)).collect();
            let value_name: Vec<u16> = "Alt2".encode_utf16().chain(Some(0)).collect();
            let mut key = std::ptr::null_mut();
            let created = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    key_name.as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    std::ptr::null(),
                    &mut key,
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(created, 0);
            let corrupt = [0xDEu8, 0xAD, 0xBE, 0xEF];
            let written = unsafe {
                RegSetValueExW(
                    key,
                    value_name.as_ptr(),
                    0,
                    REG_BINARY,
                    corrupt.as_ptr(),
                    corrupt.len() as u32,
                )
            };
            unsafe { RegCloseKey(key) };
            assert_eq!(written, 0);
        }

        #[test]
        fn enable_creates_and_recognizes_the_expected_registry_command() {
            let key = isolated_key();
            let executable = Path::new(r"C:\Alt2 Test\alt2-app.exe");
            sync_registration_at(HKEY_CURRENT_USER, &key, true, Some(executable)).unwrap();
            let (kind, value) = read_value(&key).expect("startup value should exist");
            assert_eq!(kind, REG_SZ);
            assert_eq!(
                String::from_utf16(&value).unwrap().trim_end_matches('\0'),
                r#""C:\Alt2 Test\alt2-app.exe""#
            );
            assert!(registration_matches_at(HKEY_CURRENT_USER, &key, executable).unwrap());
            assert!(!registration_matches_at(
                HKEY_CURRENT_USER,
                &key,
                Path::new(r"C:\Old Location\alt2-app.exe")
            )
            .unwrap());
            // Reapplying the same desired state is idempotent.
            sync_registration_at(HKEY_CURRENT_USER, &key, true, Some(executable)).unwrap();
            assert_eq!(read_value(&key).unwrap(), (kind, value));
        }

        #[test]
        fn disable_is_idempotent_and_removes_only_the_alt2_value() {
            let key = isolated_key();
            sync_registration_at(
                HKEY_CURRENT_USER,
                &key,
                true,
                Some(Path::new(r"C:\Alt2\alt2-app.exe")),
            )
            .unwrap();
            sync_registration_at(HKEY_CURRENT_USER, &key, false, None).unwrap();
            assert!(read_value(&key).is_none());
            sync_registration_at(HKEY_CURRENT_USER, &key, false, None).unwrap();
        }

        #[test]
        fn malformed_or_stale_values_are_replaced_with_the_current_executable() {
            let key = isolated_key();
            let stale = Path::new(r"C:\Old Location\alt2-app.exe");
            let current = Path::new(r"D:\New Location\alt2-app.exe");
            sync_registration_at(HKEY_CURRENT_USER, &key, true, Some(stale)).unwrap();
            sync_registration_at(HKEY_CURRENT_USER, &key, true, Some(current)).unwrap();
            let (_, value) = read_value(&key).unwrap();
            assert_eq!(
                String::from_utf16(&value).unwrap().trim_end_matches('\0'),
                r#""D:\New Location\alt2-app.exe""#
            );
        }

        #[test]
        fn corrupt_registry_value_type_is_replaced_with_a_valid_string() {
            let key = isolated_key();
            seed_binary_value(&key);
            assert!(!registration_matches_at(
                HKEY_CURRENT_USER,
                &key,
                Path::new(r"C:\Alt2\alt2-app.exe")
            )
            .unwrap());
            sync_registration_at(
                HKEY_CURRENT_USER,
                &key,
                true,
                Some(Path::new(r"C:\Alt2\alt2-app.exe")),
            )
            .unwrap();
            let (kind, value) = read_value(&key).unwrap();
            assert_eq!(kind, REG_SZ);
            assert_eq!(
                String::from_utf16(&value).unwrap().trim_end_matches('\0'),
                r#""C:\Alt2\alt2-app.exe""#
            );
        }

        #[test]
        fn disabling_a_missing_key_does_not_create_an_empty_registry_key() {
            let key = isolated_key();
            sync_registration_at(HKEY_CURRENT_USER, &key, false, None).unwrap();
            assert!(!key_exists(&key));
        }

        #[test]
        fn missing_executable_is_rejected_without_creating_a_registry_value() {
            let key = isolated_key();
            assert!(sync_registration_at(HKEY_CURRENT_USER, &key, true, None).is_err());
            assert!(read_value(&key).is_none());
        }
    }
}
