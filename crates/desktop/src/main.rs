//! `mediasortw`: the Windows desktop app (tray icon, window, Explorer integration).
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod app;

#[cfg(windows)]
fn main() {
    if let Err(e) = app::main() {
        app::error_box(&format!("{e:#}"));
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("mediasortw is the Windows desktop app. On this system use `mediasort serve`.");
    std::process::exit(1);
}
