//! Windows specifics: folders, RAM, and finding or opening the Minecraft Launcher.

use crate::config::CHANNEL;
use std::ffi::OsString;

use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const STORE_PACKAGE: &str = "Microsoft.4297127D64EC6_8wekyb3d8bbwe";
const LAUNCHER_PROCESSES: [&str; 2] = ["minecraftlauncher.exe", "minecraft.exe"];

/// A folder Windows told us about. A missing or relative value is no folder at all:
/// falling back to the current one could write to, or run something from, Downloads.
pub fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from).filter(|path| path.is_absolute())
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemWindowsDirectoryW(buffer: *mut u16, size: u32) -> u32;
    fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
}

fn windows_dir() -> Option<PathBuf> {
    let mut buffer = [0u16; 512];
    // SAFETY: the buffer is writable for the length passed along with it.
    let len = unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    (len > 0 && len < buffer.len()).then(|| PathBuf::from(OsString::from_wide(&buffer[..len])))
}

/// A program inside the Windows folder, by absolute path, so a same-named exe sitting
/// next to the launcher (e.g. in Downloads) is never run instead.
fn windows_tool(relative: &str) -> Option<PathBuf> {
    Some(windows_dir()?.join(relative))
}

pub fn minecraft_dir() -> Option<PathBuf> {
    Some(env_dir("APPDATA")?.join(".minecraft"))
}

/// FClient's own game folder, so its mods never mix with the player's other setups.
/// It sits inside .minecraft because the Microsoft Store launcher's game can't see
/// mods anywhere else in AppData.
pub fn game_dir() -> Option<PathBuf> {
    Some(minecraft_dir()?.join(CHANNEL.folder))
}

/// Where the Minecraft Launcher (classic and Microsoft Store), the Modrinth App and Prism keep the Java they install.
pub fn java_runtimes() -> Vec<PathBuf> {
    let store = env_dir("LOCALAPPDATA").map(|dir| dir.join("Packages").join(STORE_PACKAGE).join(r"LocalCache\Local\runtime"));
    let classic = env_dir("ProgramFiles(x86)").map(|dir| dir.join(r"Minecraft Launcher\runtime"));
    let data = env_dir("APPDATA");
    let modrinth = data.as_ref().map(|dir| dir.join(r"ModrinthApp\meta\java_versions"));
    let prism = data.map(|dir| dir.join(r"PrismLauncher\java"));
    [store, minecraft_dir().map(|dir| dir.join("runtime")), classic, modrinth, prism].into_iter().flatten().collect()
}

#[repr(C)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended_virtual: u64,
}

pub fn total_ram_bytes() -> u64 {
    let mut status = MemoryStatusEx {
        length: size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    // SAFETY: `status` is a correctly sized MEMORYSTATUSEX with its length field set.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != 0 { status.total_phys } else { 0 }
}

fn launcher_pids(csv: &str) -> Option<Vec<(u32, String)>> {
    if csv.trim().is_empty() { return None; }
    let mut ids = Vec::new();
    for row in csv.lines() {
        let mut fields = row.strip_prefix('"')?.split("\",\"");
        let image = fields.next()?.to_ascii_lowercase();
        let pid = fields.next()?.trim_end_matches('"').parse::<u32>().ok()?;
        if LAUNCHER_PROCESSES.contains(&image.as_str()) {
            if pid == 0 { return None; }
            ids.push((pid, image));
        }
    }
    Some(ids)
}

fn running_launchers() -> Option<Vec<(u32, String)>> {
    let out = Command::new(windows_tool(r"System32\tasklist.exe")?)
        .args(["/FO", "CSV", "/NH"]).creation_flags(CREATE_NO_WINDOW).output().ok()?;
    if !out.status.success() { return None; }
    launcher_pids(&String::from_utf8_lossy(&out.stdout))
}

/// Avoid overwriting profiles when process enumeration is unavailable.
pub fn launcher_running() -> bool {
    running_launchers().is_none_or(|ids| !ids.is_empty())
}

/// Request a graceful close only for matching PIDs in the initial snapshot.
pub fn close_launcher() -> bool {
    let Some(ids) = running_launchers() else { return false; };
    if ids.is_empty() { return true; }
    let Some(taskkill) = windows_tool(r"System32\taskkill.exe") else { return false; };
    for (pid, image) in ids {
        let _ = Command::new(&taskkill)
            .args(["/PID", &pid.to_string(), "/FI", &format!("IMAGENAME eq {image}")])
            .creation_flags(CREATE_NO_WINDOW).output();
    }
    (0..50).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(100));
        !launcher_running()
    })
}

/// Opens the classic launcher if installed, else the Microsoft Store one. False if neither is found.
pub fn open_launcher() -> bool {
    let classic = env_dir("ProgramFiles(x86)").map(|dir| dir.join("Minecraft Launcher").join("MinecraftLauncher.exe"));
    if let Some(classic) = classic.filter(|exe| exe.is_file()) {
        return Command::new(classic).spawn().is_ok();
    }
    let store = env_dir("LOCALAPPDATA").is_some_and(|dir| dir.join("Packages").join(STORE_PACKAGE).is_dir());
    match windows_tool("explorer.exe") {
        Some(explorer) if store =>
            Command::new(explorer).arg(format!(r"shell:AppsFolder\{STORE_PACKAGE}!Minecraft")).spawn().is_ok(),
        _ => false,
    }
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegGetValueW(key: isize, sub: *const u16, value: *const u16, flags: u32, kind: *mut u32, data: *mut u16, size: *mut u32) -> i32;
}

/// The installed program that opens `protocol://` links.
pub fn protocol_program(protocol: &str) -> Option<PathBuf> {
    const CLASSES_ROOT: isize = 0x8000_0000_u32 as i32 as isize;
    const RRF_RT_REG_SZ: u32 = 2;
    let key: Vec<u16> = format!(r"{protocol}\shell\open\command").encode_utf16().chain([0]).collect();
    let mut buffer = [0u16; 1024];
    let mut size = size_of_val(&buffer) as u32;
    // SAFETY: `key` is NUL-terminated and `size` is the length of `buffer` in bytes. Windows always ends the text with a NUL.
    let result = unsafe {
        RegGetValueW(CLASSES_ROOT, key.as_ptr(), std::ptr::null(), RRF_RT_REG_SZ, std::ptr::null_mut(), buffer.as_mut_ptr(), &mut size)
    };
    let end = buffer.iter().position(|c| *c == 0)?;
    (result == 0).then(|| command_program(&String::from_utf16_lossy(&buffer[..end])))?.filter(|exe| exe.is_file())
}

/// The program in a command like `"C:\Apps\App.exe" "%1"`.
fn command_program(command: &str) -> Option<PathBuf> {
    let command = command.trim();
    let path = match command.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"')?.0,
        None => command.split(" %1").next()?.split(" \"").next()?,
    };
    Some(PathBuf::from(path)).filter(|p| p.is_absolute() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")))
}

/// Starts another launcher, optionally with a file to open.
pub fn open_program(exe: &Path, file: Option<&Path>) -> bool {
    let mut command = Command::new(exe);
    if let Some(dir) = exe.parent() {
        command.current_dir(dir);
    }
    command.args(file).spawn().is_ok()
}

pub fn open_folder(dir: &Path) {
    if let Some(explorer) = windows_tool("explorer.exe") {
        let _ = Command::new(explorer).arg(dir).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_dir_is_inside_minecraft_dir() {
        // The Microsoft Store launcher's game can only see files under .minecraft:
        // mods in %APPDATA%\.fclient were silently ignored there.
        assert_eq!(game_dir().unwrap(), minecraft_dir().unwrap().join(CHANNEL.folder));
    }

    #[test]
    fn windows_tools_use_absolute_paths() {
        let root = std::env::var("SystemRoot").unwrap();
        let tasklist = windows_tool(r"System32\tasklist.exe").unwrap();
        assert!(tasklist.is_absolute() && tasklist.is_file());
        assert!(tasklist.starts_with(windows_dir().unwrap()));
        assert_eq!(windows_dir().unwrap().to_string_lossy().to_lowercase(), root.to_lowercase());
    }

    #[test]
    fn protocol_commands_are_reduced_to_their_program() {
        let exe = Some(PathBuf::from(r"C:\My Apps\App.exe"));
        assert_eq!(command_program(r#""C:\My Apps\App.exe" "%1""#), exe);
        assert_eq!(command_program(r"C:\My Apps\App.exe %1"), exe);
        for bad in ["", "\"", "App.exe %1", r#""C:\x\run.bat" "%1""#] { assert_eq!(command_program(bad), None, "{bad}"); }
        assert_eq!(protocol_program("fclient-no-such-protocol"), None);
    }

    #[test]
    fn environment_folders_must_be_absolute() {
        // Read-only checks: changing the environment would race with the other tests.
        assert_eq!(env_dir("FCLIENT_TEST_UNSET_VARIABLE"), None);
        assert_eq!(env_dir("OS"), None, "Windows_NT is not a folder");
        assert!(env_dir("APPDATA").unwrap().is_absolute());
    }

}

pub const NO_FOLDER: &str = "Windows didn't say where your AppData folder is. Sign out of Windows and back in, then try again.";
pub fn java_fits(_exe: &Path) -> bool { true }
