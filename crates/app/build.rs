fn main() {
    slint_build::compile("ui/bar.slint").expect("Slint arayüzü derlenemedi");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("ui/icon.ico");
        res.compile().expect("Windows simgesi gömülemedi");
    }
}
