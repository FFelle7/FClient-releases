//! Makes the launcher findable from Windows search: keeps a copy in the user's Programs folder and an "FClient"
//! shortcut in the Start menu, which is what Windows search lists.

use crate::config::CHANNEL;
use crate::system::env_dir;
use std::ffi::c_void;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// `%LOCALAPPDATA%\Programs\FClient\FClient Launcher.exe` (or `FClient Beta`), the same kind of place Discord and VS Code install to.
pub fn installed_exe() -> Option<PathBuf> {
    Some(env_dir("LOCALAPPDATA")?.join("Programs").join(CHANNEL.name).join(format!("{} Launcher.exe", CHANNEL.name)))
}

/// `%APPDATA%\Microsoft\Windows\Start Menu\Programs\FClient.lnk`
pub fn start_menu_link() -> Option<PathBuf> {
    Some(env_dir("APPDATA")?.join("Microsoft").join("Windows").join("Start Menu").join("Programs").join(format!("{}.lnk", CHANNEL.name)))
}

/// Windows paths: same file when equal ignoring case and slash direction.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
    norm(a) == norm(b)
}

#[link(name = "version")]
unsafe extern "system" {
    fn GetFileVersionInfoSizeW(file: *const u16, handle: *mut u32) -> u32;
    fn GetFileVersionInfoW(file: *const u16, handle: u32, len: u32, data: *mut c_void) -> i32;
    fn VerQueryValueW(block: *const c_void, sub_block: *const u16, buffer: *mut *mut c_void, len: *mut u32) -> i32;
}

/// The file version Windows shows in an exe's properties, as one comparable number.
fn file_version(path: &Path) -> Option<u64> {
    let file: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `file` is NUL-terminated, `data` is as long as Windows asked for (u32s for alignment), and the
    // result is only read after checking that it holds the four leading fields of VS_FIXEDFILEINFO.
    unsafe {
        let len = GetFileVersionInfoSizeW(file.as_ptr(), std::ptr::null_mut());
        if len == 0 {
            return None;
        }
        let mut data = vec![0u32; (len as usize).div_ceil(4)];
        if GetFileVersionInfoW(file.as_ptr(), 0, len, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let (mut info, mut size) = (std::ptr::null_mut(), 0);
        if VerQueryValueW(data.as_ptr().cast(), [b'\\' as u16, 0].as_ptr(), &mut info, &mut size) == 0 || info.is_null() || size < 16 {
            return None;
        }
        let fields = std::ptr::read_unaligned(info.cast::<[u32; 4]>());
        (fields[0] == 0xFEEF_04BD).then_some(u64::from(fields[2]) << 32 | u64::from(fields[3]))
    }
}

/// An old launcher left in Downloads must not replace a newer installed one.
fn is_older(running: Option<u64>, installed: Option<u64>) -> bool {
    matches!((running, installed), (Some(running), Some(installed)) if running < installed)
}

/// Copies next to the destination first, so an interrupted copy never leaves a broken launcher behind.
fn copy_into_place(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir)?;
    }
    crate::system::replace_with(to, |file| io::copy(&mut fs::File::open(from)?, file).map(|_| ()))
}

/// Copies `running` to `installed` (unless it already is that file) and points the shortcut at the installed copy.
pub fn install(running: &Path, installed: &Path, link: &Path) -> Result<(), String> {
    let mut target = installed.to_path_buf();
    if !same_path(running, installed) && !is_older(file_version(running), file_version(installed))
        // If the installed copy is open (another launcher window), keep the shortcut on the file that's running.
        && copy_into_place(running, installed).is_err() {
        target = running.to_path_buf();
    }
    if let Some(dir) = link.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut shortcut = mslnk::ShellLink::new(&target).map_err(|e| e.to_string())?;
    let folder = target.parent().map(|d| d.to_string_lossy().into_owned());
    shortcut.set_working_dir(folder);
    shortcut.set_icon_location(Some(target.to_string_lossy().into_owned()));
    shortcut.set_name(Some(CHANNEL.name.into()));
    shortcut.create_lnk(link).map_err(|e| e.to_string())
}

/// Runs at startup. Failures are harmless: the launcher still works from wherever it was opened.
pub fn ensure_installed() {
    let (Ok(running), Some(installed), Some(link)) = (std::env::current_exe(), installed_exe(), start_menu_link()) else {
        return;
    };
    // The shortcut library unwraps on folder names it can't represent.
    let _ = std::panic::catch_unwind(|| install(&running, &installed, &link));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;
    use std::fs;

    #[test]
    fn same_path_ignores_case_and_slashes() {
        assert!(same_path(Path::new(r"C:\Users\A\AppData\Local\Programs\FClient\FClient Launcher.exe"),
            Path::new("c:/users/a/appdata/local/programs/fclient/fclient launcher.exe")));
        assert!(!same_path(Path::new(r"C:\Downloads\FClient Launcher.exe"), Path::new(r"C:\Programs\FClient Launcher.exe")));
    }

    #[test]
    fn install_copies_launcher_and_creates_shortcut() {
        let root = temp_dir("shortcut-install");
        let downloaded = root.join("Downloads").join("FClient-Launcher.exe");
        fs::create_dir_all(downloaded.parent().unwrap()).unwrap();
        fs::write(&downloaded, b"launcher v2").unwrap();
        let installed = root.join("Programs").join("FClient").join("FClient Launcher.exe");
        let link = root.join("Start Menu").join("FClient.lnk");
        install(&downloaded, &installed, &link).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"launcher v2");
        assert!(fs::metadata(&link).unwrap().len() > 0);
        assert_eq!(fs::read_dir(installed.parent().unwrap()).unwrap().count(), 1, "no staged copy left over");
    }

    #[test]
    fn older_launcher_does_not_replace_a_newer_one() {
        assert!(is_older(Some(1), Some(2)));
        assert!(!is_older(Some(2), Some(2)));
        assert!(!is_older(Some(3), Some(2)));
        assert!(!is_older(None, Some(2)) && !is_older(Some(1), None), "unknown versions keep the old behaviour");
        let own = file_version(&std::env::current_exe().unwrap()).unwrap();
        assert_eq!(format!("{}.{}.{}", own >> 48, own >> 32 & 0xFFFF, own >> 16 & 0xFFFF), env!("CARGO_PKG_VERSION"));
        let plain = temp_dir("shortcut-version").join("plain.exe");
        fs::write(&plain, b"not a program").unwrap();
        assert_eq!(file_version(&plain), None);
    }

    #[test]
    fn open_installed_copy_keeps_the_shortcut_on_the_running_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = temp_dir("shortcut-open");
        let (running, installed) = (root.join("new.exe"), root.join("Programs").join("FClient Launcher.exe"));
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&running, b"new").unwrap();
        fs::write(&installed, b"old").unwrap();
        let _open = fs::OpenOptions::new().read(true).share_mode(1).open(&installed).unwrap();
        install(&running, &installed, &root.join("FClient.lnk")).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"old");
        assert_eq!(fs::read_dir(installed.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn install_replaces_an_older_installed_copy() {
        let root = temp_dir("shortcut-update");
        let downloaded = root.join("new.exe");
        fs::write(&downloaded, b"launcher v3").unwrap();
        let installed = root.join("Programs").join("FClient Launcher.exe");
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&installed, b"launcher v2").unwrap();
        install(&downloaded, &installed, &root.join("FClient.lnk")).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"launcher v3");
    }

    #[test]
    fn install_from_installed_copy_only_adds_shortcut() {
        let root = temp_dir("shortcut-self");
        let installed = root.join("FClient Launcher.exe");
        fs::write(&installed, b"launcher").unwrap();
        let link = root.join("menu").join("FClient.lnk");
        install(&installed, &installed, &link).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"launcher");
        assert!(link.exists());
    }
}
