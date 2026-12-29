#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod crash_doctor;
mod install;
mod net;
mod profiles;
mod release;
#[cfg(windows)]
mod shortcut;
mod system;
mod targets;
mod ui;

use eframe::egui;
use std::sync::Arc;

fn main() -> eframe::Result {
    // Machine-readable exit status only. Do this before creating any shortcuts, profiles or windows.
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == "--verify-release") {
        let Some(jar) = args.next().filter(|_| args.next().is_none()) else { std::process::exit(2) };
        std::process::exit(if install::verify_release(std::path::Path::new(&jar)).is_ok() { 0 } else { 1 });
    }
    // Keep an unsigned test build away from the installed program and shortcut.
    let mut title = format!("{} Launcher", config::CHANNEL.name);
    if release::PUBLIC_KEY.is_some() {
        title.push_str(" - Public Preview 1.0.0");
        // Portable public preview. Leave the stable shortcut alone.
    } else {
        title.push_str(" • Local test");
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(&title)
            .with_inner_size(ui::WINDOW)
            .with_resizable(false)
            .with_maximize_button(false)
            .with_icon(Arc::new(ui::window_icon())),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(&title, options, Box::new(|cc| Ok(Box::new(ui::LauncherApp::new(cc)))))
}

#[cfg(test)]
mod testutil {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    /// A fresh, empty directory under the system temp folder.
    pub fn temp_dir(name: &str) -> PathBuf {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("fclient-launcher-test-{}-{name}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
