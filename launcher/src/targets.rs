//! Where FClient can be installed: the Minecraft Launcher, a Modrinth App or Prism Launcher profile, or any mods folder.
//! Other launchers' own files are only read. New profiles are made the way those launchers document: an .mrpack for the
//! Modrinth App and an instance folder for Prism.

use crate::config::{self, Channel, LOADER_VERSION, MC_VERSION};
#[cfg(any(windows, test))]
use crate::release::Version;
use crate::system;
#[cfg(windows)]
use crate::system::env_dir;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

/// Launchers that can't load FClient, shown so nobody has to wonder.
pub const UNSUPPORTED: [(&str, &str); 3] = [
    ("Lunar Client", "Limited (custom mixins)"),
    ("Badlion Client", "Not supported"),
    ("Feather Client", "Not supported"),
];

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    #[default]
    Official,
    Modrinth { profile: String },
    ModrinthNew,
    Prism { instance: String },
    PrismNew,
    Folder { mods: PathBuf },
}

/// A profile found in another launcher. `blocked` says why FClient can't go there.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub blocked: Option<String>,
}

#[derive(Debug, Clone)]
pub struct App {
    pub exe: Option<PathBuf>,
    /// The folder that holds one folder per profile.
    pub root: PathBuf,
    pub profiles: Vec<Profile>,
}

impl App {
    fn open_profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id && p.blocked.is_none())
    }

    /// The profile made by an earlier "new profile", so that the next install updates it.
    fn ours(&self, channel: &Channel) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == channel.new_profile && p.blocked.is_none())
    }
}

#[derive(Debug, Clone, Default)]
pub struct Found {
    pub channel: &'static Channel,
    pub modrinth: Option<App>,
    pub prism: Option<App>,
}

#[cfg(target_os = "macos")]
pub fn detect() -> Found { Found::default() }

#[cfg(windows)]
pub fn detect() -> Found {
    let Some(data) = env_dir("APPDATA") else { return Found::default() };
    let local = env_dir("LOCALAPPDATA");
    let find = |protocol: &str, usual: &str| {
        system::protocol_program(protocol).or_else(|| local.as_ref().map(|dir| dir.join(usual)).filter(|exe| exe.is_file()))
    };
    let channel = config::CHANNEL;
    Found {
        channel,
        modrinth: modrinth(channel, &data.join("ModrinthApp"), find("modrinth", r"Modrinth App\Modrinth App.exe")),
        prism: prism(channel, &data.join("PrismLauncher"), find("prismlauncher", r"Programs\PrismLauncher\prismlauncher.exe")),
    }
}

/// A name that is exactly one folder, so a profile list can't point anywhere else.
#[cfg(any(windows, test))]
fn single_folder(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(Component::Normal(part)), None) if part == name)
        && !name.contains([':', '\\']) && !name.ends_with(['.', ' '])
}

/// Keeps the channels apart: the beta only goes into profiles it made, and stable never into those.
#[cfg(any(windows, test))]
fn foreign(channel: &Channel, name: &str) -> Option<String> {
    if channel.beta && name != channel.new_profile {
        return Some("the beta makes its own profile".into());
    }
    (!channel.beta && name.eq_ignore_ascii_case(config::BETA.new_profile)).then(|| "belongs to the beta".into())
}

#[cfg(any(windows, test))]
fn blocked(minecraft: &str, loader: Option<&str>, version: Option<&str>) -> Option<String> {
    if minecraft != MC_VERSION {
        return Some(format!("Minecraft {minecraft}"));
    }
    match loader {
        Some(loader) if loader.eq_ignore_ascii_case("fabric") => {
            // FClient's own requirement. A version that can't be read, such as "latest", is left to Fabric to judge.
            let old = version.and_then(Version::parse).zip(Version::parse(LOADER_VERSION)).is_some_and(|(has, needs)| has < needs);
            old.then(|| format!("needs Fabric Loader {LOADER_VERSION}"))
        }
        Some(loader) if !loader.eq_ignore_ascii_case("vanilla") => Some(format!("{loader}, needs Fabric")),
        _ => Some("needs Fabric".into()),
    }
}

#[cfg(any(windows, test))]
fn modrinth(channel: &Channel, data: &Path, exe: Option<PathBuf>) -> Option<App> {
    let db = data.join("app.db");
    if !db.is_file() {
        return None;
    }
    let list = system::sqlite::rows(&db, "select custom_dir from settings");
    let custom = list.ok().and_then(|rows| rows.into_iter().next()?.into_iter().next()?);
    let root = custom.map(PathBuf::from).filter(|dir| dir.is_absolute()).unwrap_or_else(|| data.to_path_buf()).join("profiles");
    // The newer app keeps versions in a separate table, the older one in `profiles`.
    let rows = system::sqlite::rows(&db, "select i.path, i.name, s.game_version, s.loader, s.loader_version from instances i \
            left join instance_content_sets s on s.id = i.applied_content_set_id where i.install_stage = 'installed'")
        .or_else(|_| system::sqlite::rows(&db, "select path, name, game_version, mod_loader, mod_loader_version from profiles where install_stage = 'installed'"))
        .ok()?;
    let mut profiles: Vec<Profile> = rows.into_iter().filter_map(|row| {
        let [id, name, minecraft, loader, version] = <[Option<String>; 5]>::try_from(row).ok()?;
        let id = id.filter(|id| single_folder(id) && root.join(id).is_dir())?;
        let name = name.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| id.clone());
        let blocked = blocked(minecraft.as_deref().unwrap_or("unknown"), loader.as_deref(), version.as_deref()).or_else(|| foreign(channel, &name));
        Some(Profile { name, id, blocked })
    }).collect();
    sort(&mut profiles);
    Some(App { exe, root, profiles })
}

#[cfg(any(windows, test))]
fn sort(profiles: &mut [Profile]) {
    profiles.sort_by_key(|p| (p.blocked.is_some(), p.name.to_lowercase()));
}

/// One value from Prism's settings files.
#[cfg(any(windows, test))]
fn ini(text: &str, key: &str) -> Option<String> {
    text.trim_start_matches('\u{feff}').lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name.trim() == key).then(|| value.trim().trim_matches('"').to_string())
    })
}

#[cfg(any(windows, test))]
fn prism(channel: &Channel, data: &Path, exe: Option<PathBuf>) -> Option<App> {
    // An unreadable config may point to a custom instance folder. Don't guess its location.
    let settings = fs::read_to_string(data.join("prismlauncher.cfg")).ok()?;
    // Relative to Prism's own folder unless the player moved it. `join` handles both.
    let root = data.join(ini(&settings, "InstanceDir").filter(|dir| !dir.is_empty()).unwrap_or_else(|| "instances".into()));
    if !root.is_absolute() { return None; }
    let mut profiles: Vec<Profile> = fs::read_dir(&root).into_iter().flatten().flatten().filter_map(|entry| {
        let id = entry.file_name().into_string().ok()?;
        let name = fs::read_to_string(entry.path().join("instance.cfg")).ok()
            .and_then(|cfg| ini(&cfg, "name")).filter(|n| !n.trim().is_empty());
        let pack = fs::read(entry.path().join("mmc-pack.json")).ok()?;
        let pack: serde_json::Value = serde_json::from_slice(&pack).ok()?;
        let parts = pack["components"].as_array()?;
        let version = |uid: &str| parts.iter().find(|c| c["uid"] == uid).and_then(|c| c["version"].as_str());
        let loader = version("net.fabricmc.fabric-loader");
        let name = name.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| id.clone());
        let blocked = blocked(version("net.minecraft").unwrap_or("unknown"), loader.map(|_| "fabric"), loader).or_else(|| foreign(channel, &name));
        Some(Profile { name, id, blocked })
    }).collect();
    sort(&mut profiles);
    Some(App { exe, root, profiles })
}

/// Prism uses `.minecraft` unless only `minecraft` exists.
pub(crate) fn prism_game(instance: &Path) -> PathBuf {
    let (dotted, plain) = (instance.join(".minecraft"), instance.join("minecraft"));
    if plain.is_dir() && !dotted.is_dir() { plain } else { dotted }
}

/// Apply the same restrictions to a remembered destination as to a freshly picked one.
fn check_folder(dir: &Path) -> Result<(), String> {
    if !dir.is_absolute() || dir.parent().is_none() || dir.components().any(|c| c == Component::ParentDir) || !dir.is_dir() {
        return Err("Pick an existing mods folder.".into());
    }
    let inside = |names: &[&str]| dir.components().any(|c| names.iter().any(|n| c.as_os_str().eq_ignore_ascii_case(n)));
    if inside(&[config::BETA.folder, config::BETA.new_profile]) {
        return Err("This folder belongs to FClient Beta. Choose a separate folder for the stable release.".into());
    }
    if inside(&[".lunarclient", "lunarclient"]) {
        return Err("Lunar Client changes the game in ways FClient can't work with. Pick another folder.".into());
    }
    if inside(&[".feather", "feather", "feather launcher", "badlion client", ".badlion"]) {
        return Err("Badlion and Feather can't load FClient. Pick another folder.".into());
    }
    Ok(())
}

/// Resolve a game folder to its mods folder only when the player first picks it.
pub fn picked_folder(dir: &Path) -> Result<PathBuf, String> {
    check_folder(dir)?;
    let named_mods = dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("mods"));
    let below = dir.join("mods");
    Ok(if !named_mods && below.is_dir() { below } else { dir.to_path_buf() })
}

/// The game folder around a mods folder.
fn game_of(mods: &Path) -> PathBuf {
    match mods.parent() {
        Some(parent) if mods.file_name().is_some_and(|n| n.eq_ignore_ascii_case("mods")) => parent.to_path_buf(),
        _ => mods.to_path_buf(),
    }
}

impl Found {
    /// The folder the game runs in, for the version label, "Open game folder" and "Check last crash".
    /// None for a profile that doesn't exist (yet).
    pub fn game(&self, target: &Target) -> Option<PathBuf> {
        match target {
            Target::Official => system::game_dir(),
            Target::Modrinth { profile } => {
                let app = self.modrinth.as_ref()?;
                Some(app.root.join(&app.open_profile(profile)?.id))
            }
            Target::Prism { instance } => {
                let app = self.prism.as_ref()?;
                Some(prism_game(&app.root.join(&app.open_profile(instance)?.id)))
            }
            Target::Folder { mods } => self.folder(mods).map(|mods| game_of(&mods)),
            Target::ModrinthNew | Target::PrismNew => None,
        }
    }

    /// Any folder could hold the stable version, so the beta doesn't offer them.
    fn folder(&self, mods: &Path) -> Option<PathBuf> {
        (!self.channel.beta && check_folder(mods).is_ok()).then(|| mods.to_path_buf())
    }

    pub fn mods(&self, target: &Target) -> Option<PathBuf> {
        match target {
            Target::Folder { mods } => self.folder(mods),
            _ => Some(self.game(target)?.join("mods")),
        }
    }

    /// Turns "new profile" into the one that was already made, and forgets profiles that are gone.
    pub fn settle(&self, target: Target) -> Target {
        let ours = |app: &Option<App>| app.as_ref().and_then(|app| app.ours(self.channel)).map(|p| p.id.clone());
        match target {
            Target::ModrinthNew if self.modrinth.is_none() => Target::Official,
            Target::PrismNew if self.prism.is_none() => Target::Official,
            Target::ModrinthNew => ours(&self.modrinth).map_or(Target::ModrinthNew, |profile| Target::Modrinth { profile }),
            Target::PrismNew => ours(&self.prism).map_or(Target::PrismNew, |instance| Target::Prism { instance }),
            Target::Official => Target::Official,
            other if self.game(&other).is_some() => other,
            _ => Target::Official,
        }
    }

    pub fn has_ours(&self, app: &App) -> bool {
        app.ours(self.channel).is_some()
    }

    /// The name the player sees in the other launcher can differ from its directory name.
    fn profile_name<'a>(&'a self, target: &'a Target) -> &'a str {
        let (app, id) = match target {
            Target::Official => return self.channel.profile_name,
            Target::Modrinth { profile } => (&self.modrinth, profile),
            Target::Prism { instance } => (&self.prism, instance),
            Target::ModrinthNew | Target::PrismNew => return self.channel.new_profile,
            Target::Folder { .. } => return "your profile",
        };
        app.as_ref().and_then(|a| a.open_profile(id)).map_or(id, |p| &p.name)
    }

    pub fn next_step(&self, target: &Target, memory_gb: u32) -> String {
        let name = self.profile_name(target);
        match target {
            Target::Official => format!("In Minecraft Launcher, select \"{name}\" and click Play."),
            Target::Modrinth { .. } => format!("In the Modrinth App, select \"{name}\" and click Play."),
            Target::ModrinthNew => format!("In the Modrinth App, finish importing \"{name}.mrpack\", set {memory_gb} GB of memory and click Play on \"{name}\"."),
            Target::Prism { .. } | Target::PrismNew => format!("In Prism Launcher, select \"{name}\" and click Launch."),
            Target::Folder { .. } => format!("In your launcher, start the profile that uses this mods folder with Minecraft {MC_VERSION} and Fabric Loader {LOADER_VERSION} or newer."),
        }
    }

    pub fn label(&self, target: &Target) -> String {
        match target {
            Target::Official => "Minecraft Launcher".into(),
            Target::Modrinth { .. } => format!("Modrinth: {}", self.profile_name(target)),
            Target::ModrinthNew => format!("Modrinth: new {}", self.channel.new_profile),
            Target::Prism { .. } => format!("Prism: {}", self.profile_name(target)),
            Target::PrismNew => format!("Prism: new {}", self.channel.new_profile),
            Target::Folder { mods } => {
                let game = game_of(mods);
                let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if game == *mods { format!("Folder: {}", name(mods)) } else { format!("Folder: {}\\{}", name(&game), name(mods)) }
            }
        }
    }
}

/// `%LOCALAPPDATA%\FClient Launcher 1.0` (or `FClient Launcher Beta`): the choice and release records for other launchers, which don't belong in their folders.
pub fn state_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let base = system::app_data()?;
    #[cfg(windows)]
    let base = env_dir("LOCALAPPDATA")?;
    Some(base.join(config::CHANNEL.state))
}

pub fn load_choice(state: &Path) -> Target {
    config::read_preference(&state.join("target.json")).unwrap_or_default()
}

pub fn save_choice(state: &Path, target: &Target) -> io::Result<()> {
    fs::create_dir_all(state)?;
    system::replace_file(&state.join("target.json"), &serde_json::to_vec_pretty(target)?)
}

/// Export the same regular JARs the installer can see, including upper-case
/// extensions on Windows. Do not copy disabled files or follow links.
pub(crate) fn active_jar(path: &Path) -> io::Result<bool> {
    Ok(path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
        && path.file_name().is_some_and(|name| !name.to_string_lossy().starts_with('.'))
        && path.symlink_metadata()?.is_file())
}

/// Writes a Modrinth pack holding every jar of `mods`. The Modrinth App makes the profile itself when it opens the file.
pub fn write_mrpack(name: &str, mods: &Path, to: &Path) -> io::Result<()> {
    let (part, file) = system::reserve_stage(to.with_extension("part"), |p| fs::File::create_new(p))?;
    let written = (|| {
        let mut pack = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        pack.start_file("modrinth.index.json", options)?;
        pack.write_all(&serde_json::to_vec_pretty(&serde_json::json!({
            "formatVersion": 1, "game": "minecraft", "versionId": "1", "name": name,
            "summary": "FClient for Minecraft 26.3", "files": [],
            "dependencies": { "minecraft": MC_VERSION, "fabric-loader": LOADER_VERSION },
        }))?)?;
        for entry in fs::read_dir(mods)? {
            let path = entry?.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if !active_jar(&path)? { continue; }
            pack.start_file(format!("overrides/mods/{name}"), options)?;
            io::copy(&mut fs::File::open(&path)?, &mut pack)?;
        }
        pack.finish()?.sync_all()?;
        fs::rename(&part, to)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

/// A new Prism instance with a copy of the staged mods. Never touches an existing folder. Returns its folder name.
pub fn create_prism(name: &str, root: &Path, mods: &Path, memory_gb: u32) -> io::Result<String> {
    let id = (1..100).map(|n| if n == 1 { name.to_string() } else { format!("{name} ({n})") })
        .find(|id| fs::symlink_metadata(root.join(id)).is_err())
        .ok_or_else(|| io::Error::other("too many instances with this name"))?;
    // Built under another name and renamed at the end, so Prism never lists a half-made instance.
    fs::create_dir_all(root)?;
    let (staged, ()) = system::reserve_stage(root.join(".fclient-new"), |p| fs::create_dir(p))?;
    let made = (|| {
        let target = staged.join("minecraft").join("mods");
        fs::create_dir_all(&target)?;
        for entry in fs::read_dir(mods)? {
            let path = entry?.path();
            if active_jar(&path)? {
                fs::copy(&path, target.join(path.file_name().unwrap_or_default()))?;
            }
        }
        // Prism has its own fields for the smallest and largest heap.
        let args = config::java_args(memory_gb);
        let args: Vec<&str> = args.split(' ').filter(|a| !a.starts_with("-Xm")).collect();
        fs::write(staged.join("instance.cfg"), format!(
            "[General]\nConfigVersion=1.2\nInstanceType=OneSix\nname={name}\niconKey=default\n\
             OverrideMemory=true\nMinMemAlloc=1024\nMaxMemAlloc={}\nOverrideJavaArgs=true\nJvmArgs=\"{}\"\n",
            memory_gb * 1024, args.join(" ")))?;
        fs::write(staged.join("mmc-pack.json"), serde_json::to_vec_pretty(&serde_json::json!({
            "formatVersion": 1,
            "components": [
                { "uid": "net.minecraft", "version": MC_VERSION, "important": true },
                { "uid": "net.fabricmc.fabric-loader", "version": LOADER_VERSION },
            ],
        }))?)?;
        fs::rename(&staged, root.join(&id))
    })();
    if made.is_err() {
        let _ = fs::remove_dir_all(&staged);
    }
    made.map(|_| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BETA, STABLE};

    const NEW_PROFILE: &str = STABLE.new_profile;
    use crate::testutil::temp_dir;

    fn prism_fixture(root: &Path, id: &str, minecraft: &str, loader: Option<&str>) {
        let dir = root.join(id);
        fs::create_dir_all(dir.join("minecraft/mods")).unwrap();
        fs::write(dir.join("instance.cfg"), format!("[General]\nname={id}\n")).unwrap();
        let mut parts = vec![serde_json::json!({"uid": "net.minecraft", "version": minecraft})];
        if let Some(uid) = loader { parts.push(serde_json::json!({"uid": uid, "version": "0.20.1"})); }
        fs::write(dir.join("mmc-pack.json"), serde_json::json!({"formatVersion": 1, "components": parts}).to_string()).unwrap();
    }

    #[test]
    fn prism_instances_are_listed_with_the_reason_they_are_blocked() {
        let data = temp_dir("prism");
        assert!(prism(&STABLE, &data, None).is_none(), "not installed");
        fs::write(data.join("prismlauncher.cfg"), "[General]\nInstanceDir=my packs\n").unwrap();
        let root = data.join("my packs");
        prism_fixture(&root, "Good", "26.3", Some("net.fabricmc.fabric-loader"));
        prism_fixture(&root, "A old", "1.16.1", Some("net.fabricmc.fabric-loader"));
        prism_fixture(&root, "Forge", "26.3", Some("net.neoforged"));
        fs::create_dir(root.join("not an instance")).unwrap();
        fs::write(root.join("instgroups.json"), "{}").unwrap();
        let app = prism(&STABLE, &data, None).unwrap();
        let seen: Vec<_> = app.profiles.iter().map(|p| (p.id.as_str(), p.blocked.as_deref())).collect();
        assert_eq!(seen, [("Good", None), ("A old", Some("Minecraft 1.16.1")), ("Forge", Some("needs Fabric"))]);
        let found = Found { channel: &STABLE, prism: Some(app), modrinth: None };
        let at = |id: &str| found.mods(&Target::Prism { instance: id.into() });
        assert_eq!(at("Good"), Some(root.join("Good").join("minecraft").join("mods")));
        assert_eq!(at("Forge"), None, "blocked profiles can't be installed to");
        assert_eq!(at(r"..\Good"), None);
    }

    #[test]
    fn prism_reads_the_configured_directory_or_stops_if_settings_are_unreadable() {
        let data = temp_dir("prism-custom");
        let settings = data.join("prismlauncher.cfg");
        fs::write(&settings, "\u{feff}InstanceDir = \"my packs\"\r\n").unwrap();
        let custom = data.join("my packs");
        prism_fixture(&custom, "Good", "26.3", Some("net.fabricmc.fabric-loader"));
        fs::write(custom.join("Good/instance.cfg"), " name = \"Pack = A\"\n").unwrap();
        let app = prism(&STABLE, &data, None).unwrap();
        assert_eq!(app.root, custom);
        assert_eq!(app.profiles[0].name, "Pack = A");
        fs::write(&settings, [0xff, 0xfe, 0]).unwrap();
        assert!(prism(&STABLE, &data, None).is_none());
    }

    #[test]
    fn a_profile_id_must_name_one_unambiguous_windows_folder() {
        for id in ["", ".", "..", ".. ", "game.", "game ", "../game", r"game\mods", "C:game"] {
            assert!(!single_folder(id), "{id}");
        }
        assert!(single_folder("Bjørn 26.3 (2)"));
    }

    #[test]
    fn beta_and_stable_never_offer_each_others_profiles() {
        let data = temp_dir("prism-channels");
        fs::write(data.join("prismlauncher.cfg"), "[General]\n").unwrap();
        for name in ["Mine", STABLE.new_profile, BETA.new_profile] {
            prism_fixture(&data.join("instances"), name, "26.3", Some("net.fabricmc.fabric-loader"));
        }
        let open = |channel| -> Vec<String> {
            prism(channel, &data, None).unwrap().profiles.into_iter().filter(|p| p.blocked.is_none()).map(|p| p.id).collect()
        };
        assert_eq!(open(&STABLE), [STABLE.new_profile, "Mine"]);
        assert_eq!(open(&BETA), [BETA.new_profile]);
        let found = Found { channel: &BETA, prism: prism(&BETA, &data, None), modrinth: None };
        assert_eq!(found.settle(Target::PrismNew), Target::Prism { instance: BETA.new_profile.into() });
        for other in [Target::Prism { instance: "Mine".into() }, Target::Prism { instance: STABLE.new_profile.into() }, Target::Folder { mods: data.clone() }] {
            assert_eq!((found.mods(&other), found.settle(other)), (None, Target::Official));
        }
    }

    #[test]
    fn modrinth_lists_from_both_app_generations_are_read() {
        for new in [true, false] {
            let data = temp_dir("modrinth");
            assert!(modrinth(&STABLE, &data, None).is_none(), "not installed");
            for id in ["ok", "old", "forge"] { fs::create_dir_all(data.join("profiles").join(id)).unwrap(); }
            let rows = [("ok", "Fine", "26.3", "fabric"), ("old", "Old", "1.21", "fabric"), ("forge", "Forge", "26.3", "neoforge"),
                ("gone", "Deleted", "26.3", "fabric"), ("../ok", "Escape", "26.3", "fabric")];
            let mut sql = String::from("create table settings(custom_dir text); insert into settings values(null);");
            sql += if new { "create table instances(path text, name text, applied_content_set_id text, install_stage text);\
                create table instance_content_sets(id text, game_version text, loader text, loader_version text);" }
                else { "create table profiles(path text, name text, game_version text, mod_loader text, mod_loader_version text, install_stage text);" };
            for (path, name, game, loader) in rows {
                sql += &if new { format!("insert into instances values('{path}','{name}','{path}','installed');\
                    insert into instance_content_sets values('{path}','{game}','{loader}','0.20.1');") }
                    else { format!("insert into profiles values('{path}','{name}','{game}','{loader}','0.20.1','installed');") };
            }
            system::sqlite::run(&data.join("app.db"), &sql).unwrap();
            let before = fs::read(data.join("app.db")).unwrap();
            let app = modrinth(&STABLE, &data, None).unwrap();
            let seen: Vec<_> = app.profiles.iter().map(|p| (p.name.as_str(), p.blocked.as_deref())).collect();
            assert_eq!(seen, [("Fine", None), ("Forge", Some("neoforge, needs Fabric")), ("Old", Some("Minecraft 1.21"))]);
            assert_eq!(fs::read(data.join("app.db")).unwrap(), before, "the app's own data is only read");
        }
    }

    #[test]
    fn only_a_loader_known_to_be_too_old_is_blocked() {
        assert_eq!(blocked("26.3", Some("fabric"), Some("0.19.9")).unwrap(), "needs Fabric Loader 0.20.1");
        for fine in [Some("0.20.1"), Some("0.21"), Some("latest"), None] { assert_eq!(blocked("26.3", Some("fabric"), fine), None); }
        assert_eq!(blocked("26.3", None, None).unwrap(), "needs Fabric");
    }

    #[test]
    fn an_unreadable_modrinth_list_hides_the_app_instead_of_guessing() {
        let data = temp_dir("modrinth-bad");
        fs::write(data.join("app.db"), b"not a database").unwrap();
        assert!(modrinth(&STABLE, &data, None).is_none());
    }

    #[test]
    fn a_new_prism_instance_never_replaces_a_folder() {
        let root = temp_dir("prism-new");
        let mods = temp_dir("prism-new-mods");
        fs::write(mods.join("a.jar"), b"jar").unwrap();
        fs::write(mods.join("a.jar.old"), b"backup").unwrap();
        fs::create_dir(root.join(NEW_PROFILE)).unwrap();
        fs::write(root.join(NEW_PROFILE).join("mine.txt"), b"keep").unwrap();
        let id = create_prism(NEW_PROFILE, &root, &mods, 6).unwrap();
        assert_eq!(id, "FClient Preview (26.3) (2)");
        assert_eq!(fs::read(root.join(NEW_PROFILE).join("mine.txt")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(root.join(&id).join("minecraft/mods")).unwrap().count(), 1);
        assert!(!root.join(".fclient-new").exists());
        let cfg = fs::read_to_string(root.join(&id).join("instance.cfg")).unwrap();
        assert!(cfg.contains("MaxMemAlloc=6144") && cfg.contains("UseZGC") && !cfg.contains("-Xm"), "{cfg}");
        // What was written is what the list reads back, and the next install updates it.
        let data = temp_dir("prism-new-data");
        fs::write(data.join("prismlauncher.cfg"), format!("InstanceDir={}\n", root.display())).unwrap();
        let found = Found { channel: &STABLE, prism: prism(&STABLE, &data, None), modrinth: None };
        assert_eq!(found.settle(Target::PrismNew), Target::Prism { instance: id });
    }

    #[test]
    fn profile_staging_preserves_existing_files_even_when_a_copy_fails() {
        let root = temp_dir("profile-staging");
        let other = root.join(".fclient-new");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("mine"), b"keep").unwrap();
        let part = root.join("FClient.part");
        fs::write(&part, b"keep").unwrap();
        let mods = root.join("mods");
        let pack = root.join("FClient.mrpack");

        assert!(create_prism(NEW_PROFILE, &root, &mods, 4).is_err());
        assert!(write_mrpack(NEW_PROFILE, &mods, &pack).is_err());
        assert!(!root.join(".fclient-new.2").exists() && !root.join("FClient.part.2").exists());
        fs::create_dir(&mods).unwrap();
        fs::write(mods.join("client.jar"), b"client").unwrap();
        create_prism(NEW_PROFILE, &root, &mods, 4).unwrap();
        write_mrpack(NEW_PROFILE, &mods, &pack).unwrap();
        assert_eq!(fs::read(other.join("mine")).unwrap(), b"keep");
        assert_eq!(fs::read(part).unwrap(), b"keep");
        assert!(pack.is_file() && root.join(NEW_PROFILE).is_dir());
    }

    #[test]
    fn a_modrinth_pack_holds_the_versions_and_every_jar() {
        let dir = temp_dir("mrpack");
        let mods = dir.join("mods");
        fs::create_dir_all(mods.join("fclient-backup")).unwrap();
        fs::write(mods.join("FClient-1.jar"), b"client").unwrap();
        fs::write(mods.join("fclient-backup/old.jar.old"), b"old").unwrap();
        let pack = dir.join("FClient.mrpack");
        write_mrpack(NEW_PROFILE, &mods, &pack).unwrap();
        let mut zip = zip::ZipArchive::new(fs::File::open(&pack).unwrap()).unwrap();
        let mut names: Vec<_> = zip.file_names().map(str::to_string).collect();
        names.sort();
        assert_eq!(names, ["modrinth.index.json", "overrides/mods/FClient-1.jar"]);
        let index: serde_json::Value = serde_json::from_reader(zip.by_name("modrinth.index.json").unwrap()).unwrap();
        assert_eq!(index["dependencies"], serde_json::json!({"minecraft": "26.3", "fabric-loader": "0.20.1"}));
        assert_eq!((&index["formatVersion"], &index["game"], &index["name"]), (&1.into(), &"minecraft".into(), &NEW_PROFILE.into()));
    }

    #[test]
    fn profile_exports_include_only_active_jars_regardless_of_capitalization() {
        let root = temp_dir("profile-jars");
        let mods = root.join("mods");
        fs::create_dir(&mods).unwrap();
        for name in [".disabled.jar", "active.JAR", "backup.jar.old"] { fs::write(mods.join(name), b"file").unwrap(); }
        let pack = root.join("pack.mrpack");
        write_mrpack(NEW_PROFILE, &mods, &pack).unwrap();
        let zip = zip::ZipArchive::new(fs::File::open(pack).unwrap()).unwrap();
        assert!(zip.file_names().any(|name| name == "overrides/mods/active.JAR"));
        assert_eq!(zip.len(), 2);
        let id = create_prism(NEW_PROFILE, &root, &mods, 4).unwrap();
        let copied = root.join(id).join("minecraft/mods");
        assert!(copied.join("active.JAR").is_file());
        assert_eq!(fs::read_dir(copied).unwrap().count(), 1);
    }

    #[test]
    fn custom_folder_does_not_mix_stable_with_beta() {
        let dir = temp_dir("folder-channels");
        let found = Found { channel: &STABLE, ..Found::default() };
        for name in [BETA.folder, BETA.new_profile] {
            let mods = dir.join(name).join("mods");
            fs::create_dir_all(&mods).unwrap();
            assert!(picked_folder(&mods).is_err());
            assert!(found.mods(&Target::Folder { mods }).is_none());
        }
    }

    #[test]
    fn picked_folders_are_checked() {
        let dir = temp_dir("picked");
        assert_eq!(picked_folder(&dir).unwrap(), dir, "any folder can be a mods folder");
        fs::create_dir(dir.join("mods")).unwrap();
        assert_eq!(picked_folder(&dir).unwrap(), dir.join("mods"), "a game folder means its mods folder");
        assert_eq!(picked_folder(&dir.join("mods")).unwrap(), dir.join("mods"));
        for bad in [".lunarclient", ".feather", "Badlion Client"] {
            fs::create_dir_all(dir.join(bad).join("mods")).unwrap();
            assert!(picked_folder(&dir.join(bad).join("mods")).is_err(), "{bad}");
        }
        assert!(picked_folder(&dir.join("missing")).is_err());
        assert!(picked_folder(Path::new("mods")).is_err() && picked_folder(Path::new(r"C:\")).is_err());
    }

    #[test]
    fn saved_folders_cannot_bypass_the_picker_or_change_silently() {
        let found = Found { channel: &STABLE, ..Found::default() };
        let dir = temp_dir("saved-folder");
        let blocked = dir.join(".feather/mods");
        fs::create_dir_all(&blocked).unwrap();
        for mods in [blocked, PathBuf::from("."), dir.join(".feather/.."), PathBuf::from(r"C:\")] {
            let target = Target::Folder { mods };
            save_choice(&dir, &target).unwrap();
            let saved = load_choice(&dir);
            assert!(found.game(&saved).is_none() && found.mods(&saved).is_none());
            assert_eq!(found.settle(saved), Target::Official);
        }
        let target = Target::Folder { mods: picked_folder(&dir).unwrap() };
        fs::create_dir(dir.join("mods")).unwrap();
        assert_eq!(found.mods(&target), Some(dir));
    }

    #[test]
    fn the_choice_is_remembered_and_falls_back_when_it_is_gone() {
        let dir = temp_dir("choice");
        assert_eq!(load_choice(&dir), Target::Official);
        for target in [Target::Official, Target::ModrinthNew, Target::Prism { instance: "a".into() }, Target::Folder { mods: dir.clone() }] {
            save_choice(&dir, &target).unwrap();
            assert_eq!(load_choice(&dir), target);
        }
        fs::write(dir.join("target.json"), "\u{feff}{\"kind\":\"prism_new\"}\r\n").unwrap();
        assert_eq!(load_choice(&dir), Target::PrismNew);
        fs::write(dir.join("target.json"), b"{\"kind\":\"future\"}").unwrap();
        assert_eq!(load_choice(&dir), Target::Official);
        let found = Found { channel: &STABLE, ..Found::default() };
        assert_eq!(found.settle(Target::Prism { instance: "gone".into() }), Target::Official);
        assert_eq!(found.settle(Target::Folder { mods: dir.join("gone") }), Target::Official);
        assert_eq!(found.settle(Target::Folder { mods: dir.clone() }), Target::Folder { mods: dir });
    }

    /// Reads the launchers on this computer: `cargo test -- --ignored detect_here --nocapture`.
    #[test]
    #[ignore = "depends on the launchers installed here"]
    fn detect_here() {
        let found = detect();
        for app in [&found.modrinth, &found.prism].into_iter().flatten() {
            assert!(app.root.is_dir());
            println!("exe found: {}, profiles: {:?}", app.exe.as_ref().is_some_and(|e| e.is_file()), app.profiles);
        }
    }
}
