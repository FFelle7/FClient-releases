use super::{Asset, Http, progress_reporter, verify_file};
use std::fs;
use std::path::{Path, PathBuf};

// Same Fabric build tested on OpenGL and Vulkan. Requalify before updating.
const NAME: &str = "sodium-fabric-0.9.2+mc26.3.jar";
const URL: &str = "https://cdn.modrinth.com/data/AANobbMI/versions/bAZQdGpg/sodium-fabric-0.9.2%2Bmc26.3.jar";
const SHA: &str = "87a5bb39f7e6e41106e77f122f82fc93f9d3bc0b6ebcb746b314172a446a287a";

#[derive(Debug, PartialEq)]
enum Found { Missing, Damaged, Ready }

/// The state of the tested build, and every other Sodium jar next to it.
fn installed(mods: &Path) -> Result<(Found, Vec<PathBuf>), String> {
    let pinned = mods.join(NAME);
    if pinned.is_symlink() { return Err("Move the link at the Sodium install location and try again.".into()); }
    let found = if !pinned.try_exists().map_err(|e| format!("Couldn't check Sodium: {e}"))? { Found::Missing }
        else if verify_file(&pinned, Some(SHA), None).is_ok() { Found::Ready }
        else { Found::Damaged };
    let mut others = Vec::new();
    for entry in fs::read_dir(mods).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if found != Found::Missing && super::same_jar(&path, &pinned).map_err(|e| e.to_string())? {
            continue;
        }
        if super::matches_mod(&path, "sodium").map_err(|e| format!("Couldn't check the mods folder for Sodium: {e}"))? {
            others.push(path);
        }
    }
    Ok((found, others))
}

fn pinned() -> Asset {
    Asset { name: NAME.into(), url: URL.into(), sha256: Some(SHA.into()), sha512: None }
}

pub(super) fn ensure(http: &Http, mods: &Path, offline: bool, report: &dyn Fn(String)) -> Result<(), String> {
    ensure_asset(http, &pinned(), mods, offline, report)
}

fn ensure_asset(http: &Http, asset: &Asset, mods: &Path, offline: bool, report: &dyn Fn(String)) -> Result<(), String> {
    report("Checking Sodium…".into());
    let (found, others) = installed(mods)?;
    if found == Found::Missing && others.is_empty() && offline { return Ok(()); } // FClient can still start without Sodium.
    if found != Found::Ready {
        // A broken copy stops the game, so it is always replaced.
        let path = mods.join(NAME);
        super::inventory::check_destination(&path, "sodium")?;
        let mut downloaded = false;
        let result = super::replacing(mods, &path, || {
            http.download(asset, &path, &progress_reporter("Sodium", report))?;
            downloaded = true;
            super::finish_install(mods, "sodium", NAME, false)
        });
        if downloaded { return result; }
        if let Err(e) = result {
            return match found {
                Found::Damaged => Err(format!("Sodium is damaged and couldn't be repaired. Check your internet connection and try again. ({e})")),
                // The player's own build stays until the tested one is here.
                _ if others.len() == 1 => {
                    if super::inventory::metadata(&others[0]).ok().flatten().is_some_and(|meta|
                        meta["version"].as_str().is_some_and(super::inventory::old_sodium)) {
                        Err(format!("Couldn't update Sodium. FClient needs version 0.9.1 or newer. The older file is still in your mods folder. ({e})"))
                    } else { Ok(()) }
                }
                _ => Err(format!("Could not install Sodium for both renderers: {e}")),
            };
        }
    }
    if !others.is_empty() {
        super::finish_install(mods, "sodium", NAME, false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;
    use std::io::Write;

    fn fixture(path: &Path, id: &str) {
        let mut jar = zip::ZipWriter::new(fs::File::create(path).unwrap());
        jar.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
        write!(jar, r#"{{"id":"{id}"}}"#).unwrap();
        jar.finish().unwrap();
    }

    #[test]
    fn other_builds_are_backed_up_once_the_tested_one_is_here() {
        let dir = temp_dir("sodium");
        fixture(&dir.join("sodium-extra.jar"), "sodium-extra");
        fixture(&dir.join("sodium.jar.disabled"), "sodium");
        assert_eq!(installed(&dir).unwrap(), (Found::Missing, vec![]));
        fixture(&dir.join("custom.jar"), "sodium");
        // Without the tested build the player's own one stays in use.
        ensure_asset(&Http::new(), &local(crate::net::serve_bytes(b"wrong"), ABC), &dir, false, &|_| {}).unwrap();
        assert!(dir.join("custom.jar").exists() && !dir.join(NAME).exists());
        fixture(&dir.join("duplicate.jar"), "sodium");
        assert!(ensure_asset(&Http::new(), &local(crate::net::serve_bytes(b"wrong"), ABC), &dir, false, &|_| {}).is_err());
        ensure_asset(&Http::new(), &local(crate::net::serve_bytes(b"abc"), ABC), &dir, false, &|_| {}).unwrap();
        assert!(!dir.join("custom.jar").exists() && !dir.join("duplicate.jar").exists());
        assert!(dir.join("fclient-backup/custom.jar.old").exists() && dir.join("fclient-backup/duplicate.jar.old").exists());
        assert!(dir.join("sodium-extra.jar").exists() && dir.join("sodium.jar.disabled").exists() && dir.join(NAME).exists());
    }

    #[test]
    fn case_only_spelling_is_not_a_second_copy_on_windows() {
        let dir = temp_dir("sodium-case");
        fixture(&dir.join(NAME.to_uppercase()), "sodium");
        if !dir.join(NAME).exists() { return; } // A case-sensitive volume has a genuinely different name.
        let (found, others) = installed(&dir).unwrap();
        assert_eq!(found, Found::Damaged);
        assert!(others.is_empty());
        ensure_asset(&Http::new(), &local(crate::net::serve_bytes(b"abc"), ABC), &dir, false, &|_| {}).unwrap();
        assert_eq!(fs::read(dir.join(NAME)).unwrap(), b"abc");
    }

    #[cfg(windows)]
    #[test]
    fn locked_old_sodium_rolls_back_the_new_copy() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp_dir("sodium-rollback");
        let old = dir.join("old.jar");
        fixture(&old, "sodium");
        // Permit reading the metadata but prevent the backup rename.
        let _lock = fs::OpenOptions::new().read(true).share_mode(1).open(&old).unwrap();
        let asset = local(crate::net::serve_bytes(b"abc"), ABC);
        assert!(ensure_asset(&Http::new(), &asset, &dir, false, &|_| {}).is_err());
        assert!(old.is_file() && !dir.join(NAME).exists());
    }

    #[cfg(windows)]
    #[test]
    fn failed_cleanup_restores_a_same_name_sodium_replacement() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp_dir("sodium-repair-rollback");
        fixture(&dir.join(NAME), "sodium");
        let old = fs::read(dir.join(NAME)).unwrap();
        fixture(&dir.join("old.jar"), "sodium");
        let _lock = fs::OpenOptions::new().read(true).share_mode(1).open(dir.join("old.jar")).unwrap();
        let asset = local(crate::net::serve_bytes(b"abc"), ABC);
        assert!(ensure_asset(&Http::new(), &asset, &dir, false, &|_| {}).is_err());
        assert_eq!(fs::read(dir.join(NAME)).unwrap(), old);
    }

    #[test]
    fn a_different_mod_at_the_pinned_path_is_never_replaced() {
        let dir = temp_dir("sodium-preserve");
        fixture(&dir.join(NAME), "sodium-extra");
        let err = ensure_asset(&Http::new(), &local(String::new(), ABC), &dir, false, &|_| {}).unwrap_err();
        assert!(err.contains("Another mod"));
        assert!(super::super::matches_mod(&dir.join(NAME), "sodium-extra").unwrap());
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_download_does_not_report_success_with_incompatible_sodium() {
        let dir = temp_dir("sodium-old");
        let path = dir.join("old.jar");
        let mut jar = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        jar.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
        jar.write_all(br#"{"id":"sodium","version":"0.8.8"}"#).unwrap();
        jar.finish().unwrap();
        let original = fs::read(&path).unwrap();
        let err = ensure_asset(&Http::new(), &local(crate::net::serve_bytes(b"wrong"), ABC), &dir, false, &|_| {}).unwrap_err();
        assert!(err.contains("0.9.1"));
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!dir.join(NAME).exists());
    }

    #[test]
    fn offline_does_not_download() {
        let dir = temp_dir("sodium-offline");
        ensure(&Http::new(), &dir, true, &|_| {}).unwrap();
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
    }

    fn local(url: String, sha: &str) -> Asset {
        Asset { name: NAME.into(), url, sha256: Some(sha.into()), sha512: None }
    }

    // SHA-256 of "abc".
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn a_damaged_copy_is_downloaded_again() {
        for offline in [false, true] {
            let dir = temp_dir("sodium-repair");
            fs::write(dir.join(NAME), b"broken").unwrap();
            let url = crate::net::serve_bytes(b"abc");
            ensure_asset(&Http::new(), &local(url, ABC), &dir, offline, &|_| {}).unwrap();
            assert_eq!(fs::read(dir.join(NAME)).unwrap(), b"abc");
            assert_eq!(fs::read(dir.join("fclient-backup").join(format!("{NAME}.old"))).unwrap(), b"broken");
        }
    }

    #[test]
    fn a_damaged_copy_is_never_launched_when_the_repair_fails() {
        let dir = temp_dir("sodium-bad");
        fs::write(dir.join(NAME), b"broken").unwrap();
        let url = crate::net::serve_bytes(b"not the right file");
        let err = ensure_asset(&Http::new(), &local(url, ABC), &dir, true, &|_| {}).unwrap_err();
        assert!(err.contains("damaged") && err.contains("try again"), "{err}");
        assert_eq!(fs::read(dir.join(NAME)).unwrap(), b"broken");
    }

    #[test]
    fn messages_do_not_show_the_windows_account() {
        let dir = temp_dir("sodium-private");
        let private = dir.display().to_string();
        fs::write(dir.join(NAME), b"broken").unwrap();
        let url = crate::net::serve_bytes(b"nope");
        let damaged = ensure_asset(&Http::new(), &local(url, ABC), &dir, false, &|_| {}).unwrap_err();
        assert!(!damaged.contains(&private), "{damaged}");
    }

    #[test]
    #[ignore = "downloads the pinned Modrinth artifact into a disposable folder"]
    fn sodium_live() {
        let dir = temp_dir("sodium-live");
        let http = Http::new();
        ensure(&http, &dir, false, &|_| {}).unwrap();
        assert!(super::super::matches_mod(&dir.join(NAME), "sodium").unwrap());
        ensure(&http, &dir, false, &|msg| assert_eq!(msg, "Checking Sodium…")).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        println!("{}", dir.display());
    }
}
