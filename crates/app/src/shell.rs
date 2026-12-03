use super::*;
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::Shell::{
    ILFindLastID, ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName,
};

pub(super) fn open_download_path(path: PathBuf) {
    let path = if path.is_absolute() {
        path
    } else {
        downloads_dir().join(path)
    };
    if path.is_dir() {
        if let Err(error) = std::process::Command::new("explorer.exe")
            .arg(&path)
            .spawn()
        {
            crate::diagnostic_log!("İndirme klasörü açılamadı: {error}");
        }
        return;
    }
    if !path.is_file() {
        crate::diagnostic_log!("İndirilen dosya bulunamadı: {}", path.display());
        return;
    }

    if let Err(error) = std::thread::Builder::new()
        .name("open-download-folder".into())
        .spawn(move || {
            if let Err(error) = open_folder_and_select_file(&path) {
                crate::diagnostic_log!("İndirilen dosyanın klasörü açılamadı: {error}");
            }
        })
    {
        crate::diagnostic_log!("Dosya klasörü için görev başlatılamadı: {error}");
    }
}

pub(super) fn open_download_file(path: PathBuf) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let path = if path.is_absolute() {
        path
    } else {
        downloads_dir().join(path)
    };
    if !path.is_file() {
        crate::diagnostic_log!("Açılacak indirilen dosya bulunamadı: {}", path.display());
        return;
    }
    let operation: Vec<u16> = "open\0".encode_utf16().collect();
    let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result as isize) <= 32 {
        crate::diagnostic_log!(
            "İndirilen dosya varsayılan uygulamayla açılamadı: {}",
            path.display()
        );
    }
}

struct Pidl(*mut ITEMIDLIST);

impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { ILFree(self.0) };
    }
}

fn open_folder_and_select_file(path: &Path) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Dosyanın üst klasörü bulunamadı".to_string())?;
    let file_wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let parent_wide: Vec<u16> = parent.as_os_str().encode_wide().chain(Some(0)).collect();

    unsafe {
        let initialized = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        if initialized < 0 {
            return Err(format!(
                "COM başlatılamadı (HRESULT 0x{:08X})",
                initialized as u32
            ));
        }

        let result = (|| {
            let mut folder_raw = std::ptr::null_mut();
            let folder_result = SHParseDisplayName(
                parent_wide.as_ptr(),
                std::ptr::null_mut(),
                &mut folder_raw,
                0,
                std::ptr::null_mut(),
            );
            if folder_result < 0 {
                return Err(format!(
                    "Klasör yolu çözümlenemedi (HRESULT 0x{:08X})",
                    folder_result as u32
                ));
            }
            if folder_raw.is_null() {
                return Err("Klasör yolu çözümlenemedi".into());
            }
            let folder = Pidl(folder_raw);

            let mut file_raw = std::ptr::null_mut();
            let file_result = SHParseDisplayName(
                file_wide.as_ptr(),
                std::ptr::null_mut(),
                &mut file_raw,
                0,
                std::ptr::null_mut(),
            );
            if file_result < 0 {
                return Err(format!(
                    "Dosya yolu çözümlenemedi (HRESULT 0x{:08X})",
                    file_result as u32
                ));
            }
            if file_raw.is_null() {
                return Err("Dosya yolu çözümlenemedi".into());
            }
            let file = Pidl(file_raw);
            let file_item = ILFindLastID(file.0);
            if file_item.is_null() {
                return Err("Dosya konumu çözümlenemedi".into());
            }
            let items = [file_item as *const ITEMIDLIST];
            let open_result = SHOpenFolderAndSelectItems(folder.0, 1, items.as_ptr(), 0);
            if open_result < 0 {
                return Err(format!(
                    "Dosya Explorer'da seçilemedi (HRESULT 0x{:08X})",
                    open_result as u32
                ));
            }
            Ok(())
        })();

        CoUninitialize();
        result
    }
}
