fn main() {
    slint_build::compile("ui/bar.slint").expect("Slint arayüzü derlenemedi");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        let version = env!("CARGO_PKG_VERSION");
        let mut parts = version
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0));
        let major = parts.next().unwrap_or(0);
        let minor = parts.next().unwrap_or(0);
        let patch = parts.next().unwrap_or(0);
        let version_number = (major << 48) | (minor << 32) | (patch << 16);

        res.set_icon("ui/icon.ico")
            .set("ProductName", "Alt2")
            .set("FileDescription", "Alt2 - Windows media download bar")
            .set("InternalName", "alt2-app")
            .set("OriginalFilename", "alt2-app.exe")
            .set("ProductVersion", version)
            .set("FileVersion", version)
            .set_version_info(winresource::VersionInfo::FILEVERSION, version_number)
            .set_version_info(winresource::VersionInfo::PRODUCTVERSION, version_number);
        res.compile().expect("Windows simgesi gömülemedi");
    }
}
