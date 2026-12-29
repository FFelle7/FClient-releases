//! macOS: folders, RAM, and finding or opening the Minecraft Launcher. The decisions are in `mac_rules`.

use super::mac_rules::{self, Arch};
use objc2_app_kit::NSRunningApplication;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const NO_FOLDER: &str = "macOS didn't say where your home folder is. Log out of your Mac and back in, then try again.";

fn home() -> Option<PathBuf> {
    std::env::home_dir().filter(|path| path.is_absolute())
}

pub fn minecraft_dir() -> Option<PathBuf> {
    Some(mac_rules::minecraft_dir(&home()?))
}

/// Where the Minecraft Launcher keeps the Java it installs.
pub fn java_runtimes() -> Vec<PathBuf> {
    minecraft_dir().map(|dir| dir.join("runtime")).into_iter().collect()
}

/// FClient's own game folder, so its mods never mix with the player's other setups.
pub fn game_dir() -> Option<PathBuf> {
    Some(mac_rules::game_dir(&home()?))
}

unsafe extern "C" {
    fn sysctlbyname(name: *const c_char, old: *mut c_void, old_len: *mut usize, new: *mut c_void, new_len: usize) -> c_int;
}

/// A number the system knows by name.
fn system_number<const N: usize>(name: &CStr) -> Option<[u8; N]> {
    let (mut value, mut len) = ([0u8; N], N);
    // SAFETY: `value` is writable for `len` bytes, and nothing is being set.
    let result = unsafe { sysctlbyname(name.as_ptr(), value.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) };
    (result == 0 && len == N).then_some(value)
}

pub fn total_ram_bytes() -> u64 {
    system_number(c"hw.memsize").map_or(0, u64::from_ne_bytes)
}

/// The Mac's real processor, also when this launcher itself runs through Rosetta.
fn arch() -> Arch {
    if cfg!(target_arch = "aarch64") || system_number(c"hw.optional.arm64").map(i32::from_ne_bytes) == Some(1) {
        Arch::Arm64
    } else {
        Arch::X86_64
    }
}

/// This player's processes. Another account's Minecraft on the same Mac has its own files.
fn process_list(columns: &str) -> Option<String> {
    // Apps start without a language setting, and ps would then garble names that aren't plain English.
    let out = Command::new("/bin/ps").args(["-xww", "-o", columns]).env("LC_ALL", "en_US.UTF-8").output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn running_launchers() -> Option<Vec<u32>> {
    mac_rules::launcher_pids(&process_list("pid=,comm=")?, std::process::id())
}

/// Avoid overwriting profiles when process enumeration is unavailable.
pub fn launcher_running() -> bool {
    running_launchers().is_none_or(|ids| !ids.is_empty())
}

/// macOS replaces jars that are in use without complaint, so a running game has to be noticed beforehand.
pub fn game_running() -> bool {
    game_dir().is_none_or(|game| playing_from(&game))
}

pub fn playing_from(game: &Path) -> bool {
    process_list("pid=,command=").and_then(|list| mac_rules::plays_from(&list, std::process::id(), game)).unwrap_or(true)
}

/// Asks the Minecraft Launcher to quit, like Cmd+Q does. Never forces it, and never touches another program.
pub fn close_launcher() -> bool {
    let Some(ids) = running_launchers() else { return false };
    if ids.is_empty() { return true; }
    objc2::rc::autoreleasepool(|_| {
        for app in ids.into_iter().filter_map(|pid| NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32)) {
            // The number could belong to another program by now.
            if app.executableURL().and_then(|url| url.path()).is_some_and(|path| mac_rules::is_launcher(&path.to_string())) {
                app.terminate();
            }
        }
    });
    (0..50).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(100));
        !launcher_running()
    })
}

fn open(args: &[&std::ffi::OsStr]) -> bool {
    Command::new("/usr/bin/open").args(args).status().is_ok_and(|status| status.success())
}

/// Opens the Minecraft Launcher from an Applications folder, else wherever macOS knows it. False if there is none.
pub fn open_launcher() -> bool {
    let apps = home().map(|home| mac_rules::launcher_apps(&home)).into_iter().flatten();
    apps.filter(|app| app.is_dir()).any(|app| open(&[app.as_os_str()]))
        || open(&["-b".as_ref(), "com.mojang.minecraftlauncher".as_ref()])
}

pub fn open_folder(dir: &Path) {
    if dir.is_absolute() && dir.is_dir() { open(&[dir.as_os_str()]); }
}

pub fn open_program(app: &Path, file: Option<&Path>) -> bool {
    if !app.is_absolute() || !app.is_dir() { return false; }
    let mut args = vec!["-a".as_ref(), app.as_os_str()];
    if let Some(path) = file { args.push(path.as_os_str()); }
    open(&args)
}

pub fn app_data() -> Option<PathBuf> {
    Some(home()?.join("Library/Application Support"))
}

pub fn java(minecraft: &Path) -> super::Java {
    home().map_or_else(super::Java::default,
        |home| mac_rules::choose_java(Path::new("/"), &home, minecraft, arch(), &crate::profiles::java25))
}

/// Whether a Java the player chose runs on this Mac without Rosetta.
pub fn java_fits(exe: &Path) -> bool {
    mac_rules::runs_natively(exe, arch())
}

/// FClient's automatic setting is OpenGL. Someone who picked Vulkan keeps it, but learns what to try if it fails.
pub fn graphics_note(game: &Path) -> Option<String> {
    std::fs::read_to_string(game.join("options.txt")).is_ok_and(|text| mac_rules::vulkan_chosen(&text))
        .then(|| "Vulkan is on. If Minecraft has trouble starting on your Mac, choose OpenGL in Video Settings.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_mac_can_be_read() {
        assert!(total_ram_bytes() > 1 << 30);
        assert!(running_launchers().is_some(), "ps no longer matches the parser, which would block Play");
        assert!(mac_rules::plays_from(&process_list("pid=,command=").unwrap(), std::process::id(), Path::new("/nowhere")) == Some(false));
        assert!(mac_rules::runs_natively(&std::env::current_exe().unwrap(), if cfg!(target_arch = "aarch64") { Arch::Arm64 } else { Arch::X86_64 }));
        assert!(minecraft_dir().unwrap().is_absolute());
    }
}
