//! Embeds the black hole icon (`assets/mediasort.ico`) into `mediasortw.exe` on Windows.

fn main() {
    println!("cargo:rerun-if-changed=assets/mediasort.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/mediasort.ico");
        if let Err(e) = resource.compile() {
            // No resource compiler: the exe just has no icon.
            println!("cargo:warning=icon not embedded: {e}");
        }
    }
}
