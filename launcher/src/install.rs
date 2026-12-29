//! Get FClient, Sodium and Fabric API, set up the profile and hand off to the selected launcher.

mod inventory;
mod candidate;
mod sodium;
pub mod setup;

use crate::config::{self, CHANNEL, Channel, MC_VERSION, RELEASE_REPO, STABLE, Settings};
use crate::net::{self, Asset, Http, file_error};
use crate::profiles::{self, ProfileSpec};
use crate::release::{self, Installed};
use crate::system;
use crate::targets::{self, Target};
use base64::Engine;
use sha2::{Digest, Sha256, Sha512};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

/// What to do about FClient itself after looking at the published release.
#[derive(Debug)]
enum Release {
    /// Signed, and no older than anything this computer already had.
    Install(Asset),
    /// Nothing to install. Keep the copy that's already there, and say why.
    Keep { offline: bool, reason: String },
}

struct Client {
    offline: bool,
    note: Option<String>,
}

/// Windows accepting an open request says nothing about whether Minecraft started.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Handoff {
    Requested,
    Failed,
    Manual,
}

impl Handoff {
    fn requested(ok: bool) -> Self {
        if ok { Self::Requested } else { Self::Failed }
    }
}

#[derive(Clone)]
pub struct Done {
    pub handoff: Handoff,
    pub next_step: String,
    /// A new Modrinth pack still needs importing. Its staged version isn't installed yet.
    pub pack_folder: Option<PathBuf>,
    pub note: Option<String>,
    pub version: Option<String>,
}

fn active_mod(path: &Path) -> io::Result<Option<serde_json::Value>> {
    if !targets::active_jar(path)? { return Ok(None); }
    mod_metadata(path)
}

fn matches_mod(path: &Path, id: &str) -> io::Result<bool> {
    Ok(active_mod(path)?.is_some_and(|json| json["id"] == id.to_ascii_lowercase()))
}

/// The version Fabric will show in the game.
fn declared_version(path: &Path) -> Option<String> {
    mod_metadata(path).ok()??["version"].as_str().map(str::to_string)
}

#[cfg(test)]
/// Every installed jar declaring the requested Fabric ID, newest file first.
fn all_installed(mods: &Path, mod_id: &str) -> Vec<PathBuf> {
    let mut found: Vec<_> = fs::read_dir(mods).into_iter().flatten().flatten()
        .filter(|e| matches_mod(&e.path(), mod_id).unwrap_or(false))
        .map(|e| (e.metadata().and_then(|m| m.modified()).ok(), e.path()))
        .collect();
    found.sort_by(|a, b| b.cmp(a));
    found.into_iter().map(|(_, path)| path).collect()
}

fn declares_mod(path: &Path, id: &str) -> io::Result<bool> {
    Ok(mod_metadata(path)?.is_some_and(|json| json["id"] == id.to_ascii_lowercase()))
}

fn mod_metadata(path: &Path) -> io::Result<Option<serde_json::Value>> {
    inventory::metadata(path)
}

/// Stop for known Fabric conflicts. Other findings are shown in Check setup without editing a player's mods.
fn check_profile(mods: &Path) -> Result<(), String> {
    match inventory::scan(mods)?.blocker() {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

/// A copied older jar can have the newest timestamp. Prefer Fabric's version and
/// use modification time only to break ties or distinguish unversioned builds.
fn find_installed(mods: &Path, mod_id: &str) -> Option<PathBuf> {
    let id = mod_id.to_ascii_lowercase();
    fs::read_dir(mods).ok()?.flatten().filter_map(|entry| {
        let path = entry.path();
        let meta = active_mod(&path).ok()??;
        if meta["id"] != id { return None; }
        let version = meta["version"].as_str().filter(|v| v.len() <= 100).and_then(release::Version::parse);
        Some((version, entry.metadata().and_then(|m| m.modified()).ok(), path))
    }).max().map(|(_, _, path)| path)
}

/// Players often rename the download. Prefer the version Fabric itself reads.
pub fn installed_version(mods: &Path) -> Option<String> {
    let jar = find_installed(mods, "FClient")?;
    if let Ok(Some(meta)) = mod_metadata(&jar)
        && let Some(v) = meta["version"].as_str().filter(|v| !v.is_empty() && v.len() <= 100 && !v.contains(char::is_control)) {
        return Some(v.to_owned());
    }
    let stem = jar.file_stem()?.to_string_lossy();
    Some(stem.split_once('-').map_or(&*stem, |(_, v)| v).to_string())
}

/// The version for the window. Beta builds also show the start of their SHA-256, to compare with the announced one.
pub fn describe_installed(mods: &Path) -> Option<String> {
    let version = installed_version(mods)?;
    if !CHANNEL.beta { return Some(version); }
    let digest = hex(&sha256_of(&find_installed(mods, "FClient")?).ok()?);
    Some(format!("{version}  ·  {}", &digest[..12]))
}

/// Decides whether the published release may be installed. Being unreachable keeps the installed copy,
/// and so does an outdated release. A release that fails its signature stops with an error.
fn resolve(
    signed_as: &str,
    latest: Result<Option<Asset>, String>,
    signature: impl FnOnce(&Asset) -> Result<Vec<u8>, String>,
    key: &str,
    installed: Option<&Installed>,
    minimum: Option<&str>,
) -> Result<Release, String> {
    let asset = match latest {
        Err(reason) => return Ok(Release::Keep { offline: true, reason }),
        Ok(None) => return Ok(Release::Keep { offline: false, reason: "No complete signed stable FClient release is available on GitHub.".into() }),
        Ok(Some(asset)) => asset,
    };
    let digest = asset.sha256.as_deref().ok_or("Missing release digest")?;
    if !release::channel_jar(&asset.name, false) || !net::release_url_matches(&asset.url, &asset.name) {
        return Err("Unexpected FClient release URL".into());
    }
    let signature = match signature(&asset) {
        Ok(signature) => signature,
        Err(e) => return Ok(Release::Keep { offline: true, reason: format!("its signature couldn't be downloaded ({e})") }),
    };
    release::verify(signed_as, key, &asset.name, digest, &signature)?;
    Ok(match release::check_order(&asset.name, digest, installed, minimum) {
        Ok(()) => Release::Install(asset),
        Err(reason) => Release::Keep { offline: false, reason },
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The SHA-256 of a file, read in pieces.
fn sha256_of(path: &Path) -> io::Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut file = fs::File::open(path)?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf)? {
            0 => return Ok(hash.finalize().into()),
            n => hash.update(&buf[..n]),
        }
    }
}

/// Checks the file against whichever hashes are given (case-insensitive hex).
pub fn verify_file(path: &Path, sha256: Option<&str>, sha512: Option<&str>) -> Result<(), String> {
    if sha256.is_none() && sha512.is_none() {
        return Err("Missing download checksum".into());
    }
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let (mut h256, mut h512) = (Sha256::new(), Sha512::new());
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        if sha256.is_some() { h256.update(&buf[..n]); }
        if sha512.is_some() { h512.update(&buf[..n]); }
    }
    let matches = |want: Option<&str>, got: String| want.is_none_or(|w| w.eq_ignore_ascii_case(&got));
    if matches(sha256, hex(&h256.finalize())) && matches(sha512, hex(&h512.finalize())) {
        Ok(())
    } else {
        Err("the file didn't match its checksum".into())
    }
}

/// Replaced jars go here. Fabric only reads jars directly inside the mods folder, and the `.old` ending keeps any other
/// program from loading them too.
const BACKUPS: &str = "fclient-backup";
const MAX_BACKUPS: usize = 10;

/// A free name for `jar` in the backup folder of `mods`.
fn backup_path(mods: &Path, jar: &Path) -> io::Result<PathBuf> {
    let dir = mods.join(BACKUPS);
    fs::create_dir_all(&dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("expected a regular backup folder"));
    }
    let name = file_name(jar);
    for n in 1..1000 {
        let path = dir.join(if n == 1 { format!("{name}.old") } else { format!("{name}.{n}.old") });
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(e) => return Err(e),
            Ok(_) => {}
        }
    }
    Err(io::Error::other("too many backups"))
}

/// Move one JAR. Keep its original timestamp until the entire update succeeds.
fn set_aside(mods: &Path, jar: &Path) -> io::Result<PathBuf> {
    let to = backup_path(mods, jar)?;
    fs::rename(jar, &to)?;
    Ok(to)
}

fn mark_backup(path: &Path) {
    // Both rename and Windows file copies can retain an old modification time.
    let _ = fs::OpenOptions::new().write(true).open(path).and_then(|f| f.set_modified(std::time::SystemTime::now()));
}

/// Recognize only the names issued by backup_path. Other .old files belong to the player.
fn is_jar_backup(path: &Path) -> bool {
    if path.extension().is_none_or(|ext| ext != "old") { return false; }
    let Some(stem) = path.file_stem().map(Path::new) else { return false; };
    let jar = |p: &Path| p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("jar"));
    jar(stem) || (stem.extension().and_then(|ext| ext.to_str()).and_then(|s| s.parse::<u16>().ok())
        .is_some_and(|n| (2..1000).contains(&n)) && stem.file_stem().map(Path::new).is_some_and(jar))
}

/// Keeps the newest backups, so updates can't fill the disk.
fn prune_backups(mods: &Path) {
    let mut old: Vec<_> = fs::read_dir(mods.join(BACKUPS)).into_iter().flatten().flatten()
        .filter(|e| is_jar_backup(&e.path()) && e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    old.sort();
    let extra = old.len().saturating_sub(MAX_BACKUPS);
    for (_, path) in old.into_iter().take(extra) {
        let _ = fs::remove_file(path);
    }
}

/// Runs a download that replaces `path`, keeping a copy of what was there. On any failure `path` is as it was before.
fn replacing(mods: &Path, path: &Path, download: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if !path.is_file() {
        let result = download();
        if result.is_err() { let _ = fs::remove_file(path); }
        return result;
    }
    let failed = |e: io::Error| format!("Couldn't back up {}: {}", file_name(path), file_error(e));
    let copy = backup_path(mods, path).map_err(failed)?;
    if let Err(e) = fs::copy(path, &copy) {
        let _ = fs::remove_file(&copy); // A full disk leaves half a copy, which would count as a backup.
        return Err(failed(e));
    }
    // Mark before committing so pruning duplicates cannot evict this same-name backup.
    mark_backup(&copy);
    if let Err(reason) = download() {
        if fs::rename(&copy, path).is_err() {
            if !same_contents(path, &copy).unwrap_or(false) {
                return Err(format!("{reason} Check {BACKUPS} for the previous copy of {}.", file_name(path)));
            }
            let _ = fs::remove_file(&copy); // Something has the file open, and it never changed.
        }
        return Err(reason);
    }
    prune_backups(mods);
    Ok(())
}

/// Windows preserves spelling in directory listings, and some volumes allow
/// two different files with names that differ only by case.
fn same_jar(path: &Path, keep: &Path) -> io::Result<bool> {
    if path == keep { return Ok(true); }
    let same_name = path.file_name().zip(keep.file_name()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
    Ok(same_name && fs::canonicalize(path)? == fs::canonicalize(keep)?)
}

/// Unfinished downloads of a launcher that was closed or lost power. The install lock is held, so nobody is using them.
fn remove_leftovers(mods: &Path) {
    for entry in fs::read_dir(mods).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let ours = ["fclient-", "fabric-api-", "sodium-fabric-", "modmenu-"].iter().any(|start| name.starts_with(start));
        if ours && name.ends_with(".jar.part") && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Keep the displaced copies available until the final record is durable. A locked
/// duplicate or a failed record write must put every previous JAR back in place.
fn remove_others(mods: &Path, mod_id: &str, keep: &str, commit: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let keep = mods.join(keep);
    let mut moved = Vec::new();
    let mut backup = || -> io::Result<()> {
        if !keep.is_file() { return Err(io::Error::other("the new mod is missing")); }
        for entry in fs::read_dir(mods)? {
            let path = entry?.path();
            if !same_jar(&path, &keep)? && matches_mod(&path, mod_id)? {
                let to = set_aside(mods, &path)?;
                moved.push((path, to));
            }
        }
        Ok(())
    };
    let result = backup().map_err(|e| {
        if matches!(e.raw_os_error(), Some(32 | 33)) {
            "A mod file is in use. If Minecraft is still running, close it and try again.".to_string()
        } else {
            format!("Couldn't back up older copies of {mod_id}. Check the mods folder and its permissions. ({e})")
        }
    }).and_then(|_| commit());
    if let Err(reason) = result {
        let mut restored = true;
        for (original, copy) in moved.into_iter().rev() {
            if !original.try_exists().is_ok_and(|exists| !exists) || fs::rename(copy, original).is_err() {
                restored = false;
            }
        }
        return if restored { Err(reason) } else { Err(format!("{reason} Check {BACKUPS} for files that could not be restored.")) };
    }
    if !moved.is_empty() {
        for (_, copy) in moved { mark_backup(&copy); }
        prune_backups(mods);
    }
    Ok(())
}

/// Leaves `keep` as the only `jar declaring the requested ID`. If an old copy can't be moved (the game
/// still has it open), a `fresh` download is removed again so the old version stays
/// alone and Fabric never sees two copies of the same mod.
pub fn keep_only(mods: &Path, mod_id: &str, keep: &str, fresh: bool) -> Result<(), String> {
    if !matches_mod(&mods.join(keep), mod_id).unwrap_or(false) {
        if fresh {
            let _ = fs::remove_file(mods.join(keep));
        }
        return Err(format!("Expected Fabric mod {mod_id} in {keep}"));
    }
    finish_install(mods, mod_id, keep, fresh)
}

fn finish_install(mods: &Path, mod_id: &str, keep: &str, fresh: bool) -> Result<(), String> {
    let result = remove_others(mods, mod_id, keep, || Ok(()));
    if fresh && result.is_err() { let _ = fs::remove_file(mods.join(keep)); }
    result
}

/// Fabric's launcher profile for MC_VERSION and LOADER_VERSION, checked against meta.fabricmc.net and bundled:
/// the site stamps a new `time` into it every day, so its bytes can't be pinned. Update all three together.
const LOADER_JSON: &str = include_str!("../assets/fabric-loader-0.20.1-26.3.json");

/// Whether `profile` is the bundled one, ignoring only the two timestamps.
pub fn same_loader(profile: &serde_json::Value) -> bool {
    let stable = |profile: &serde_json::Value| {
        let mut fields = profile.as_object()?.clone();
        fields.remove("time")?;
        fields.remove("releaseTime")?;
        Some(fields)
    };
    let bundled = serde_json::from_str(LOADER_JSON).ok().and_then(|profile| stable(&profile));
    bundled.is_some() && stable(profile) == bundled
}

fn loader_json_valid(path: &Path) -> bool {
    fs::read(path).is_ok_and(|bytes| serde_json::from_slice(&bytes).is_ok_and(|profile| same_loader(&profile)))
}

pub fn install_lock(dir: &Path) -> Result<fs::File, String> {
    let lock = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(dir.join(".fclient-install.lock")).map_err(|e| format!("Couldn't use the install folder: {e}"))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(fs::TryLockError::WouldBlock) => Err("Cannot lock the install folder. Close other FClient launchers and retry.".into()),
        Err(fs::TryLockError::Error(e)) => Err(format!("Couldn't lock the install folder: {e}")),
    }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` for a Unix time in milliseconds (the launcher's format).
pub fn iso_utc(unix_ms: u128) -> String {
    let ms = (unix_ms % 1000) as u32;
    let secs = (unix_ms / 1000) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn now_iso() -> String {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    iso_utc(ms)
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Reports download progress in whole percent, only when it changes.
fn progress_reporter<'a>(label: &'a str, report: &'a dyn Fn(String)) -> impl Fn(u64, Option<u64>) + 'a {
    let last = std::cell::Cell::new(u64::MAX);
    move |done, total| {
        if let Some(total) = total.filter(|t| *t > 0) {
            let pct = done * 100 / total;
            if pct != last.get() {
                last.set(pct);
                report(format!("Downloading {label}… {pct}%"));
            }
        }
    }
}

fn check_local(mods: Option<&Path>, local: &Path) -> Result<bool, String> {
    if !local.is_absolute() || !matches_mod(local, "fclient").unwrap_or(false) {
        return Err("Choose an absolute path to a local FClient Fabric jar.".into());
    }
    let Some(mods) = mods else { return Ok(false) };
    let target = mods.join(file_name(local));
    let replaces = target.try_exists().map_err(|e| e.to_string())?;
    if replaces && !matches_mod(&target, "fclient").unwrap_or(false) {
        return Err("Another file already uses this local build name.".into());
    }
    Ok(replaces)
}

/// Check the intended destination before closing a launcher or creating a staging directory.
/// A leftover download for a different new profile is never an installed copy.
fn check_source(mods: Option<&Path>, signed: bool, local: Option<&Path>) -> Result<(), String> {
    match (signed, local) {
        (true, Some(_)) => Err("This launcher only installs signed releases. Remove FCLIENT_LOCAL_JAR and try again.".into()),
        (true, None) => Ok(()),
        (false, Some(jar)) => check_local(mods, jar).map(|_| ()),
        (false, None) if mods.and_then(|dir| find_installed(dir, "FClient")).is_some() => Ok(()),
        (false, None) => Err("This test launcher needs an existing FClient profile or a local build. Select an installed profile or set FCLIENT_LOCAL_JAR to the full path of a built FClient JAR. Nothing was installed.".into()),
    }
}

fn preflight(mods: Option<&Path>) -> Result<(), String> {
    let local = std::env::var_os("FCLIENT_LOCAL_JAR").map(PathBuf::from);
    check_source(mods, release::PUBLIC_KEY.is_some(), local.as_deref())
}

/// A repeated launch of a local build should not age real rollback copies out of the backup folder.
fn same_contents(left: &Path, right: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (fs::File::open(left)?, fs::File::open(right)?);
    if a.metadata()?.len() != b.metadata()?.len() { return Ok(false); }
    let (mut x, mut y) = (vec![0; 65536], vec![0; 65536]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 { return Ok(b.read(&mut y)? == 0); }
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] { return Ok(false); }
    }
}

/// Developer builds only: installs an unsigned jar from this computer.
fn install_local(mods: &Path, local: &Path, report: &dyn Fn(String)) -> Result<(), String> {
    let replaces = check_local(Some(mods), local)?;
    let name = file_name(local);
    let target = mods.join(&name);
    if replaces && same_contents(local, &target).unwrap_or(false) {
        report("Local FClient is already up to date.".into());
        return keep_only(mods, "FClient", &name, false);
    }
    report(format!("Installing local build {name}…"));
    // The install lock is held, so a staged copy that already exists was left by a launcher that was closed.
    let staging = mods.join(".fclient-local.tmp");
    let _ = fs::remove_file(&staging);
    let mut output = fs::OpenOptions::new().create_new(true).write(true).open(&staging)
        .map_err(|e| format!("Cannot stage local build: {e}"))?;
    let copied = fs::File::open(local).and_then(|mut source| io::copy(&mut source, &mut output));
    drop(output);
    let installed = copied.and_then(|_| {
        if !declares_mod(&staging, "fclient")? {
            return Err(io::Error::other("Local build changed during copy"));
        }
        // Keep the installed version in place until the staged replacement is ready to commit.
        replacing(mods, &target, || {
            fs::rename(&staging, &target).map_err(file_error)?;
            keep_only(mods, "FClient", &name, false)
        }).map_err(io::Error::other)
    });
    if let Err(e) = installed {
        let _ = fs::remove_file(staging);
        return Err(format!("Cannot install local build: {e}"));
    }
    Ok(())
}

/// An interrupted update can leave two jars. Only the recorded bytes may be used when a release record exists.
fn use_installed(mods: &Path, record: Option<&Installed>, reason: &str) -> Result<(), String> {
    let path = if let Some(record) = record {
        // A duplicate must never displace a verified release just because it was
        // copied later. A renamed release is fine if the bytes still match.
        let files: Vec<_> = fs::read_dir(mods).map_err(|_| reason)?.flatten().map(|e| e.path()).collect();
        let intact = |path: &Path| matches_mod(path, "fclient").unwrap_or(false)
            && verify_file(path, Some(&record.sha256), None).is_ok();
        let damaged = "The installed FClient is missing or damaged. Connect to the internet and try again to repair it.";
        if let Some(expected) = files.iter().find(|path| file_name(path).eq_ignore_ascii_case(&record.name)) {
            if !intact(expected) { return Err(damaged.into()); }
            expected.clone()
        } else {
            files.into_iter().find(|path| intact(path)).ok_or(damaged)?
        }
    } else {
        find_installed(mods, "FClient").ok_or(reason)?
    };
    keep_only(mods, "FClient", &file_name(&path), false)
}

/// Offline proof of pairing. Exercise the compiled channel, public key and floor on this exact file.
pub fn verify_release(path: &Path) -> Result<(), String> {
    let key = release::PUBLIC_KEY.ok_or("Missing launcher public key")?;
    let minimum = release::MINIMUM.ok_or("Missing launcher minimum release")?;
    verify_sidecar(CHANNEL, key, minimum, path)
}

fn verify_sidecar(channel: &Channel, key: &str, minimum: &str, path: &Path) -> Result<(), String> {
    let signature = candidate::signature_of(path).ok_or("Missing JAR signature")?;
    let asset = candidate::check(channel, key, path, &signature)?.asset;
    release::check_order(&asset.name, asset.sha256.as_deref().ok_or("Missing digest")?, None, Some(minimum))
}

/// Installs the signed build that lies next to the launcher, or plays the one from last time.
fn install_candidate(channel: &Channel, key: &str, from: &Path, game: &Path, mods: &Path, minimum: Option<&str>, report: &dyn Fn(String)) -> Result<Client, String> {
    report("Checking the beta build…".into());
    let record = Installed::for_channel(game, channel.beta)?;
    // A copy error must obey exactly the same rules as a Start menu launch.
    let reuse = |reason: &str| {
        let installed = record.as_ref().ok_or(reason)?;
        release::check_order(&installed.name, &installed.sha256, None, minimum)?;
        let jar = mods.join(&installed.name);
        named_as_declared(&jar).and_then(|_| verify_file(&jar, Some(&installed.sha256), None))
            .map_err(|_| "The installed beta is missing or damaged. Extract the whole ZIP again to repair it.")?;
        keep_only(mods, "FClient", &installed.name, false)
    };
    let Some(candidate) = candidate::find(from, channel, key)? else {
        reuse("There is no beta build next to this launcher. Extract the whole ZIP into a folder, then open the launcher from there.")?;
        return Ok(Client { offline: false, note: None });
    };
    let digest = candidate.asset.sha256.as_deref().unwrap_or_default();
    let release = match release::check_order(&candidate.asset.name, digest, record.as_ref(), minimum) {
        Ok(()) => Release::Install(candidate.asset.clone()),
        Err(reason) => Release::Keep { offline: false, reason },
    };
    if matches!(release, Release::Install(_)) {
        report(format!("Installing {}…", candidate.asset.name));
    }
    apply_or_keep(release, record.as_ref(), game, mods, |_, dest| candidate::copy(&candidate, dest), reuse)
}

fn install_fclient(http: &Http, game: &Path, mods: &Path, report: &dyn Fn(String)) -> Result<Client, String> {
    let local = std::env::var_os("FCLIENT_LOCAL_JAR").map(PathBuf::from);
    let Some(key) = release::PUBLIC_KEY else {
        if let Some(local) = local {
            install_local(mods, &local, report)?;
            return Ok(Client { offline: false, note: None });
        }
        report("Checking the installed FClient…".into());
        use_installed(mods, None, "This launcher has no release key configured. Automatic installation is disabled.")?;
        return Ok(Client { offline: true, note: Some("This test launcher doesn't update FClient, so the installed one is used.".into()) });
    };
    if local.is_some() {
        return Err("This launcher only installs signed releases. Remove FCLIENT_LOCAL_JAR and retry setup.".into());
    }
    if CHANNEL.beta {
        let from = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_path_buf())).ok_or("Could not locate the launcher.")?;
        return install_candidate(CHANNEL, key, &from, game, mods, release::MINIMUM, report);
    }
    let record = Installed::for_channel(game, false)?;
    report("Checking for FClient updates…".into());
    // Public preview only. Never select an unsigned legacy release from Latest.
    let latest = Ok(Some(Asset {
        name: "FClient-1.0.0.jar".into(),
        url: "https://fclient.felle.workers.dev/test-files/FClient-1.0.0.jar".into(),
        sha256: Some("c8f22e5eb7ce68f40ee008e832f16be92f0133024d79c8616c1da9e68ec296f5".into()), sha512: None,
    }));
    let release = resolve(CHANNEL.signed_as, latest, |asset| http.signature(asset), key, record.as_ref(), release::MINIMUM)?;
    if matches!(release, Release::Keep { .. }) && let Some(previous) = &record {
        release::check_order(&previous.name, &previous.sha256, None, release::MINIMUM)?;
    }
    apply(release, record.as_ref(), game, mods, |asset, dest| http.download(asset, dest, &progress_reporter("FClient", report)))
}

/// A signed stable launcher must prove which bytes it would reuse. Never move a duplicate
/// or create a release record to make an ambiguous offline profile look trustworthy.
fn fallback(game: &Path, mods: &Path, record: Option<&Installed>, reason: &str) -> Result<(), String> {
    let Some(key) = release::PUBLIC_KEY.filter(|_| !CHANNEL.beta) else {
        return use_installed(mods, record, reason);
    };
    let floor = release::MINIMUM.ok_or("Missing launcher minimum release")?;
    signed_fallback(game, mods, record, reason, key, floor)
}

fn signed_fallback(game: &Path, mods: &Path, record: Option<&Installed>, reason: &str, key: &str, floor: &str) -> Result<(), String> {
    const UNVERIFIED: &str = "Cannot verify the installed FClient. Connect to the internet and retry setup or use a separate profile.";
    let mut client = None;
    for entry in fs::read_dir(mods).map_err(|_| reason)? {
        let path = entry.map_err(|_| UNVERIFIED)?.path();
        if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
            || path.file_name().is_some_and(|name| name.to_string_lossy().starts_with('.')) { continue; }
        if !path.symlink_metadata().is_ok_and(|m| m.is_file()) { return Err(UNVERIFIED.into()); }
        if matches_mod(&path, "fclient").map_err(|_| UNVERIFIED)? && client.replace(path).is_some() {
            return Err("Multiple FClient copies found. Select a separate profile or keep only one active copy.".into());
        }
    }
    let path = client.ok_or(reason)?;
    let file = game.join("release.json").symlink_metadata();
    if let Some(record) = record {
        let expected = mods.join(&record.name);
        if !file.is_ok_and(|m| m.is_file())
            || !release::channel_jar(&record.name, false)
            || (expected.try_exists().unwrap_or(true) && !same_jar(&path, &expected).unwrap_or(false))
            || declared_version(&path).is_none_or(|v| format!("FClient-{v}.jar") != record.name)
            || verify_file(&path, Some(&record.sha256), None).is_err() {
            return Err("The installed FClient is missing or damaged. Connect to the internet and try again to repair it.".into());
        }
        return release::check_order(&record.name, &record.sha256, None, Some(floor));
    }
    // A damaged record may have held a higher floor. Only a genuinely absent one permits local proof.
    if !matches!(file, Err(e) if e.kind() == io::ErrorKind::NotFound)
        || !path.with_extension("jar.sig").symlink_metadata().is_ok_and(|m| m.is_file() && m.len() == 64) {
        return Err(UNVERIFIED.into());
    }
    verify_sidecar(&STABLE, key, floor, &path).map_err(|_| UNVERIFIED.into())
}

/// Carries out the decision. The release record only moves forward once the new jar is alone in `mods`.
fn apply(
    release: Release,
    record: Option<&Installed>,
    game: &Path,
    mods: &Path,
    download: impl FnOnce(&Asset, &Path) -> Result<(), String>,
) -> Result<Client, String> {
    apply_or_keep(release, record, game, mods, download, |reason| fallback(game, mods, record, reason))
}

fn apply_or_keep(
    release: Release,
    record: Option<&Installed>,
    game: &Path,
    mods: &Path,
    download: impl FnOnce(&Asset, &Path) -> Result<(), String>,
    reuse: impl FnOnce(&str) -> Result<(), String>,
) -> Result<Client, String> {
    let asset = match release {
        Release::Keep { offline, reason } => {
            let missing = if offline {
                format!("Couldn't download FClient: {reason}. Check your connection and try again.")
            } else {
                reason.clone()
            };
            reuse(&missing)?;
            let note = if reason == net::OFFLINE { "You seem to be offline, so the installed FClient is used.".into() }
                else if offline { format!("Couldn't check for updates: {reason}. The installed FClient is used.") }
                else { format!("{reason} The installed FClient is used.") };
            return Ok(Client { offline, note: Some(note) });
        }
        Release::Install(asset) => asset,
    };
    // A selected custom or third-party profile may already contain a newer
    // preview, even when this launcher has never recorded a release there.
    let proposed = release::Version::of_jar(&asset.name).ok_or("Unexpected release name")?;
    if let Some(version) = installed_version(mods)
        && release::Version::parse(&version).is_some_and(|existing| existing > proposed) {
        return Err(format!("This profile already contains FClient {version}. Choose a new profile to keep that version."));
    }
    let path = mods.join(&asset.name);
    let digest = asset.sha256.clone().ok_or("Missing release digest")?;
    inventory::check_destination(&path, "fclient")?;
    let fresh = verify_file(&path, Some(&digest), None).is_err();
    let now = Installed { name: asset.name.clone(), sha256: digest };
    let commit = || remove_others(mods, "FClient", &now.name, || {
        if record != Some(&now) { now.save(game)?; }
        Ok(())
    });
    if fresh {
        let mut verified = false;
        let result = replacing(mods, &path, || {
            download(&asset, &path)?;
            named_as_declared(&path)?;
            verified = true;
            commit()
        });
        if let Err(e) = result {
            // A failed commit needs attention. A failed repair may have left a damaged file active.
            if verified || path.try_exists().unwrap_or(true) { return Err(e); }
            reuse(&e)?;
            return Ok(Client { offline: true, note: Some(format!("The update wasn't installed, so the FClient you had is used. {}.", e.trim_end_matches('.'))) });
        }
    } else {
        named_as_declared(&path)?;
        commit()?;
    }
    Ok(Client { offline: false, note: None })
}

/// The game shows the version inside the jar, and the release record goes by the file name. They must agree.
fn named_as_declared(path: &Path) -> Result<(), String> {
    let name = file_name(path);
    if !matches_mod(path, "fclient").unwrap_or(false)
        || release::Version::of_jar(&name).is_none()
        || declared_version(path).is_none_or(|version| format!("FClient-{version}.jar") != name) {
        return Err(format!("{name} contains another version than its name says"));
    }
    Ok(())
}

/// Installs the newest build of a Modrinth project for our Minecraft version and keeps only that copy.
/// An installed copy is kept when Modrinth can't be reached, and a damaged one is downloaded again.
fn install_modrinth(http: &Http, mods: &Path, project: &str, mod_id: &str, label: &str, report: &dyn Fn(String)) -> Result<(), String> {
    report(format!("Checking {label}…"));
    let url = format!(
        "https://api.modrinth.com/v2/project/{project}/version?loaders=%5B%22fabric%22%5D&game_versions=%5B%22{MC_VERSION}%22%5D"
    );
    let latest = http.json(&url).map(|v| net::pick_modrinth_file(&v));
    place_mod(latest, mods, mod_id, label, |asset, dest| http.download(asset, dest, &progress_reporter(label, report)))
}

fn place_mod(
    latest: Result<Option<Asset>, String>,
    mods: &Path,
    mod_id: &str,
    label: &str,
    download: impl FnOnce(&Asset, &Path) -> Result<(), String>,
) -> Result<(), String> {
    let failure = match latest {
        Ok(Some(asset)) => {
            let path = mods.join(&asset.name);
            inventory::check_destination(&path, mod_id)?;
            let fresh = verify_file(&path, None, asset.sha512.as_deref()).is_err();
            if !fresh { return keep_only(mods, mod_id, &asset.name, false); }
            let mut downloaded = false;
            match replacing(mods, &path, || {
                download(&asset, &path)?;
                downloaded = true;
                keep_only(mods, mod_id, &asset.name, false)
            }) {
                Ok(()) => return Ok(()),
                Err(e) if downloaded || path.try_exists().unwrap_or(true) => return Err(e),
                Err(e) => e,
            }
        }
        Ok(None) => format!("{label} for Minecraft {MC_VERSION} isn't available yet."),
        Err(e) => format!("Couldn't download {label}: {e}. Check your connection and try again."),
    };
    // Fabric rejects duplicate IDs even if the latest release couldn't be fetched.
    let installed = find_installed(mods, mod_id).ok_or(failure)?;
    keep_only(mods, mod_id, &file_name(&installed), false)
}

fn install_loader(minecraft: &Path, report: &dyn Fn(String)) -> Result<(), String> {
    let id = config::version_id();
    let dir = minecraft.join("versions").join(&id);
    let json_path = dir.join(format!("{id}.json"));
    if !loader_json_valid(&json_path) {
        report("Installing Fabric Loader…".into());
        fs::create_dir_all(&dir)
            .and_then(|_| system::replace_file(&json_path, LOADER_JSON.as_bytes()))
            .map_err(|e| format!("Couldn't install Fabric Loader: {e}"))?;
    }
    // The launcher expects a jar next to the JSON; Fabric's own installer writes an empty one.
    let jar = dir.join(format!("{id}.jar"));
    match jar.symlink_metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(format!("Cannot install Fabric Loader. Move the folder or link named {id}.jar and retry.")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::File::create_new(&jar).map_err(|e| format!("Couldn't install Fabric Loader: {e}"))?;
        }
        Err(e) => return Err(format!("Couldn't check Fabric Loader: {e}")),
    }
    Ok(())
}

/// The Minecraft Launcher writes its profile list when it closes, so it can't be open while we change it.
pub fn close_minecraft_launcher(report: &dyn Fn(String)) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if system::game_running() {
        return Err("Close Minecraft before updating this profile.".into());
    }
    if system::launcher_running() {
        report("Closing the Minecraft Launcher…".into());
        if !system::close_launcher() {
            return Err("Couldn't close the Minecraft Launcher. Close it yourself, then try again.".into());
        }
    }
    Ok(())
}

/// Puts FClient and the mods it needs into `mods`. `record` holds the note of the newest release installed there.
fn install_mods(http: &Http, record: &Path, mods: &Path, report: &dyn Fn(String)) -> Result<Client, String> {
    #[cfg(target_os = "macos")]
    if mods.parent().is_none_or(system::playing_from) {
        return Err("Close Minecraft before updating this profile.".into());
    }
    remove_leftovers(mods);
    let client = install_fclient(http, record, mods, report)?;
    install_modrinth(http, mods, "fabric-api", "fabric-api", "Fabric API", report)?;
    // Both graphics backends use the same Fabric mod. Never change options.txt.
    sodium::ensure(http, mods, client.offline, report)?;
    // Mod Menu is optional: without it FClient just hides the Mods button on the title screen.
    let _ = install_modrinth(http, mods, "modmenu", "modmenu", "Mod Menu", report);
    Ok(client)
}

/// Prepares the selected target and requests its launcher when applicable.
pub fn run(target: &Target, memory_gb: u32, report: &dyn Fn(String)) -> Result<Done, String> {
    if *target == Target::Official {
        return run_official(memory_gb, report);
    }
    let state = targets::state_dir()
        .ok_or(system::NO_FOLDER)?;
    // Look again: the profile may have been changed or deleted since the window opened.
    let found = targets::detect();
    let settled = found.settle(target.clone());
    if settled == Target::Official {
        return Err("That profile or folder isn't there any more. Pick another place to install to.".into());
    }
    if settled != *target {
        return Err("A profile appeared while this window was open. Reopen FClient and select that profile to update it.".into());
    }
    preflight(found.mods(&settled).as_deref())?;
    run_other(&found, &settled, &state, memory_gb, report, &|record, mods| install_mods(&Http::new(), record, mods, report), system::open_program)
}

fn record_dir(state: &Path, mods: &Path) -> PathBuf {
    let id = hex(&Sha256::digest(mods.to_string_lossy().to_lowercase().as_bytes()));
    state.join("installs").join(&id[..16])
}

/// Prism copies the staged files immediately. Modrinth imports the pack later.
/// Associate a previously verified release with the new profile only after its
/// client is present byte-for-byte, and never replace that profile's own floor.
fn inherit_release(channel: &Channel, source: &Path, destination: &Path, mods: &Path) -> Result<(), String> {
    if Installed::for_channel(destination, channel.beta)?.is_some() { return Ok(()); }
    let Some(record) = Installed::for_channel(source, channel.beta)? else { return Ok(()); };
    let path = mods.join(&record.name);
    if named_as_declared(&path).is_err() || verify_file(&path, Some(&record.sha256), None).is_err() {
        return Ok(());
    }
    fs::create_dir_all(destination).map_err(file_error)?;
    record.save(destination)
}

/// Every launcher except the official one. Tests supply a fake opener.
fn run_other(
    found: &targets::Found,
    target: &Target,
    state: &Path,
    memory_gb: u32,
    report: &dyn Fn(String),
    fill: &dyn Fn(&Path, &Path) -> Result<Client, String>,
    open: impl Fn(&Path, Option<&Path>) -> bool,
) -> Result<Done, String> {
    let failed = |e: io::Error| format!("Couldn't set up the launcher's folder: {e}");
    fs::create_dir_all(state).map_err(failed)?;
    let _install_guard = install_lock(state)?;
    // New profiles are filled outside the other launcher first, so a failed download leaves nothing there.
    let mods = if matches!(target, Target::ModrinthNew | Target::PrismNew) {
        state.join("new-profile").join("mods")
    } else {
        let dir = found.mods(target).ok_or("This destination changed. Select the profile again before installing.")?;
        check_profile(&dir)?;
        dir
    };
    fs::create_dir_all(&mods).map_err(|e| format!("Couldn't create the mods folder: {e}"))?;
    let record = record_dir(state, &mods);
    fs::create_dir_all(&record).map_err(failed)?;
    let pending = state.join("installs/modrinth-import");
    if matches!(target, Target::Modrinth { .. }) && found.settle(Target::ModrinthNew) == *target {
        inherit_release(found.channel, &pending, &record, &mods)?;
    }
    let client = fill(&record, &mods)?;
    let version = describe_installed(&mods);

    let start = |app: &Option<targets::App>, name: &str, file: Option<&Path>| {
        report(format!("Opening {name}…"));
        Handoff::requested(app.as_ref().and_then(|a| a.exe.as_deref()).is_some_and(|exe| open(exe, file)))
    };
    let mut pack_folder = None;
    let handoff = match target {
        Target::Modrinth { .. } => start(&found.modrinth, "the Modrinth App", None),
        Target::Prism { .. } => start(&found.prism, "Prism Launcher", None),
        Target::ModrinthNew => {
            report("Preparing the Modrinth pack…".into());
            let folder = state.join("new-profile");
            let pack = folder.join(format!("{}.mrpack", found.channel.new_profile));
            targets::write_mrpack(found.channel.new_profile, &mods, &pack).map_err(|e| format!("Couldn't create the Modrinth pack: {e}"))?;
            // The common staging folder can be reused for Prism before this pack is imported.
            if let Some(release) = Installed::for_channel(&record, found.channel.beta)? {
                fs::create_dir_all(&pending).map_err(failed)?;
                release.save(&pending)?;
            }
            pack_folder = Some(folder);
            start(&found.modrinth, "the Modrinth App", Some(&pack))
        }
        Target::PrismNew => {
            report("Creating the Prism profile…".into());
            let root = &found.prism.as_ref().ok_or("Prism Launcher isn't set up on this computer.")?.root;
            let id = targets::create_prism(found.channel.new_profile, root, &mods, memory_gb)
                .map_err(|e| format!("Couldn't create the Prism profile: {e}"))?;
            let active = targets::prism_game(&root.join(id)).join("mods");
            inherit_release(found.channel, &record, &record_dir(state, &active), &active)?;
            start(&found.prism, "Prism Launcher", None)
        }
        Target::Folder { .. } => Handoff::Manual,
        Target::Official => unreachable!("official profiles use run_official"),
    };
    Ok(Done { handoff, next_step: found.next_step(target, memory_gb), pack_folder, note: client.note, version })
}

/// The first beta start brings the player's settings along, so testers don't set everything up again. The stable
/// folder is only read. Anything that could sign in as the player or belongs to the stable install stays there.
fn adopt_settings(stable: &Path, beta: &Path) {
    let done = beta.join("options.txt");
    if done.exists() || !stable.join("options.txt").is_file() {
        return;
    }
    const PRIVATE: [&str; 6] = ["sync", "friend", "secret", "token", "account", "password"];
    let private = |text: &str| { let text = text.to_ascii_lowercase(); PRIVATE.iter().any(|word| text.contains(word)) };
    let copy = |from: &Path, to: &Path| -> io::Result<()> {
        let text = fs::read(from)?;
        if !to.exists() && !private(&String::from_utf8_lossy(&text)) {
            system::replace_file(to, &text)?;
        }
        Ok(())
    };
    for folder in ["config", "config/fclient", "config/fellesvisuals"] {
        for entry in fs::read_dir(stable.join(folder)).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let settings = name.ends_with(".json") || name.ends_with(".properties");
            let small = entry.metadata().is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024);
            if settings && small && !private(&name) && fs::create_dir_all(beta.join(folder)).is_ok() {
                let _ = copy(&entry.path(), &beta.join(folder).join(entry.file_name()));
            }
        }
    }
    // Last, because it marks the copy as finished. The player's options are not private, whatever words they contain.
    if let Ok(options) = fs::read(stable.join("options.txt")) {
        let _ = system::replace_file(&done, &options);
    }
}

fn run_official(memory_gb: u32, report: &dyn Fn(String)) -> Result<Done, String> {
    let Some(minecraft) = system::minecraft_dir() else {
        return Err(system::NO_FOLDER.into());
    };
    let game = minecraft.join(CHANNEL.folder);
    let client = install_official(&minecraft, CHANNEL, memory_gb, report,
        |mods| {
            preflight(Some(mods))?;
            if release::PUBLIC_KEY.is_some() { Installed::for_channel(&game, CHANNEL.beta)?; }
            Ok(())
        }, || close_minecraft_launcher(report),
        |mods| install_mods(&Http::new(), &game, mods, report))?;
    report("Opening the Minecraft Launcher…".into());
    Ok(Done {
        handoff: Handoff::requested(system::open_launcher()),
        next_step: targets::Found::default().next_step(&Target::Official, memory_gb),
        pack_folder: None, note: client.note, version: describe_installed(&game.join("mods")),
    })
}

fn official_spec(channel: &Channel, game: &Path, memory_gb: u32) -> ProfileSpec {
    ProfileSpec {
        key: channel.profile_key,
        java_dir: None,
        name: channel.profile_name.into(),
        version_id: config::version_id(),
        game_dir: game.to_path_buf(),
        java_args: config::java_args(memory_gb),
        icon_data_url: format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(ICON_PNG)),
    }
}

/// The real profile and file flow, with the network and launcher process boundaries supplied by the caller.
fn install_official(
    minecraft: &Path, channel: &Channel, memory_gb: u32, report: &dyn Fn(String),
    check: impl FnOnce(&Path) -> Result<(), String>,
    close: impl Fn() -> Result<(), String>,
    fill: impl FnOnce(&Path) -> Result<Client, String>,
) -> Result<Client, String> {
    if !minecraft.is_dir() {
        return Err("Minecraft isn't set up yet. Install the Minecraft Launcher, open it once, then try again.".into());
    }
    let game = &minecraft.join(channel.folder);
    let _install_guard = install_lock(minecraft)?;
    let mods = game.join("mods");
    check_profile(&mods)?;
    check(&mods)?;
    let spec = official_spec(channel, game, memory_gb);
    #[cfg(target_os = "macos")]
    let (spec, java_note) = {
        let java = if profiles::has_working_java(minecraft, channel.profile_key) {
            system::Java::default()
        } else { system::java(minecraft) };
        (ProfileSpec { java_dir: java.dir, ..spec }, java.note)
    };
    profiles::check(minecraft, &spec, &now_iso())?;
    close()?;
    fs::create_dir_all(&mods).map_err(|e| format!("Couldn't create FClient's mods folder: {e}"))?;
    let mut client = fill(&mods)?;
    install_loader(minecraft, report)?;

    let stable = minecraft.join(STABLE.folder);
    if channel.beta {
        adopt_settings(&stable, game);
    }
    let servers = game.join("servers.dat");
    let sources = [channel.beta.then(|| stable.join("servers.dat")), Some(minecraft.join("servers.dat"))];
    if !servers.exists() && let Some(from) = sources.into_iter().flatten().find(|file| file.is_file()) {
        let _ = fs::copy(from, &servers);
    }

    // The downloads can take minutes, long enough for someone to open it again.
    close()?;
    report(format!("Setting up the {} profile…", channel.name));
    profiles::install(minecraft, &spec, &now_iso())?;
    #[cfg(target_os = "macos")]
    for note in [java_note, system::graphics_note(game)].into_iter().flatten() {
        let message = client.note.get_or_insert_with(String::new);
        if !message.is_empty() { message.push(' '); }
        message.push_str(&note);
    }
    if (Settings { memory_gb }).save(game).is_err() {
        let note = client.note.get_or_insert_with(String::new);
        if !note.is_empty() { note.push(' '); }
        note.push_str("Memory was applied to the profile, but FClient couldn't save it for next time.");
    }
    Ok(client)
}

#[cfg(test)]
pub(crate) mod tests {
    fn fixture(mods: &Path, name: &str, id: &str) {
        use std::io::Write;
        let mut jar = zip::ZipWriter::new(fs::File::create(mods.join(name)).unwrap());
        jar.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
        let version = name.strip_prefix("FClient-").and_then(|n| n.strip_suffix(".jar")).unwrap_or("1.4.0");
        write!(jar, "{}", serde_json::json!({"id": id, "version": version})).unwrap();
        jar.finish().unwrap();
    }

    use super::*;
    use crate::config::BETA;
    use crate::net::Asset;
    use crate::testutil::temp_dir;
    use std::fs;
    use ed25519_dalek::{Signer, SigningKey};

    const OFFLINE: &str = "you seem to be offline";

    fn sha(path: &Path) -> String {
        hex(&Sha256::digest(fs::read(path).unwrap()))
    }

    /// A published release the way GitHub describes it, plus its key and signature.
    fn published(version: &str, digest: &str) -> (Asset, String, Vec<u8>) {
        let name = format!("FClient-{version}.jar");
        let signer = SigningKey::from_bytes(&[9; 32]);
        let signature = signer.sign(format!("FClient-jar-v1\n{name}\n{digest}\n").as_bytes()).to_vec();
        let url = format!("https://github.com/{RELEASE_REPO}/releases/download/v{version}/{name}");
        let asset = Asset { name, url, sha256: Some(digest.into()), sha512: None };
        (asset, hex(&signer.verifying_key().to_bytes()), signature)
    }

    #[test]
    fn unreachable_release_keeps_the_installed_copy() {
        let keep = |latest| resolve(STABLE.signed_as, latest, |_| panic!("no signature to fetch"), "", None, None).unwrap();
        assert!(matches!(keep(Err(OFFLINE.into())), Release::Keep { offline: true, .. }));
        assert!(matches!(keep(Ok(None)), Release::Keep { offline: false, .. }));
        let (asset, key, _) = published("1.4.0", &"a".repeat(64));
        let release = resolve(STABLE.signed_as, Ok(Some(asset)), |_| Err(OFFLINE.into()), &key, None, None).unwrap();
        assert!(matches!(release, Release::Keep { offline: true, .. }), "the connection dropped between the two requests");
    }

    #[test]
    fn only_signed_releases_from_the_release_repo_resolve() {
        let digest = "a".repeat(64);
        let (asset, key, signature) = published("1.4.0", &digest);
        let run = |asset: &Asset, signature: &[u8]| resolve(STABLE.signed_as, Ok(Some(asset.clone())), |_| Ok(signature.to_vec()), &key, None, None);
        assert!(matches!(run(&asset, &signature).unwrap(), Release::Install(_)));
        assert!(run(&asset, &[0; 64]).is_err());
        assert!(run(&asset, b"Not Found").is_err());
        assert!(run(&Asset { sha256: Some("b".repeat(64)), ..asset.clone() }, &signature).is_err());
        assert!(run(&Asset { sha256: None, ..asset.clone() }, &signature).is_err());
        assert!(run(&Asset { name: "FClient-9.0.0.jar".into(), ..asset.clone() }, &signature).is_err());
        assert!(run(&Asset { url: asset.url.replace("FFelle7", "someone"), ..asset }, &signature).is_err());
    }

    #[test]
    fn replayed_old_release_keeps_the_newer_installed_copy() {
        let (game, mods) = game("replay");
        fixture(&mods, "FClient-1.5.0.jar", "fclient");
        let have = Installed { name: "FClient-1.5.0.jar".into(), sha256: sha(&mods.join("FClient-1.5.0.jar")) };
        have.save(&game).unwrap();
        let (asset, key, signature) = published("1.4.0", &"a".repeat(64));
        let release = resolve(STABLE.signed_as, Ok(Some(asset)), |_| Ok(signature), &key, Some(&have), None).unwrap();
        let client = apply(release, Some(&have), &game, &mods, |_, _| panic!("must not download")).unwrap();
        assert!(!client.offline && client.note.unwrap().contains("older"));
        assert_eq!(installed_version(&mods).as_deref(), Some("1.5.0"));
        assert_eq!(Installed::load(&game), Some(have));
    }

    fn game(name: &str) -> (PathBuf, PathBuf) {
        let game = temp_dir(name);
        let mods = game.join("mods");
        fs::create_dir(&mods).unwrap();
        (game, mods)
    }

    #[test]
    #[ignore = "requires a published stable release and its reviewed public key, version and SHA-256"]
    fn preview_folder_install() {
        let dir = temp_dir("FClient-Test");
        let mods = targets::picked_folder(&dir).unwrap();
        let target = Target::Folder { mods: mods.clone() };
        for _ in 0..2 {
            let result = run(&target, 4, &|msg| println!("{msg}")).unwrap();
            assert!(matches!(result.handoff, Handoff::Manual));
            assert!(result.note.is_none(), "{:?}", result.note);
            assert!(find_installed(&mods, "fabric-api").is_some());
            assert!(find_installed(&mods, "sodium").is_some());
            assert_eq!(sha(&mods.join("FClient-1.0.0.jar")), "c8f22e5eb7ce68f40ee008e832f16be92f0133024d79c8616c1da9e68ec296f5");
        }
    }

    #[test]
    #[ignore]
    fn published_stable_install_matches_reviewed_jar() {
        assert!(!CHANNEL.beta && release::PUBLIC_KEY.is_some());
        let version = std::env::var("FCLIENT_EXPECTED_VERSION").unwrap();
        let digest = std::env::var("FCLIENT_EXPECTED_SHA256").unwrap().to_ascii_lowercase();
        let (game, mods) = game("published-stable");
        let http = Http::live();
        for _ in 0..2 {
            let client = install_fclient(&http, &game, &mods, &|_| {}).unwrap();
            assert!(!client.offline && client.note.is_none(), "{:?}", client.note);
            let record = Installed::load(&game).unwrap();
            assert_eq!(record.name, format!("FClient-{version}.jar"));
            assert_eq!(record.sha256, digest);
            assert_eq!(sha(&mods.join(&record.name)), digest);
            assert_eq!(fs::read_dir(&mods).unwrap().count(), 1);
        }
    }

    #[test]
    fn both_platform_layouts_follow_one_stable_feed() {
        let root = temp_dir("platform-rollout");
        let profiles = [".minecraft", "Library/Application Support/minecraft"]
            .map(|dir| root.join(dir).join(STABLE.folder));
        for version in ["1.0.0", "1.0.1", "1.0.0"] {
            let name = format!("FClient-{version}.jar");
            let path = root.join(&name);
            if !path.exists() { fixture(&root, &name, "fclient"); }
            let (asset, key, sig) = published(version, &sha(&path));
            let feed = serde_json::json!({
                "tag_name": format!("v{version}"), "draft": false, "prerelease": false,
                "assets": [
                    {"name":"FClient-9.9.9.jar"},
                    {"name": name, "browser_download_url": asset.url, "state":"uploaded",
                     "size": path.metadata().unwrap().len(), "digest":format!("sha256:{}", sha(&path))},
                    {"name":format!("{name}.sig"), "browser_download_url":format!("{}.sig",asset.url),
                     "size":sig.len(), "state":"uploaded"}
                ]
            });
            for change in ["missing", "partial", "wrong-origin", "duplicate", "preview"] {
                let mut bad = feed.clone();
                match change {
                    "missing" => { bad["assets"].as_array_mut().unwrap().pop(); }
                    "partial" => bad["assets"][2]["state"] = "starter".into(),
                    "wrong-origin" => bad["assets"][1]["browser_download_url"] = "https://example.org/a.jar".into(),
                    "duplicate" => bad["assets"].as_array_mut().unwrap().push(feed["assets"][1].clone()),
                    _ => bad["prerelease"] = true.into(),
                }
                assert!(net::stable_release_asset(&bad).is_none());
            }
            for game in &profiles {
                let mods = game.join("mods");
                fs::create_dir_all(&mods).unwrap();
                let record = Installed::for_channel(game, false).unwrap();
                let release = resolve(STABLE.signed_as, Ok(net::stable_release_asset(&feed)), |_| Ok(sig.clone()),
                    &key, record.as_ref(), Some("1.0.0")).unwrap();
                if version == "1.0.0" && record.is_some() {
                    assert!(matches!(release, Release::Keep { .. }));
                    assert_eq!(sha(&mods.join("FClient-1.0.1.jar")), sha(&root.join("FClient-1.0.1.jar")));
                    continue;
                }
                apply(release, record.as_ref(), game, &mods, |selected, dest| {
                    assert_eq!(selected.name, name);
                    fs::copy(&path, dest).map(|_| ()).map_err(|e| e.to_string())
                }).unwrap();
                assert_eq!(Installed::load(game).unwrap().sha256, sha(&path));
                assert_eq!(sha(&mods.join(&name)), sha(&path));
                if version == "1.0.1" { assert!(!mods.join("FClient-1.0.0.jar").exists()); }
            }
        }
    }

    #[test]
    fn update_replaces_the_old_jar_and_records_the_new_floor() {
        let (game, mods) = game("update");
        fixture(&mods, "FClient-1.3.0.jar", "fclient");
        fixture(&game, "next.jar", "fclient");
        let (asset, ..) = published("1.4.0", &sha(&game.join("next.jar")));
        let client = apply(Release::Install(asset), None, &game, &mods, |_, dest| fs::rename(game.join("next.jar"), dest).map_err(|e| e.to_string())).unwrap();
        assert!(client.note.is_none());
        assert_eq!(fs::read_dir(&mods).unwrap().count(), 2, "the jar and the backups");
        let record = Installed::load(&game).unwrap();
        assert_eq!(record.name, "FClient-1.4.0.jar");
        // Repeating setup reuses the verified jar without another download.
        let (asset, ..) = published("1.4.0", &record.sha256);
        apply(Release::Install(asset), Some(&record), &game, &mods, |_, _| panic!("already installed")).unwrap();
    }

    #[test]
    fn record_write_failure_restores_all_moved_jars_and_keeps_the_previous_floor() {
        let (game, mods) = game("record-write-failure");
        fixture(&mods, "FClient-1.3.0.jar", "fclient");
        fixture(&mods, "FClient-1.2.0.jar", "fclient");
        fixture(&mods, "other.jar", "other");
        let old = Installed { name: "FClient-1.3.0.jar".into(), sha256: sha(&mods.join("FClient-1.3.0.jar")) };
        old.save(&game).unwrap();
        fs::create_dir(game.join("release.json.tmp")).unwrap();
        fixture(&game, "FClient-1.4.0.jar", "fclient");
        let next = game.join("FClient-1.4.0.jar");
        let (asset, ..) = published("1.4.0", &sha(&next));
        for repair in [false, true] {
            if repair { fs::write(mods.join(&asset.name), "damaged").unwrap(); }
            let before = tree(&game);
            let result = apply(Release::Install(asset.clone()), Some(&old), &game, &mods,
                |_, path| fs::copy(&next, path).map(|_| ()).map_err(|e| e.to_string()));
            assert!(result.err().unwrap().contains("record"));
            assert_eq!(tree(&game), before);
        }
    }

    #[test]
    fn failed_update_plays_the_old_copy_and_leaves_the_floor() {
        let (game, mods) = game("update-failed");
        fixture(&mods, "FClient-1.3.0.jar", "fclient");
        let name = "FClient-1.3.0.jar";
        let record = Installed { name: name.into(), sha256: sha(&mods.join(name)) };
        record.save(&game).unwrap();
        let (asset, ..) = published("1.4.0", &"a".repeat(64));
        let client = apply(Release::Install(asset.clone()), Some(&record), &game, &mods, |_, _| Err("interrupted".into())).unwrap();
        assert!(client.note.is_some());
        assert_eq!(installed_version(&mods).as_deref(), Some("1.3.0"));
        assert_eq!(Installed::load(&game).as_ref(), Some(&record));
        fs::remove_file(mods.join("FClient-1.3.0.jar")).unwrap();
        assert!(apply(Release::Install(asset), Some(&record), &game, &mods, |_, _| Err("interrupted".into())).is_err());
    }

    #[test]
    fn a_custom_profile_with_a_newer_preview_is_preserved_without_a_release_record() {
        let (game, mods) = game("newer-preview");
        fixture(&mods, "FClient-1.3.2-beta.1.jar", "fclient");
        let before = tree(&mods);
        let (asset, ..) = published("1.0.0", &"a".repeat(64));
        let result = apply(Release::Install(asset), None, &game, &mods, |_, _| panic!("must not download"));
        assert!(result.err().unwrap().contains("Choose a new profile"));
        assert_eq!(tree(&mods), before);
        assert!(Installed::load(&game).is_none());
    }

    #[test]
    fn damaged_release_is_replaced_only_after_download() {
        let (game, mods) = game("repair");
        let file = mods.join("FClient-1.4.0.jar");
        fs::write(&file, b"damaged").unwrap();
        fixture(&game, "good.jar", "fclient");
        let (asset, ..) = published("1.4.0", &sha(&game.join("good.jar")));
        assert!(apply(Release::Install(asset.clone()), None, &game, &mods, |_, _| Err("interrupted".into())).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"damaged");
        apply(Release::Install(asset), None, &game, &mods, |_, dest| fs::rename(game.join("good.jar"), dest).map_err(|e| e.to_string())).unwrap();
        assert_eq!(installed_version(&mods).as_deref(), Some("1.4.0"));
    }

    #[test]
    fn signed_stable_fallback_is_read_only() {
        let (game, mods) = game("stable-offline");
        let key = test_key();
        let check = |floor: &str, ok: bool| {
            let before = tree(&game);
            assert_eq!(signed_fallback(&game, &mods, Installed::load(&game).as_ref(), OFFLINE, &key, floor).is_ok(), ok);
            assert_eq!(tree(&game), before);
        };
        let path = mods.join("FClient-1.0.0.jar");
        fixture(&mods, "FClient-1.0.0.jar", "fclient");
        check("1.0.0", false);
        sign(&path, BETA.signed_as);
        check("1.0.0", false);
        sign(&path, STABLE.signed_as);
        check("1.0.1", false);
        check("1.0.0", true);
        fs::write(game.join("release.json"), "invalid").unwrap();
        check("1.0.0", false);
        let mut record = Installed { name: file_name(&path), sha256: "a".repeat(64) };
        record.save(&game).unwrap();
        check("1.0.0", false);
        record.sha256 = sha(&path);
        record.save(&game).unwrap();
        check("1.0.0", true);
        check("1.0.1", false);
        fs::rename(&path, mods.join("renamed.jar")).unwrap();
        check("1.0.0", true);
        fs::write(&path, b"incomplete repair").unwrap();
        check("1.0.0", false);
        fs::remove_file(&path).unwrap();
        fixture(&mods, "FClient-2.0.0.jar", "fclient");
        check("1.0.0", false);
    }

    #[test]
    fn offline_play_checks_the_installed_release() {
        let (game, mods) = game("offline");
        let keep = || Release::Keep { offline: true, reason: OFFLINE.into() };
        let err = apply(keep(), None, &game, &mods, |_, _| unreachable!()).err().unwrap();
        assert!(err.contains("offline"), "{err}");
        fixture(&mods, "FClient-1.4.0.jar", "fclient");
        let loose = apply(keep(), None, &game, &mods, |_, _| unreachable!());
        assert_eq!(loose.is_err(), !CHANNEL.beta && release::PUBLIC_KEY.is_some());
        let mut record = Installed { name: "FClient-1.4.0.jar".into(), sha256: sha(&mods.join("FClient-1.4.0.jar")) };
        record.save(&game).unwrap();
        assert!(apply(keep(), Some(&record), &game, &mods, |_, _| unreachable!()).is_ok());
        // Still a readable jar, but not the one that was signed.
        record.sha256 = "0".repeat(64);
        let err = apply(keep(), Some(&record), &game, &mods, |_, _| unreachable!()).err().unwrap();
        assert!(err.contains("damaged"), "{err}");
    }

    fn signed(dir: &Path, version: &str, signed_as: &str) -> PathBuf {
        let name = format!("FClient-{version}.jar");
        fixture(dir, &name, "fclient");
        sign(&dir.join(&name), signed_as);
        dir.join(name)
    }

    fn sign(jar: &Path, signed_as: &str) {
        let text = format!("{signed_as}\n{}\n{}\n", file_name(jar), sha(jar));
        fs::write(format!("{}.sig", jar.display()), SigningKey::from_bytes(&[9; 32]).sign(text.as_bytes()).to_bytes()).unwrap();
    }

    fn test_key() -> String {
        hex(&SigningKey::from_bytes(&[9; 32]).verifying_key().to_bytes())
    }

    // Exercise the real packaged client with the ephemeral signature from the Node test.
    pub(crate) fn install_signed_beta(key: &str, name: &str, digest: &str, signature: &[u8]) {
        let (game, mods) = game("beta-packaged");
        let from = temp_dir("beta-package");
        let source = PathBuf::from(std::env::var_os("FCLIENT_TEST_JAR").unwrap());
        assert_eq!(source.file_name().unwrap().to_str(), Some(name));
        fs::copy(source, from.join(name)).unwrap();
        fs::write(from.join(format!("{name}.sig")), signature).unwrap();
        let run = |dir: &Path| install_candidate(&BETA, key, dir, &game, &mods, None, &|_| {});
        assert!(run(&from).unwrap().note.is_none());
        assert_eq!(sha(&mods.join(name)), digest);
        assert_eq!(Installed::load(&game).unwrap().sha256, digest);
        assert!(run(&temp_dir("beta-no-zip")).unwrap().note.is_none());
        assert_eq!(sha(&mods.join(name)), digest);
    }

    #[test]
    fn signed_fix_recovers_a_bad_beta_without_lowering_the_version_floor() {
        let (game, mods) = game("beta-forward");
        let run = |dir: &Path| install_candidate(&BETA, &test_key(), dir, &game, &mods, Some("1.3.2-rc.1"), &|_| {});
        let original = temp_dir("beta-good");
        let broken = temp_dir("beta-regression");
        let fixed = temp_dir("beta-recovered");
        for (dir, version, payload) in [
            (&original, "1.3.2-rc.1", "good"),
            (&broken, "1.3.2-rc.2", "regression"),
            (&fixed, "1.3.2-rc.3", "good"),
        ] {
            let path = dir.join(format!("FClient-{version}.jar"));
            let info = serde_json::json!({"id": "fclient", "version": version}).to_string();
            jar_with(&path, &[("fabric.mod.json", info.as_bytes()), ("payload", payload.as_bytes())]);
            sign(&path, BETA.signed_as);
        }
        assert!(run(&original).unwrap().note.is_none());
        assert!(run(&broken).unwrap().note.is_none());
        assert!(run(&original).unwrap().note.unwrap().contains("older"));
        assert_eq!(installed_version(&mods).as_deref(), Some("1.3.2-rc.2"));
        assert!(run(&fixed).unwrap().note.is_none());
        assert!(run(&broken).unwrap().note.unwrap().contains("older"));
        let name = "FClient-1.3.2-rc.3.jar";
        assert_eq!(Installed::load(&game).unwrap().sha256, sha(&fixed.join(name)));
        assert_eq!(sha(&mods.join(name)), sha(&fixed.join(name)));
        assert_eq!(all_installed(&mods, "fclient").len(), 1);
    }

    #[test]
    fn the_newest_signed_beta_next_to_the_launcher_is_chosen() {
        let dir = temp_dir("candidate");
        let find = || candidate::find(&dir, &BETA, &test_key()).map(|c| c.map(|c| c.asset.name));
        assert_eq!(find().unwrap(), None);
        fixture(&dir, "FClient-9.0.0.jar", "fclient"); // An unsigned download of the player.
        assert_eq!(find().unwrap(), None);
        for version in ["1.4.0-rc.9", "1.4.0-rc.10", "1.4.0-rc.2"] { signed(&dir, version, BETA.signed_as); }
        assert_eq!(find().unwrap().as_deref(), Some("FClient-1.4.0-rc.10.jar"));
        fs::write(dir.join("FClient-1.4.0-rc.10.jar"), b"cut off").unwrap();
        assert_eq!(find().unwrap().as_deref(), Some("FClient-1.4.0-rc.9.jar"));
    }

    #[test]
    fn invalid_beta_builds_are_refused() {
        let refused = |name: &str, make: &dyn Fn(&Path)| {
            let dir = temp_dir(name);
            make(&dir);
            candidate::find(&dir, &BETA, &test_key()).unwrap_err()
        };
        assert!(refused("stable-key-text", &|d| { signed(d, "1.4.0", STABLE.signed_as); }).contains("isn't a signed FClient Beta"));
        refused("short-signature", &|d| { signed(d, "1.4.0", BETA.signed_as); fs::write(d.join("FClient-1.4.0.jar.sig"), [0; 63]).unwrap(); });
        refused("long-signature", &|d| {
            let sig = PathBuf::from(format!("{}.sig", signed(d, "1.4.0", BETA.signed_as).display()));
            fs::write(&sig, [fs::read(&sig).unwrap(), vec![0]].concat()).unwrap();
        });
        refused("renamed", &|d| {
            signed(d, "1.4.0", BETA.signed_as);
            for end in ["", ".sig"] { fs::rename(d.join(format!("FClient-1.4.0.jar{end}")), d.join(format!("FClient-1.5.0.jar{end}"))).unwrap(); }
        });
        assert!(refused("other-version-inside", &|d| {
            fixture(d, "FClient-1.4.0.jar", "fclient");
            fs::rename(d.join("FClient-1.4.0.jar"), d.join("FClient-1.5.0.jar")).unwrap();
            sign(&d.join("FClient-1.5.0.jar"), BETA.signed_as);
        }).contains("another version"));
        // And a beta signature is worth nothing in the public launcher.
        let dir = temp_dir("beta-in-stable");
        signed(&dir, "1.4.0", BETA.signed_as);
        assert!(candidate::find(&dir, &STABLE, &test_key()).is_err());
    }

    #[test]
    fn declared_release_requires_exact_identity_and_version_text() {
        let (_, mods) = game("exact-name");
        let jar = mods.join("FClient-1.4.0.jar");
        jar_with(&jar, &[("fabric.mod.json", br#"{"id":"other","version":"1.4.0"}"#)]);
        assert!(named_as_declared(&jar).is_err());
        jar_with(&jar, &[("fabric.mod.json", br#"{"id":"fclient","version":"1.4"}"#)]);
        assert!(named_as_declared(&jar).is_err());
        jar_with(&jar, &[("fabric.mod.json", br#"{"id":"fclient","version":"1.4.0"}"#)]);
        named_as_declared(&jar).unwrap();
    }

    #[test]
    fn beta_rejects_a_damaged_or_wrong_channel_record_even_when_the_zip_is_present() {
        let (game, mods) = game("beta-damaged-record");
        let from = temp_dir("beta-zip");
        let empty = temp_dir("beta-shortcut");
        signed(&from, "1.4.0-rc.3", BETA.signed_as);
        let run = |dir: &Path| install_candidate(&BETA, &test_key(), dir, &game, &mods, Some("1.4.0-rc.1"), &|_| {});
        fs::write(game.join("release.json"), "{").unwrap();
        let before = tree(&game);
        assert!(run(&from).is_err());
        assert_eq!(tree(&game), before);
        let stable = signed(&mods, "1.4.0", STABLE.signed_as);
        Installed { name: file_name(&stable), sha256: sha(&stable) }.save(&game).unwrap();
        for dir in [&empty, &from] {
            let before = tree(&game);
            assert!(run(dir).is_err());
            assert_eq!(tree(&game), before);
        }
    }

    #[test]
    fn failed_beta_copy_requires_a_recorded_build_above_the_floor() {
        let (game, mods) = game("beta-failed-copy");
        let from = temp_dir("beta-copy-zip");
        let next = signed(&from, "1.4.0-rc.3", BETA.signed_as);
        let old = "FClient-1.4.0-rc.1.jar";
        fixture(&mods, old, "fclient");
        // Block just the staged copy. The old file is still readable.
        fs::create_dir(mods.join(format!("{}.part", file_name(&next)))).unwrap();
        let run = |floor| install_candidate(&BETA, &test_key(), &from, &game, &mods, Some(floor), &|_| {});
        assert!(run("1.4.0-rc.1").is_err(), "a loose JAR cannot be used after a copy error");
        Installed { name: old.into(), sha256: sha(&mods.join(old)) }.save(&game).unwrap();
        let before = tree(&game);
        assert!(run("1.4.0-rc.2").is_err());
        assert!(run("1.4.0-rc.1").unwrap().note.unwrap().contains("wasn't installed"));
        assert_eq!(tree(&game), before);
    }

    #[test]
    fn beta_start_menu_requires_the_recorded_release_and_floor() {
        let (game, mods) = game("beta-start-menu");
        let empty = temp_dir("beta-no-original");
        let restart = |floor| install_candidate(&BETA, &test_key(), &empty, &game, &mods, Some(floor), &|_| {});
        let loose = signed(&mods, "1.4.0-rc.3", BETA.signed_as);
        assert!(restart("1.4.0-rc.2").is_err(), "a loose JAR has no install record");
        Installed { name: file_name(&loose), sha256: sha(&loose) }.save(&game).unwrap();
        assert!(restart("1.4.0-rc.4").is_err(), "older than this launcher supports");
        assert!(restart("1.4.0-rc.3").is_ok());
        fs::write(&loose, b"broken").unwrap();
        fixture(&mods, "FClient-9.0.0.jar", "fclient");
        assert!(restart("1.4.0-rc.3").is_err(), "another loose JAR cannot replace the recorded one");
    }

    #[test]
    fn beta_installs_updates_and_restarts_without_the_zip() {
        let (game, mods) = game("beta-flow");
        let run = |from: &Path| install_candidate(&BETA, &test_key(), from, &game, &mods, None, &|_| {});
        let empty = temp_dir("beta-empty");
        assert!(run(&empty).err().unwrap().contains("Extract the whole ZIP"));
        let first = temp_dir("beta-first æ 田中");
        signed(&first, "1.4.0-rc.1", BETA.signed_as);
        assert!(run(&first).unwrap().note.is_none());
        assert_eq!(installed_version(&mods).as_deref(), Some("1.4.0-rc.1"));
        assert!(run(&empty).unwrap().note.is_none(), "opened from the Start menu");
        let second = temp_dir("beta-second");
        signed(&second, "1.4.0-rc.2", BETA.signed_as);
        run(&second).unwrap();
        assert_eq!(Installed::load(&game).unwrap().name, "FClient-1.4.0-rc.2.jar");
        // The old ZIP can't take the tester back, and a changed one with the same number is refused.
        assert!(run(&first).unwrap().note.unwrap().contains("older"));
        fs::write(second.join("extra"), b"x").unwrap();
        jar_with(&second.join("FClient-1.4.0-rc.2.jar"), &[("fabric.mod.json", br#"{"id":"fclient","version":"1.4.0-rc.2"}"#), ("changed", b"1")]);
        sign(&second.join("FClient-1.4.0-rc.2.jar"), BETA.signed_as);
        assert!(run(&second).unwrap().note.unwrap().contains("without a new version number"));
        assert_eq!(installed_version(&mods).as_deref(), Some("1.4.0-rc.2"));
        assert_eq!(all_installed(&mods, "fclient").len(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_or_changed_beta_file_leaves_the_old_one() {
        use std::os::windows::fs::OpenOptionsExt;
        let (game, mods) = game("beta-locked");
        let dir = temp_dir("beta-locked-from");
        signed(&dir, "1.4.0-rc.1", BETA.signed_as);
        let run = || install_candidate(&BETA, &test_key(), &dir, &game, &mods, None, &|_| {});
        run().unwrap();
        signed(&dir, "1.4.0-rc.2", BETA.signed_as);
        // The game has the installed jar open.
        let playing = fs::OpenOptions::new().read(true).share_mode(1).open(mods.join("FClient-1.4.0-rc.1.jar")).unwrap();
        assert!(run().err().unwrap().contains("still running"));
        assert_eq!(all_installed(&mods, "fclient").len(), 1);
        drop(playing);
        let mut found = candidate::find(&dir, &BETA, &test_key()).unwrap().unwrap();
        found.asset.sha256 = Some("0".repeat(64)); // Changed between the check and the copy.
        assert!(candidate::copy(&found, &mods.join("x.jar")).is_err());
        assert!(!mods.join("x.jar").exists() && !mods.join("x.jar.part").exists());
        run().unwrap();
        assert_eq!(installed_version(&mods).as_deref(), Some("1.4.0-rc.2"));
    }

    fn tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut found = std::collections::BTreeMap::new();
        let mut open = vec![root.to_path_buf()];
        while let Some(dir) = open.pop() {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                if entry.path().is_dir() { open.push(entry.path()); } else { found.insert(entry.path(), fs::read(entry.path()).unwrap()); }
            }
        }
        found
    }

    #[test]
    fn stable_and_beta_live_next_to_each_other() {
        let minecraft = temp_dir("both-channels");
        let preview = minecraft.join("fclient");
        fs::create_dir_all(preview.join("mods")).unwrap();
        fixture(&preview.join("mods"), "FClient-1.3.2-beta.1.jar", "fclient");
        let original = tree(&preview);
        fs::write(minecraft.join("launcher_profiles.json"), r#"{"profiles":{"fclient":{"name":"My preview"}}}"#).unwrap();
        let play = |channel: &'static Channel, version: &'static str| install_official(&minecraft, channel, 6, &|_| {}, |_| Ok(()), || Ok(()), |mods| {
            fixture(mods, &format!("FClient-{version}.jar"), "fclient");
            keep_only(mods, "FClient", &format!("FClient-{version}.jar"), true)?;
            Ok(Client { offline: false, note: None })
        }).unwrap();
        fs::write(minecraft.join("servers.dat"), b"vanilla").unwrap();
        play(&STABLE, "1.3.2");
        let stable = minecraft.join(STABLE.folder);
        fs::create_dir_all(stable.join("config/fellesvisuals/capes")).unwrap();
        fs::create_dir_all(stable.join("config/fclient")).unwrap();
        fs::create_dir_all(stable.join("saves/World")).unwrap();
        for (file, text) in [("options.txt", "fov:0.5"), ("servers.dat", "mine"), ("config/fellesvisuals.json", "{\"a\":1}"),
            ("config/fclient/modules.json", "{}"), ("config/fclient/friends.json", "{}"), ("config/fellesvisuals/cosmetic-sync.json", "{}"),
            ("config/fellesvisuals/radio.json", "{\"accessToken\":\"x\"}"), ("config/fellesvisuals/capes/a.png", "x"), ("saves/World/level.dat", "x")] {
            fs::write(stable.join(file), text).unwrap();
        }
        let before = tree(&stable);
        play(&BETA, "1.4.0-rc.1");
        let beta = minecraft.join(BETA.folder);
        assert_eq!(fs::read(beta.join("options.txt")).unwrap(), b"fov:0.5");
        assert_eq!(fs::read(beta.join("servers.dat")).unwrap(), b"mine");
        assert!(beta.join("config/fellesvisuals.json").is_file() && beta.join("config/fclient/modules.json").is_file());
        for private in ["config/fclient/friends.json", "config/fellesvisuals/cosmetic-sync.json", "config/fellesvisuals/radio.json", "saves"] {
            assert!(!beta.join(private).exists(), "{private}");
        }
        // Later changes in the beta stay in the beta, and nothing is copied twice.
        fs::write(beta.join("options.txt"), b"fov:1").unwrap();
        fs::remove_file(beta.join("config/fellesvisuals.json")).unwrap();
        play(&BETA, "1.4.0-rc.2");
        assert_eq!(fs::read(beta.join("options.txt")).unwrap(), b"fov:1");
        assert!(!beta.join("config/fellesvisuals.json").exists());
        assert_eq!(tree(&stable), before, "the stable folder is only read");
        let list: serde_json::Value = serde_json::from_str(&fs::read_to_string(minecraft.join("launcher_profiles.json")).unwrap()).unwrap();
        assert_eq!(list["profiles"]["fclient"]["name"], "My preview");
        assert_eq!(tree(&preview), original);
        let dir = |key: &str| PathBuf::from(list["profiles"][key]["gameDir"].as_str().unwrap());
        assert_eq!((dir(STABLE.profile_key), dir(BETA.profile_key)), (stable.clone(), beta.clone()));
        play(&STABLE, "1.3.3");
        assert_eq!(fs::read(stable.join("options.txt")).unwrap(), b"fov:0.5");
        assert_eq!(installed_version(&beta.join("mods")).as_deref(), Some("1.4.0-rc.2"));
    }

    /// The states a killed launcher or a power cut can leave, each followed by a start without and with the update.
    #[test]
    fn an_update_that_was_cut_off_recovers_on_the_next_start() {
        for state in ["half download", "both jars", "new jar only", "record behind"] {
            for online in [false, true] {
                let (game, mods) = game("cut-off");
                let (old, new) = (mods.join("FClient-1.3.0.jar"), mods.join("FClient-1.4.0.jar"));
                fixture(&mods, "FClient-1.3.0.jar", "fclient");
                fixture(&game, "FClient-1.4.0.jar", "fclient");
                let ready = game.join("FClient-1.4.0.jar");
                let record = Installed { name: file_name(&old), sha256: sha(&old) };
                record.save(&game).unwrap();
                match state {
                    "half download" => fs::write(mods.join("FClient-1.4.0.jar.part"), &fs::read(&ready).unwrap()[..40]).unwrap(),
                    "both jars" => { fs::copy(&ready, &new).unwrap(); }
                    _ => { fs::copy(&ready, &new).unwrap(); set_aside(&mods, &old).unwrap(); }
                }
                remove_leftovers(&mods);
                assert!(!mods.join("FClient-1.4.0.jar.part").exists());
                let (asset, ..) = published("1.4.0", &sha(&ready));
                let release = if online { Release::Install(asset) } else { Release::Keep { offline: true, reason: OFFLINE.into() } };
                let result = apply(release, Some(&record), &game, &mods, |_, to| fs::copy(&ready, to).map(|_| ()).map_err(|e| e.to_string()));
                if !online && (!old.exists() || (state == "both jars" && !CHANNEL.beta && release::PUBLIC_KEY.is_some())) {
                    // A file with no matching release record cannot be authenticated offline.
                    assert!(result.is_err());
                    assert_eq!(Installed::load(&game).unwrap(), record);
                    continue;
                }
                result.unwrap();
                let expected = if online || !matches!(state, "half download" | "both jars") { "1.4.0" } else { "1.3.0" };
                assert_eq!(installed_version(&mods).as_deref(), Some(expected), "{state}, online: {online}");
                assert_eq!(all_installed(&mods, "fclient").len(), 1, "{state}");
                assert_eq!(Installed::load(&game).unwrap().name, if online { "FClient-1.4.0.jar" } else { "FClient-1.3.0.jar" });
            }
        }
    }

    #[test]
    fn offline_play_prefers_the_recorded_release_over_a_stray_jar() {
        let (game, mods) = game("stray");
        fixture(&mods, "FClient-1.4.0.jar", "fclient");
        let record = Installed { name: "FClient-1.4.0.jar".into(), sha256: sha(&mods.join("FClient-1.4.0.jar")) };
        std::thread::sleep(std::time::Duration::from_millis(30));
        fixture(&mods, "FClient-1.1.0.jar", "fclient"); // Copied in later, so it is the newest file.
        let keep = || Release::Keep { offline: true, reason: OFFLINE.into() };
        record.save(&game).unwrap();
        let before = tree(&mods);
        let result = apply(keep(), Some(&record), &game, &mods, |_, _| unreachable!());
        if !CHANNEL.beta && release::PUBLIC_KEY.is_some() {
            assert!(result.is_err());
            assert_eq!(tree(&mods), before);
            return;
        }
        result.unwrap();
        assert_eq!(installed_version(&mods).as_deref(), Some("1.4.0"));
        assert!(mods.join(BACKUPS).join("FClient-1.1.0.jar.old").exists());
    }

    #[test]
    fn a_jar_that_is_another_version_than_its_name_is_undone() {
        let (game, mods) = game("mislabelled");
        fixture(&mods, "FClient-1.4.0.jar", "fclient");
        let name = "FClient-1.4.0.jar";
        let record = Installed { name: name.into(), sha256: sha(&mods.join(name)) };
        record.save(&game).unwrap();
        let before = fs::read(mods.join("FClient-1.4.0.jar")).unwrap();
        jar_with(&game.join("next.jar"), &[("fabric.mod.json", br#"{"id":"fclient","version":"1.3.9"}"#)]);
        for version in ["1.4.0", "1.5.0"] {
            let (asset, ..) = published(version, &sha(&game.join("next.jar")));
            let result = apply(Release::Install(asset), Some(&record), &game, &mods, |_, to| fs::copy(game.join("next.jar"), to).map(|_| ()).map_err(|e| e.to_string()));
            match result {
                Ok(client) => assert!(client.note.unwrap().contains("another version")),
                Err(e) => assert!(version == "1.4.0" && e.contains("another version"), "{e}"),
            }
            assert_eq!(fs::read(mods.join("FClient-1.4.0.jar")).unwrap(), before);
            assert_eq!(all_installed(&mods, "fclient").len(), 1);
        }
        assert_eq!(Installed::load(&game).as_ref(), Some(&record));
    }

    #[test]
    fn only_a_missing_connection_is_called_offline() {
        let (game, mods) = game("server-error");
        fixture(&mods, "FClient-1.4.0.jar", "fclient");
        let name = "FClient-1.4.0.jar";
        let record = Installed { name: name.into(), sha256: sha(&mods.join(name)) };
        record.save(&game).unwrap();
        let note = |reason: &str| apply(Release::Keep { offline: true, reason: reason.into() }, Some(&record), &game, &mods, |_, _| unreachable!()).unwrap().note.unwrap();
        assert!(note(OFFLINE).contains("seem to be offline"));
        let limited = note("the server answered 403");
        assert!(limited.contains("403") && !limited.contains("offline"), "{limited}");
    }

    #[test]
    fn leftovers_of_other_programs_are_not_touched() {
        let mods = temp_dir("leftovers");
        for name in ["FClient-1.jar.part", "sodium-fabric-1.jar.part", "theirs.jar.part", "FClient-1.jar", "fclient-notes.part"] { fs::write(mods.join(name), b"x").unwrap(); }
        remove_leftovers(&mods);
        assert_eq!(fs::read_dir(&mods).unwrap().count(), 3);
        assert!(mods.join("theirs.jar.part").exists() && mods.join("FClient-1.jar").exists() && mods.join("fclient-notes.part").exists());
    }

    #[test]
    fn offline_play_keeps_the_recorded_release_even_after_a_rename() {
        let (_, mods) = game("offline-record");
        let original = mods.join("FClient-1.4.0.jar");
        jar_with(&original, &[("fabric.mod.json", br#"{"id":"fclient","version":"1.4.0"}"#)]);
        let record = Installed { name: file_name(&original), sha256: sha(&original) };
        for path in [&original, &mods.join("renamed.jar")] {
            if path != &original { fs::rename(&original, path).unwrap(); }
            jar_with(&mods.join("extra.jar"), &[("fabric.mod.json", br#"{"id":"fclient","version":"2.0.0"}"#)]);
            use_installed(&mods, Some(&record), OFFLINE).unwrap();
            assert_eq!(sha(path), record.sha256);
            assert!(!mods.join("extra.jar").exists());
        }
        jar_with(&mods.join("renamed.jar"), &[("fabric.mod.json", br#"{"id":"fclient","version":"1.0.0"}"#)]);
        assert!(use_installed(&mods, Some(&record), OFFLINE).unwrap_err().contains("damaged"));
        assert!(mods.join("renamed.jar").is_file());
    }

    #[test]
    fn failed_repairs_cannot_fall_back_while_a_bad_jar_is_active() {
        let (game, mods) = game("bad-fallback");
        let (asset, ..) = published("1.4.0", &"a".repeat(64));
        fs::write(mods.join(&asset.name), b"corrupt").unwrap();
        fixture(&mods, "old.jar", "fclient");
        let result = apply(Release::Install(asset), None, &game, &mods, |_, _| Err(OFFLINE.into()));
        assert!(result.is_err());
        assert!(mods.join("old.jar").is_file() && Installed::load(&game).is_none());
        let api = Asset { name: "api.jar".into(), url: String::new(), sha256: None, sha512: Some("00".into()) };
        fs::write(mods.join(&api.name), b"corrupt").unwrap();
        fixture(&mods, "older.jar", "fabric-api");
        assert!(place_mod(Ok(Some(api)), &mods, "fabric-api", "Fabric API", |_, _| Err(OFFLINE.into())).is_err());
        assert!(mods.join("older.jar").is_file());
        assert_eq!(fs::read(mods.join("api.jar")).unwrap(), b"corrupt");
    }

    #[test]
    fn setup_checks_the_source_before_it_can_interrupt_the_player() {
        let (game, mods) = game("source-check");
        let local = game.join("FClient-dev.jar");
        assert!(check_source(None, false, None).is_err());
        assert!(check_source(Some(&mods), false, None).unwrap_err().contains("FCLIENT_LOCAL_JAR"));
        assert!(check_source(Some(&mods), false, Some(&local)).is_err());
        assert!(check_source(Some(&mods), true, None).is_ok());
        fixture(&game, "FClient-dev.jar", "fclient");
        assert!(check_source(None, true, Some(&local)).is_err());
        assert!(check_source(None, false, Some(&local)).is_ok());
        assert!(check_source(Some(&mods), false, Some(&local)).is_ok());
        assert_eq!(fs::read_dir(&mods).unwrap().count(), 0);
        fixture(&mods, "FClient-dev.jar", "sodium");
        assert!(check_source(Some(&mods), false, Some(&local)).is_err());
        assert!(check_source(Some(&mods), false, None).is_err());
        fixture(&mods, "renamed.jar", "fclient");
        assert!(check_source(Some(&mods), false, None).is_ok());
        assert!(check_source(None, false, None).is_err(), "new profile cannot reuse staging");
        assert_eq!(fs::read_dir(&mods).unwrap().count(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn same_name_local_update_restores_the_original_when_a_duplicate_is_locked() {
        use std::os::windows::fs::OpenOptionsExt;
        let (game, mods) = game("local-locked-duplicate");
        fixture(&mods, "dev.jar", "fclient");
        fixture(&mods, "other.jar", "fclient");
        let local = game.join("dev.jar");
        jar_with(&local, &[("fabric.mod.json", br#"{"id":"fclient","version":"2.0.0"}"#)]);
        let before = tree(&mods);
        let _lock = fs::OpenOptions::new().read(true).share_mode(1).open(mods.join("other.jar")).unwrap();
        assert!(install_local(&mods, &local, &|_| {}).is_err());
        assert_eq!(tree(&mods), before);
    }

    #[test]
    fn repeated_local_installs_keep_real_backups_and_still_remove_duplicates() {
        let (game, mods) = game("repeat");
        let name = "FClient-test.jar";
        fixture(&game, name, "fclient");
        let local = game.join(name);
        install_local(&mods, &local, &|_| {}).unwrap();
        install_local(&mods, &local, &|_| {}).unwrap();
        assert!(!mods.join(BACKUPS).exists());
        fixture(&mods, "other.jar", "fclient");
        install_local(&mods, &local, &|_| {}).unwrap();
        assert!(mods.join(BACKUPS).join("other.jar.old").is_file());
        let old = sha(&mods.join(name));
        jar_with(&local, &[("fabric.mod.json", br#"{"id":"fclient","version":"2"}"#)]);
        install_local(&mods, &local, &|_| {}).unwrap();
        assert_eq!(installed_version(&mods).as_deref(), Some("2"));
        assert_eq!(sha(&mods.join(BACKUPS).join(format!("{name}.old"))), old);
        assert_eq!(fs::read_dir(mods.join(BACKUPS)).unwrap().count(), 2);
        // Same length, different contents. Never decide freshness from the file size alone.
        fs::write(game.join("a"), b"abcd").unwrap();
        fs::write(game.join("b"), b"abce").unwrap();
        assert!(!same_contents(&game.join("a"), &game.join("b")).unwrap());
    }

    #[test]
    fn broken_store_list_fails_before_closing_or_installing() {
        let mc = temp_dir("preflight-store");
        let game = mc.join(STABLE.folder);
        let path = mc.join("launcher_profiles_microsoft_store.json");
        fs::write(&path, "broken").unwrap();
        let result = install_official(&mc, &STABLE, 4, &|_| {}, |_| Ok(()),
            || panic!("closed a running launcher"), |_| panic!("started installing"));
        assert!(result.err().unwrap().contains("launcher_profiles_microsoft_store.json"));
        assert_eq!(fs::read_to_string(path).unwrap(), "broken");
        assert!(!game.exists() && !mc.join("versions").exists());
    }

    #[test]
    fn memory_save_failure_preserves_success_and_the_existing_note() {
        let mc = temp_dir("unsaved-memory");
        let game = mc.join(STABLE.folder);
        fs::create_dir_all(game.join("launcher.json")).unwrap();
        let client = install_official(&mc, &STABLE, 6, &|_| {}, |_| Ok(()), || Ok(()),
            |_| Ok(Client { offline: true, note: Some(OFFLINE.into()) })).unwrap();
        let note = client.note.unwrap();
        assert!(note.contains(OFFLINE) && note.contains("couldn't save"), "{note}");
        assert!(fs::read_to_string(mc.join("launcher_profiles.json")).unwrap().contains("-Xmx6G"));
    }

    #[test]
    fn isolated_official_install_and_repeat_preserve_existing_profiles_and_worlds() {
        let root = temp_dir("official-flow");
        let mc = root.join("Spel och världar").join(".minecraft");
        let game = mc.join(STABLE.folder);
        fs::create_dir_all(&mc).unwrap();
        let main = mc.join("launcher_profiles.json");
        let store = mc.join("launcher_profiles_microsoft_store.json");
        let original = r#"{"profiles":{"player":{"name":"Old profile"}},"settings":{"keepLauncherOpen":true}}"#;
        fs::write(&main, original).unwrap();
        fs::write(&store, original).unwrap();
        fs::write(mc.join("servers.dat"), b"sample server list").unwrap();
        let source = if let Some(path) = std::env::var_os("FCLIENT_REHEARSAL_JAR") {
            PathBuf::from(path)
        } else {
            fixture(&root, "FClient-1.jar", "fclient");
            root.join("FClient-1.jar")
        };
        let closes = std::cell::Cell::new(0);
        let install = |memory| install_official(&mc, &STABLE, memory, &|_| {},
            |mods| check_source(Some(mods), false, Some(&source)),
            || { closes.set(closes.get() + 1); Ok(()) },
            |mods| {
                install_local(mods, &source, &|_| {})?;
                for (id, var) in [("fabric-api", "FCLIENT_REHEARSAL_API"), ("sodium", "FCLIENT_REHEARSAL_SODIUM")] {
                    if let Some(path) = std::env::var_os(var) {
                        let input = PathBuf::from(path);
                        let to = mods.join(input.file_name().unwrap());
                        if !to.exists() { fs::copy(&input, &to).unwrap(); }
                        assert!(matches_mod(&to, id).unwrap() && same_contents(&input, &to).unwrap());
                    } else {
                        fixture(mods, &format!("{id}.jar"), id);
                    }
                }
                Ok(Client { offline: false, note: None })
            }).unwrap();
        install(4);
        assert_eq!(fs::read(game.join("servers.dat")).unwrap(), b"sample server list");
        let mods = game.join("mods");
        let version = config::version_id();
        let loader = mc.join("versions").join(&version);
        assert!(loader_json_valid(&loader.join(format!("{version}.json"))));
        assert!(loader.join(format!("{version}.jar")).exists());
        assert!(same_contents(&source, &mods.join(file_name(&source))).unwrap());
        assert_eq!(fs::read_dir(&mods).unwrap().count(), 3);
        let save = game.join("saves/Survival");
        fs::create_dir_all(&save).unwrap();
        fs::write(save.join("level.dat"), b"world marker").unwrap();
        fs::write(game.join("servers.dat"), b"custom servers").unwrap();
        fs::write(game.join("options.txt"), b"player options").unwrap();
        fixture(&mods, "personal.jar", "personal");
        install(8);
        assert_eq!(closes.get(), 4);
        assert_eq!(Settings::load(&game, 3).memory_gb, 8);
        for path in [main, store] {
            let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(json["profiles"]["player"]["name"], "Old profile");
            assert_eq!(json["settings"]["keepLauncherOpen"], true);
            assert_eq!(json["profiles"][STABLE.profile_key]["gameDir"], game.to_string_lossy().as_ref());
            assert_eq!(json["profiles"][STABLE.profile_key]["javaArgs"], config::java_args(8));
            assert_eq!(fs::read_to_string(format!("{}.fclient-backup", path.display())).unwrap(), original);
        }
        assert!(matches_mod(&mods.join("personal.jar"), "personal").unwrap());
        assert_eq!(fs::read(save.join("level.dat")).unwrap(), b"world marker");
        assert_eq!(fs::read(game.join("servers.dat")).unwrap(), b"custom servers");
        assert_eq!(fs::read(game.join("options.txt")).unwrap(), b"player options");
        assert!(!mods.join(BACKUPS).exists());
    }

    #[test]
    fn local_build_survives_an_interrupted_earlier_copy() {
        let (game, mods) = game("local");
        fixture(&game, "FClient-dev.jar", "fclient");
        fixture(&mods, "FClient-old.jar", "fclient");
        fs::write(mods.join(".fclient-local.tmp"), b"half").unwrap();
        install_local(&mods, &game.join("FClient-dev.jar"), &|_| {}).unwrap();
        assert_eq!(fs::read_dir(&mods).unwrap().count(), 2, "the jar and the backups");
        assert!(install_local(&mods, Path::new("FClient-dev.jar"), &|_| {}).is_err(), "relative");
        fixture(&game, "FClient-other.jar", "sodium");
        assert!(install_local(&mods, &game.join("FClient-other.jar"), &|_| {}).is_err(), "another mod");
        fixture(&mods, "FClient-taken.jar", "sodium");
        fixture(&game, "FClient-taken.jar", "fclient");
        assert!(install_local(&mods, &game.join("FClient-taken.jar"), &|_| {}).is_err(), "someone else's file");
    }

    #[test]
    fn keep_only_drops_a_fresh_file_that_is_another_mod() {
        let mods = temp_dir("keep-wrong");
        fixture(&mods, "FClient-old.jar", "fclient");
        fixture(&mods, "FClient-new.jar", "something-else");
        assert!(keep_only(&mods, "FClient", "FClient-new.jar", true).is_err());
        assert!(!mods.join("FClient-new.jar").exists() && mods.join("FClient-old.jar").exists());
    }

    #[test]
    fn verify_file_checks_hashes() {
        let dir = temp_dir("verify");
        let f = dir.join("a.jar");
        fs::write(&f, b"abc").unwrap();
        let sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sha512 = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";
        assert!(verify_file(&f, Some(sha256), None).is_ok());
        assert!(verify_file(&f, None, Some(sha512)).is_ok());
        assert!(verify_file(&f, Some(&sha256.to_uppercase()), None).is_ok());
        assert!(verify_file(&f, Some("00"), None).is_err());
        assert!(verify_file(&f, None, Some("00")).is_err());
        assert!(verify_file(&f, None, None).is_err());
    }

    #[test]
    fn installed_version_from_file_name() {
        let mods = temp_dir("installed");
        assert_eq!(installed_version(&mods), None);
        fixture(&mods, "FClient-1.3.2-beta.1-rc.3.jar", "fclient");
        assert_eq!(installed_version(&mods).as_deref(), Some("1.3.2-beta.1-rc.3"));
    }

    #[test]
    fn profile_check_reads_mod_ids_before_making_changes() {
        let mods = temp_dir("preflight");
        check_profile(&mods.join("new")).unwrap();
        fixture(&mods, "Origins.jar", "unrelated");
        fixture(&mods, "backup.jar.disabled", "optifabric");
        fixture(&mods, ".hidden.jar", "feather");
        fixture(&mods, "graphics.jar", "sodium");
        check_profile(&mods).unwrap();
        fixture(&mods, "renamed.JAR", "origins");
        fixture(&mods, "chats.jar", "morechathistory");
        let err = check_profile(&mods).unwrap_err();
        assert!(err.contains("More Chat History, Origins") && !err.contains("Feather"));
        let target = Target::Folder { mods: mods.clone() };
        let result = run_other(&targets::Found { channel: &STABLE, ..Default::default() }, &target, &temp_dir("check-state"), 4, &|_| {},
            &|_, _| panic!("conflict reached the installer"), |_, _| unreachable!());
        assert_eq!(result.err().as_deref(), Some(err.as_str()));
        assert_eq!(fs::read_dir(&mods).unwrap().count(), 6);
    }

    #[test]
    fn renamed_jar_shows_its_fabric_version() {
        use std::io::Write;
        let mods = temp_dir("renamed");
        let mut jar = zip::ZipWriter::new(fs::File::create(mods.join("FClient-old.jar")).unwrap());
        jar.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
        jar.write_all(br#"{"id":"fclient","version":"1.3.2-beta.1+test"}"#).unwrap();
        jar.finish().unwrap();
        assert_eq!(installed_version(&mods).as_deref(), Some("1.3.2-beta.1+test"));
    }

    #[test]
    fn iso_utc_known_values() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(951_782_400_123), "2000-02-29T00:00:00.123Z");
        assert_eq!(iso_utc(1_700_000_000_000), "2023-11-14T22:13:20.000Z");
    }

    #[cfg(windows)]
    #[test]
    fn keep_only_locked_old_jar_drops_fresh_download() {
        use std::os::windows::fs::OpenOptionsExt;
        let mods = temp_dir("locked");
        fixture(&mods, "FClient-old.jar", "fclient");
        fixture(&mods, "FClient-new.jar", "fclient");
        // Like a running game: the old jar is open without delete sharing.
        let _lock = fs::OpenOptions::new().read(true).share_mode(0).open(mods.join("FClient-old.jar")).unwrap();
        let err = keep_only(&mods, "FClient", "FClient-new.jar", true).unwrap_err();
        assert!(err.contains("still running"), "{err}");
        assert!(!mods.join("FClient-new.jar").exists(), "fresh download should be dropped");
        assert!(mods.join("FClient-old.jar").exists());
    }

    #[test]
    fn keep_only_removes_old_copies() {
        let mods = temp_dir("keep-only");
        fixture(&mods, "fabric-api-1.jar", "fabric-api");
        fixture(&mods, "fabric-api-2.jar", "fabric-api");
        keep_only(&mods, "fabric-api", "fabric-api-2.jar", true).unwrap();
        assert!(!mods.join("fabric-api-1.jar").exists());
        assert!(mods.join("fabric-api-2.jar").exists());
    }

    #[test]
    fn exclusive_install_guard_releases_on_drop() {
        let dir = temp_dir("install-lock");
        let first = install_lock(&dir).unwrap();
        assert!(install_lock(&dir).is_err());
        drop(first);
        assert!(install_lock(&dir).is_ok());
    }

    /// Not a test of its own: other tests start this program again with it, to have a second launcher.
    #[test]
    fn replaced_jars_are_backed_up_and_never_loaded() {
        let mods = temp_dir("backup");
        fixture(&mods, "FClient-1.jar", "fclient");
        let first = fs::read(mods.join("FClient-1.jar")).unwrap();
        fixture(&mods, "FClient-2.jar", "fclient");
        fixture(&mods, "theirs.jar", "other");
        keep_only(&mods, "FClient", "FClient-2.jar", true).unwrap();
        assert_eq!(fs::read(mods.join(BACKUPS).join("FClient-1.jar.old")).unwrap(), first);
        assert!(mods.join("theirs.jar").exists());
        // The same name again, now replaced by a download.
        let path = mods.join("FClient-1.jar");
        fs::write(&path, b"damaged").unwrap();
        replacing(&mods, &path, || fs::write(&path, b"new").map_err(|e| e.to_string())).unwrap();
        assert_eq!(fs::read(mods.join(BACKUPS).join("FClient-1.jar.2.old")).unwrap(), b"damaged");
        replacing(&mods, &path, || Err("offline".into())).unwrap_err();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read_dir(mods.join(BACKUPS)).unwrap().count(), 2, "a failed download leaves no copy");
    }

    #[test]
    fn only_the_newest_backups_are_kept() {
        let mods = temp_dir("backup-limit");
        fs::create_dir(mods.join(BACKUPS)).unwrap();
        fs::write(mods.join(BACKUPS).join("notes.txt"), b"mine").unwrap();
        fs::write(mods.join(BACKUPS).join("settings.old"), b"mine").unwrap();
        for n in 0..MAX_BACKUPS + 3 {
            let jar = mods.join(format!("m{n}.jar"));
            fs::write(&jar, b"x").unwrap();
            mark_backup(&set_aside(&mods, &jar).unwrap());
            prune_backups(&mods);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(fs::read_dir(mods.join(BACKUPS)).unwrap().count(), MAX_BACKUPS + 2);
        assert!(!mods.join(BACKUPS).join("m0.jar.old").exists() && mods.join(BACKUPS).join("m12.jar.old").exists());
        assert!(mods.join(BACKUPS).join("notes.txt").exists());
        assert!(mods.join(BACKUPS).join("settings.old").exists());
        assert!(is_jar_backup(Path::new("renamed.JAR.2.old")));
        assert!(!is_jar_backup(Path::new("renamed.jar.notes.old")));
    }

    #[test]
    fn missing_folder_never_installs_to_new_profile_staging() {
        let state = temp_dir("vanished-destination");
        let target = Target::Folder { mods: state.join("gone") };
        let result = run_other(&targets::Found::default(), &target, &state, 6, &|_| {},
            &|_, _| panic!("should not install anywhere"), |_, _| unreachable!());
        assert!(result.is_err());
        assert!(!state.join("new-profile").exists());
    }

    /// The whole flow for the other launchers, without the network and without opening anything.
    #[test]
    fn other_launchers_are_filled_and_new_profiles_are_created() {
        let root = temp_dir("run-other");
        let state = root.join("state");
        let instances = root.join("instances");
        let profiles = root.join("profiles");
        let theirs = instances.join("Theirs");
        fs::create_dir_all(theirs.join("minecraft/mods")).unwrap();
        fs::create_dir_all(profiles.join("Fab/mods")).unwrap();
        let app = |root: &Path, id: &str| Some(targets::App { exe: None, root: root.into(),
            profiles: vec![targets::Profile { id: id.into(), name: format!("Display {id}"), blocked: None }] });
        let found = targets::Found { prism: app(&instances, "Theirs"), modrinth: app(&profiles, "Fab"), channel: &STABLE };
        let fill = |_: &Path, mods: &Path| {
            fixture(mods, "FClient-1.0.0.jar", "fclient");
            keep_only(mods, "FClient", "FClient-1.0.0.jar", true)?;
            Ok(Client { offline: false, note: None })
        };
        let run = |target: Target| run_other(&found, &target, &state, 6, &|_| {}, &fill, |_, _| unreachable!()).unwrap();

        fixture(&theirs.join("minecraft/mods"), "FClient-0.9.jar", "fclient");
        let prism = run(Target::Prism { instance: "Theirs".into() });
        assert_eq!(prism.version.unwrap().split("  ").next(), Some("1.0.0"));
        assert_eq!(prism.handoff, Handoff::Failed);
        assert_eq!(prism.next_step, "In Prism Launcher, select \"Display Theirs\" and click Launch.");
        assert!(theirs.join("minecraft/mods/FClient-1.0.0.jar").exists());
        assert!(theirs.join("minecraft/mods/fclient-backup/FClient-0.9.jar.old").exists());
        let modrinth = run(Target::Modrinth { profile: "Fab".into() });
        assert_eq!(modrinth.handoff, Handoff::Failed);
        assert_eq!(modrinth.next_step, "In the Modrinth App, select \"Display Fab\" and click Play.");
        assert!(modrinth.pack_folder.is_none());
        assert!(profiles.join("Fab/mods/FClient-1.0.0.jar").exists());
        let new_prism = run(Target::PrismNew);
        assert_eq!(new_prism.handoff, Handoff::Failed);
        assert!(new_prism.next_step.contains(STABLE.new_profile));
        assert!(instances.join(STABLE.new_profile).join("minecraft/mods/FClient-1.0.0.jar").exists());
        assert!(theirs.is_dir());
        let pack = run(Target::ModrinthNew);
        assert_eq!(pack.handoff, Handoff::Failed);
        assert_eq!(pack.pack_folder, Some(state.join("new-profile")));
        assert!(pack.next_step.contains("import") && pack.next_step.contains("FClient Preview (26.3).mrpack"));
        assert!(state.join("new-profile").join(format!("{}.mrpack", STABLE.new_profile)).is_file());
        assert_eq!(fs::read_dir(&profiles).unwrap().count(), 1, "the Modrinth App makes its own profile folder");
        let custom = root.join("any folder");
        fs::create_dir(&custom).unwrap();
        let folder = run(Target::Folder { mods: custom.clone() });
        assert_eq!(folder.handoff, Handoff::Manual);
        assert!(folder.next_step.contains("mods folder") && folder.next_step.contains(config::LOADER_VERSION));
        assert_eq!(fs::read_dir(&custom).unwrap().count(), 1);
        assert_eq!(fs::read_dir(state.join("installs")).unwrap().count(), 4, "one release record per place");
    }

    #[test]
    fn new_profiles_can_reopen_the_recorded_beta_without_the_original_zip() {
        for new in [Target::PrismNew, Target::ModrinthNew] {
            let root = temp_dir("new-profile-reopen");
            let state = root.join(BETA.state);
            let app = targets::App { exe: None, root: root.join("profiles"), profiles: vec![] };
            let mut found = targets::Found { modrinth: Some(app.clone()), prism: Some(app.clone()), channel: &BETA };
            let from = temp_dir("new-profile-zip");
            let jar = signed(&from, "1.4.0-rc.2", BETA.signed_as);
            let empty = temp_dir("new-profile-shortcut");
            let run = |found: &targets::Found, target: &Target, dir: &Path| run_other(found, target, &state, 4, &|_| {},
                &|record, mods| install_candidate(&BETA, &test_key(), dir, record, mods, Some("1.4.0-rc.1"), &|_| {}),
                |_, _| unreachable!());
            run(&found, &new, &from).unwrap();
            let id = BETA.new_profile;
            let info = targets::Profile { id: id.into(), name: id.into(), blocked: None };
            if new == Target::PrismNew {
                found.prism.as_mut().unwrap().profiles.push(info);
            } else {
                found.modrinth.as_mut().unwrap().profiles.push(info);
                let mods = app.root.join(id).join("mods");
                fs::create_dir_all(&mods).unwrap();
                // A matching display name and version are insufficient to register an import.
                let path = mods.join(file_name(&jar));
                jar_with(&path, &[("fabric.mod.json", br#"{"id":"fclient","version":"1.4.0-rc.2"}"#), ("changed", b"yes")]);
                assert!(run(&found, &found.settle(new.clone()), &empty).is_err());
                fs::copy(&jar, path).unwrap();
            }
            let actual = found.settle(new);
            let active = found.mods(&actual).unwrap();
            run(&found, &actual, &empty).unwrap();
            assert_eq!(sha(&active.join(file_name(&jar))), sha(&jar));
            // A newer per-profile record must survive even when the staged pack is older.
            let newer = signed(&from, "1.4.0-rc.3", BETA.signed_as);
            run(&found, &actual, &from).unwrap();
            run(&found, &actual, &empty).unwrap();
            assert_eq!(sha(&active.join(file_name(&newer))), sha(&newer));
        }
    }

    #[test]
    fn sending_a_beta_pack_does_not_confirm_import_or_lose_the_fallback_note() {
        let root = temp_dir("beta-pack");
        let app = targets::App { exe: Some(root.join("test.exe")), root: root.join("profiles"), profiles: vec![] };
        let found = targets::Found { modrinth: Some(app), prism: None, channel: &BETA };
        let state = root.join(BETA.state);
        let fill = |_: &Path, mods: &Path| {
            fixture(mods, "FClient-1.4.0-rc.2.jar", "fclient");
            Ok(Client { offline: false, note: Some("Kept the installed build.".into()) })
        };
        for requested in [false, true] {
            let done = run_other(&found, &Target::ModrinthNew, &state, 4, &|_| {}, &fill, |exe, file| {
                assert_eq!(exe, root.join("test.exe"));
                assert_eq!(file.unwrap(), state.join("new-profile/FClient Beta 26.3.mrpack"));
                requested
            }).unwrap();
            assert_eq!(done.handoff, if requested { Handoff::Requested } else { Handoff::Failed });
            assert_eq!(done.pack_folder, Some(state.join("new-profile")));
            assert_eq!(done.note.as_deref(), Some("Kept the installed build."));
            assert!(done.next_step.contains("import") && done.next_step.contains(BETA.new_profile) && done.next_step.contains("4 GB"));
            assert!(!root.join("profiles").exists());
        }
    }

    #[test]
    fn folder_errors_do_not_show_the_windows_account() {
        let dir = crate::testutil::temp_dir("private-lock");
        fs::create_dir(dir.join(".fclient-install.lock")).unwrap(); // A folder in the way of the lock file.
        let err = install_lock(&dir).unwrap_err();
        assert!(!err.contains(&dir.display().to_string()), "{err}");
    }

    #[test]
    #[ignore = "helper process for the lock tests"]
    fn lock_child() {
        let Some(dir) = std::env::var_os("FCLIENT_TEST_LOCK").map(PathBuf::from) else { return };
        if std::env::var_os("FCLIENT_TEST_HOLD").is_some() {
            let _guard = install_lock(&dir).unwrap();
            fs::write(dir.join("held"), []).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(60));
            return;
        }
        // Everyone fights for the lock; the owner file proves that nobody is inside twice.
        let (mut wins, start) = (0, std::time::Instant::now());
        while wins < 15 && start.elapsed().as_secs() < 30 {
            let Ok(_guard) = install_lock(&dir) else { std::thread::yield_now(); continue };
            let owner = dir.join("owner");
            fs::OpenOptions::new().create_new(true).write(true).open(&owner).expect("two launchers installing at once");
            std::thread::sleep(std::time::Duration::from_millis(1));
            fs::remove_file(&owner).unwrap();
            wins += 1;
        }
        assert_eq!(wins, 15);
    }

    fn second_launcher(dir: &Path, hold: bool) -> std::process::Child {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "install::tests::lock_child", "--ignored"]).env("FCLIENT_TEST_LOCK", dir)
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        if hold {
            command.env("FCLIENT_TEST_HOLD", "1");
        }
        command.spawn().unwrap()
    }

    #[test]
    fn a_second_launcher_waits_and_a_crashed_one_does_not_block() {
        let dir = temp_dir("lock-process");
        let mut other = second_launcher(&dir, true);
        for _ in 0..200 {
            if dir.join("held").exists() { break; }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let err = install_lock(&dir).unwrap_err();
        assert!(err.contains("another FClient launcher") || err.contains("Close other FClient launchers"), "{err}");
        other.kill().unwrap();
        other.wait().unwrap();
        // Windows lets go of the lock when the process ends, shortly after wait() returns.
        assert!((0..40).any(|_| { std::thread::sleep(std::time::Duration::from_millis(50)); install_lock(&dir).is_ok() }));
    }

    #[test]
    fn only_one_of_many_launchers_installs_at_a_time() {
        let dir = temp_dir("lock-race");
        let children: Vec<_> = (0..6).map(|_| second_launcher(&dir, false)).collect();
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        assert!(!dir.join("owner").exists());
    }

    #[test]
    fn a_lock_file_that_cannot_be_opened_is_explained() {
        let dir = temp_dir("lock-denied");
        fs::create_dir(dir.join(".fclient-install.lock")).unwrap();
        let err = install_lock(&dir).unwrap_err();
        assert!(err.contains("install folder") && !err.contains("Close other"), "{err}");
    }

    /// A jar with the given entries; a target after `->` makes the entry a symbolic link.
    fn jar_with(path: &Path, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        let mut jar = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, data) in entries {
            let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            if let Some((name, target)) = name.split_once("->") {
                jar.add_symlink(name, target, options).unwrap();
            } else {
                jar.start_file(*name, options).unwrap();
                jar.write_all(data).unwrap();
            }
        }
        jar.finish().unwrap();
    }

    #[test]
    fn hostile_archives_are_read_but_never_unpacked() {
        let root = temp_dir("zip-slip");
        let mods = root.join("game/mods");
        fs::create_dir_all(&mods).unwrap();
        let ok: &[u8] = br#"{"id":"fclient"}"#;
        jar_with(&mods.join("FClient-1.jar"), &[("../../evil.txt", b"x"), ("..\\..\\evil2.txt", b"x"), ("/evil3.txt", b"x"),
            ("C:/evil4.txt", b"x"), ("link->../../../outside", b""), ("fabric.mod.json", ok)]);
        assert!(matches_mod(&mods.join("FClient-1.jar"), "fclient").unwrap());
        keep_only(&mods, "FClient", "FClient-1.jar", true).unwrap();
        // The description itself as a link must not make us read another file.
        fs::write(mods.join("other.json"), ok).unwrap();
        jar_with(&mods.join("FClient-2.jar"), &[("fabric.mod.json->other.json", b"")]);
        assert!(!matches_mod(&mods.join("FClient-2.jar"), "fclient").unwrap());
        // Entries that only look like the description.
        jar_with(&mods.join("FClient-3.jar"), &[("../fabric.mod.json", ok), ("/fabric.mod.json", ok), ("x/fabric.mod.json", ok)]);
        assert!(!matches_mod(&mods.join("FClient-3.jar"), "fclient").unwrap());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert_eq!(fs::read_dir(root.join("game")).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&mods).unwrap().count(), 4);
    }

    #[test]
    fn linked_jars_are_not_treated_as_installed() {
        let root = temp_dir("symlink");
        fixture(&root, "real.jar", "fclient");
        let mods = root.join("mods");
        fs::create_dir(&mods).unwrap();
        // Windows only lets administrators and developer mode make links.
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(root.join("real.jar"), mods.join("FClient-1.jar")).is_err() {
            return;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("real.jar"), mods.join("FClient-1.jar")).unwrap();
        assert!(find_installed(&mods, "FClient").is_none());
        assert!(keep_only(&mods, "FClient", "FClient-1.jar", false).is_err());
        assert!(root.join("real.jar").exists());
    }

    #[test]
    fn descriptions_that_are_huge_or_nested_are_refused_quickly() {
        let mods = temp_dir("zip-bomb");
        let start = std::time::Instant::now();
        let bomb = [br#"{"id":"fclient","x":""#.to_vec(), vec![b'a'; 32 * 1024 * 1024], b"\"}".to_vec()].concat();
        for (i, data) in [bomb, vec![b'['; 500_000], b"{\"id\":7}".to_vec(), b"{\"id\":\"fclient\"".to_vec(), vec![], vec![0xff; 40]].iter().enumerate() {
            let path = mods.join(format!("FClient-{i}.jar"));
            jar_with(&path, &[("fabric.mod.json", data)]);
            assert!(!matches_mod(&path, "fclient").unwrap(), "{i}");
        }
        assert!(find_installed(&mods, "FClient").is_none());
        assert!(start.elapsed().as_secs() < 20);
    }

    #[test]
    fn cut_off_and_scrambled_jars_never_panic() {
        let mods = temp_dir("scrambled");
        fixture(&mods, "good.jar", "fclient");
        let good = fs::read(mods.join("good.jar")).unwrap();
        let path = mods.join("FClient-1.jar");
        for cut in 0..good.len() {
            fs::write(&path, &good[..cut]).unwrap();
            assert!(!matches_mod(&path, "fclient").unwrap(), "cut at {cut}");
        }
        // Every byte replaced by a few telling values. Any answer is fine, as long as there is one.
        for at in 0..good.len() {
            for value in [0x00, 0x7f, 0xff] {
                let mut bad = good.clone();
                bad[at] = value;
                fs::write(&path, &bad).unwrap();
                let _ = matches_mod(&path, "fclient");
            }
        }
    }

    #[test]
    fn a_download_with_the_wrong_contents_keeps_the_playable_copy() {
        let (game, mods) = game("wrong-contents");
        fixture(&mods, "FClient-1.3.0.jar", "fclient");
        let name = "FClient-1.3.0.jar";
        let record = Installed { name: name.into(), sha256: sha(&mods.join(name)) };
        record.save(&game).unwrap();
        fixture(&game, "sent.jar", "fclient");
        let (asset, ..) = published("1.4.0", &"a".repeat(64));
        // What the real download does with a file that isn't the signed one.
        let refuse = |asset: &Asset, _: &Path| verify_file(&game.join("sent.jar"), asset.sha256.as_deref(), None);
        let client = apply(Release::Install(asset), Some(&record), &game, &mods, refuse).unwrap();
        assert!(client.note.unwrap().contains("wasn't installed"));
        assert_eq!(installed_version(&mods).as_deref(), Some("1.3.0"));
        assert_eq!(Installed::load(&game).as_ref(), Some(&record));
    }

    #[test]
    fn updates_leave_an_unrelated_mod_with_the_same_name_untouched() {
        let (game, mods) = game("different-mod");
        let (asset, ..) = published("1.4.0", &"a".repeat(64));
        fixture(&mods, &asset.name, "something-else");
        let path = mods.join(&asset.name);
        let bytes = fs::read(&path).unwrap();
        let err = apply(Release::Install(asset.clone()), None, &game, &mods, |_, _| panic!("overwriting unrelated mod"));
        assert!(err.err().unwrap().contains(&asset.name));
        let err = place_mod(Ok(Some(asset)), &mods, "fabric-api", "Fabric API", |_, _| panic!("overwriting unrelated mod"));
        assert!(err.unwrap_err().contains("Another mod"));
        assert_eq!(fs::read(path).unwrap(), bytes);
        assert_eq!(fs::read_dir(mods).unwrap().count(), 1);
        assert!(Installed::load(&game).is_none());
    }

    #[test]
    fn a_wrong_mod_in_a_same_name_download_restores_the_installed_mod() {
        let mods = temp_dir("api-same-name");
        fixture(&mods, "api.jar", "fabric-api");
        let before = tree(&mods);
        let asset = Asset { name: "api.jar".into(), url: String::new(), sha256: None, sha512: Some("00".into()) };
        let result = place_mod(Ok(Some(asset)), &mods, "fabric-api", "Fabric API", |_, _| {
            fixture(&mods, "api.jar", "wrong-mod");
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(tree(&mods), before);
    }

    #[test]
    fn companion_mods_fall_back_to_the_installed_copy_offline() {
        let mods = temp_dir("companions");
        let place = |latest, download: &dyn Fn(&Path) -> Result<(), String>|
            place_mod(latest, &mods, "fabric-api", "Fabric API", |_, dest| download(dest));
        let offline = || Err(OFFLINE.to_string());
        let err = place(offline(), &|_| unreachable!()).unwrap_err();
        assert!(err.contains("Fabric API") && err.contains("offline"), "{err}");
        assert!(place(Ok(None), &|_| unreachable!()).unwrap_err().contains("isn't available yet"));

        fixture(&mods, "fabric-api-1.jar", "fabric-api");
        place(offline(), &|_| unreachable!()).unwrap();
        place(Ok(None), &|_| unreachable!()).unwrap();
        let asset = |name: &str, sha512: String| Asset { name: name.into(), url: String::new(), sha256: None, sha512: Some(sha512) };
        // The newer version is announced, but its download fails.
        place(Ok(Some(asset("fabric-api-2.jar", "00".into()))), &|_| Err("interrupted".into())).unwrap();
        assert!(mods.join("fabric-api-1.jar").exists());
        // A damaged file is no fallback for itself.
        let good = hex(&Sha512::digest(fs::read(mods.join("fabric-api-1.jar")).unwrap()));
        fs::write(mods.join("fabric-api-1.jar"), b"damaged").unwrap();
        assert!(place(Ok(Some(asset("fabric-api-1.jar", good.clone()))), &|_| Err("interrupted".into())).is_err());
        place(Ok(Some(asset("fabric-api-1.jar", good))), &|dest| { fixture(&mods, "fabric-api-1.jar", "fabric-api"); assert!(dest.exists()); Ok(()) }).unwrap();
        assert!(find_installed(&mods, "fabric-api").is_some());
    }

    #[test]
    fn companion_fallback_preserves_the_newest_version_and_backs_up_duplicates() {
        let mods = temp_dir("api-duplicates");
        let newest = mods.join("renamed.jar");
        jar_with(&newest, &[("fabric.mod.json", br#"{"id":"fabric-api","version":"0.170.0+26.3"}"#)]);
        fixture(&mods, "other.jar", "other");
        for latest in [Err(OFFLINE.into()), Ok(None), Ok(Some(Asset {
            name: "new.jar".into(), url: String::new(), sha256: None, sha512: Some("00".into()),
        }))] {
            jar_with(&mods.join("old.jar"), &[("fabric.mod.json", br#"{"id":"fabric-api","version":"0.99.0+26.3"}"#)]);
            place_mod(latest, &mods, "fabric-api", "Fabric API", |_, _| Err(OFFLINE.into())).unwrap();
            assert!(newest.is_file() && mods.join("other.jar").is_file());
            assert!(!mods.join("old.jar").exists());
        }
        assert_eq!(fs::read_dir(mods.join(BACKUPS)).unwrap().count(), 3);
    }

    #[test]
    fn bundled_loader_profile_is_the_expected_one() {
        let v: serde_json::Value = serde_json::from_str(LOADER_JSON).unwrap();
        assert_eq!(v["id"], config::version_id());
        assert_eq!(v["inheritsFrom"], MC_VERSION);
        assert_eq!(v["mainClass"], "net.fabricmc.loader.impl.launch.knot.KnotClient");
        let libraries = v["libraries"].as_array().unwrap();
        assert!(libraries.iter().all(|l| l["url"] == "https://maven.fabricmc.net/"));
        assert!(libraries.iter().any(|l| l["name"] == format!("net.fabricmc:fabric-loader:{}", config::LOADER_VERSION)));
    }

    #[test]
    fn loader_profile_ignores_only_the_timestamps() {
        let mut v: serde_json::Value = serde_json::from_str(LOADER_JSON).unwrap();
        // Fabric restamps the same profile daily, and its own installer writes yet another date.
        v["time"] = "2027-01-01T00:00:00+0000".into();
        v["releaseTime"] = "2027-01-01T00:00:00+0000".into();
        assert!(same_loader(&v));
        for (key, bad) in [("mainClass", serde_json::json!("evil.Main")), ("libraries", serde_json::json!([])),
            ("id", serde_json::json!("fabric-loader-0.19.0-26.3")), ("extra", serde_json::json!(1))] {
            let mut changed = v.clone();
            changed[key] = bad;
            assert!(!same_loader(&changed), "{key}");
        }
        assert!(!same_loader(&serde_json::json!(null)));
    }

    #[test]
    fn loader_install_repairs_and_then_leaves_a_good_profile_alone() {
        let mc = temp_dir("loader");
        let id = config::version_id();
        let json = mc.join("versions").join(&id).join(format!("{id}.json"));
        install_loader(&mc, &|_| {}).unwrap();
        assert!(loader_json_valid(&json) && json.with_extension("jar").is_file());
        for bad in ["", "{\"id\": \"fabric-lo", "{\"id\": \"fabric-loader-0.20.1-26.3\", \"libraries\": []}"] {
            fs::write(&json, bad).unwrap();
            install_loader(&mc, &|_| {}).unwrap();
            assert!(loader_json_valid(&json), "{bad}");
        }
        for cut in (0..LOADER_JSON.len() - 2).step_by(97) {
            fs::write(&json, &LOADER_JSON.as_bytes()[..cut]).unwrap();
            assert!(!loader_json_valid(&json), "cut at {cut}");
        }
        fs::write(&json, [0xff, 0x00, 0xfe]).unwrap();
        install_loader(&mc, &|_| {}).unwrap();
        install_loader(&mc, &|msg| panic!("nothing to do: {msg}")).unwrap();
        assert_eq!(fs::read_dir(json.parent().unwrap()).unwrap().count(), 2);
        let jar = json.with_extension("jar");
        fs::remove_file(&jar).unwrap();
        fs::create_dir(&jar).unwrap();
        assert!(install_loader(&mc, &|_| {}).unwrap_err().contains("Fabric Loader"));
        assert!(jar.is_dir());
        fs::remove_dir(&jar).unwrap();
        install_loader(&mc, &|_| {}).unwrap();
        assert!(jar.is_file());
        // Something that can't be replaced gives an explanation instead of a crash.
        for blocked in [&json, &json.with_extension("jar")] {
            fs::remove_file(blocked).unwrap();
            fs::create_dir_all(blocked.join("in the way")).unwrap();
        }
        let err = install_loader(&mc, &|_| {}).unwrap_err();
        assert!(err.contains("Fabric Loader"), "{err}");
    }

    #[test]
    fn remove_others_keep_ignores_case() {
        let mods = temp_dir("remove-case");
        fixture(&mods, "fclient-1.4.0.jar", "fclient");
        remove_others(&mods, "FClient", "FClient-1.4.0.jar", || Ok(())).unwrap();
        assert!(mods.join("fclient-1.4.0.jar").exists());
    }

    #[test]
    fn remove_others_keeps_new_and_other_mods() {
        let mods = temp_dir("remove");
        for f in ["FClient-old.jar", "fclient-older.jar", "FClient-new.jar", "sodium.jar", "FClient-notes.txt"] {
            fixture(&mods, f, if f == "sodium.jar" { "sodium" } else { "fclient" });
        }
        fixture(&mods, "renamed.jar", "fclient");
        fixture(&mods, "FClient-addon.jar", "addon");
        remove_others(&mods, "FClient", "FClient-new.jar", || Ok(())).unwrap();
        let mut left: Vec<String> = fs::read_dir(&mods).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["FClient-addon.jar", "FClient-new.jar", "FClient-notes.txt", "fclient-backup", "sodium.jar"]);
    }
}
