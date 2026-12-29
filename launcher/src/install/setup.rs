//! On-demand local inspection. No downloads, writes, launcher handoff or install locks.
use super::{BACKUPS, check_source, inventory, official_spec};
use crate::targets::{self, Found, Target};
use crate::{profiles, release, system};
#[cfg(test)]
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Setup {
    pub destination: String,
    pub scope: &'static str,
    pub versions: [String; 4],
    pub problems: Vec<String>,
    pub advice: Vec<String>,
    pub mods: Option<PathBuf>,
    pub backups: Option<PathBuf>,
}

pub const LABELS: [&str; 4] = ["FClient", "Fabric API", "Sodium", "Mod Menu (optional)"];

pub fn inspect(target: Target, memory: u32) -> Setup {
    let found = targets::detect();
    let local = std::env::var_os("FCLIENT_LOCAL_JAR").map(PathBuf::from);
    inspect_at(&found, target, memory, system::minecraft_dir().as_deref(), release::PUBLIC_KEY.is_some(), local.as_deref())
}

fn inspect_at(found: &Found, target: Target, memory: u32, minecraft: Option<&Path>, signed: bool, local: Option<&Path>) -> Setup {
    let mut problems = Vec::new();
    let scope = match &target {
        Target::Official if found.channel.beta => "Sets up the separate FClient Beta profile. The Minecraft Launcher may close and reopen.",
        Target::Official => "Sets up a separate FClient 1.0 profile, checks Fabric Loader and saves your memory choice. The Minecraft Launcher may close and reopen.",
        Target::ModrinthNew => "Builds a new pack for the Modrinth App to import. Select its memory limit in the app.",
        Target::PrismNew => "Creates a separate Prism instance with the selected memory limit.",
        _ => "Updates mod files in this destination. Your existing launcher manages memory and Fabric Loader.",
    };
    let mods = if target == Target::Official {
        if let Some(mc) = minecraft.filter(|p| p.is_dir()) {
            let game = mc.join(found.channel.folder);
            if let Err(message) = profiles::check(mc, &official_spec(found.channel, &game, memory), &super::now_iso()) {
                problems.push(message);
            }
            if signed && let Err(message) = release::Installed::for_channel(&game, found.channel.beta) {
                problems.push(message);
            }
            Some(game.join("mods"))
        } else {
            problems.push("Open the Minecraft Launcher once to finish setting it up.".to_string());
            None
        }
    } else {
        if found.settle(target.clone()) != target {
            problems.push("This destination changed. Select the profile again before installing.".to_string());
        }
        found.mods(&target)
    };
    let mut versions = std::array::from_fn(|_| "Not installed".to_owned());
    let mut backups = None;
    let mut advice = Vec::new();
    if let Some(dir) = &mods {
        match inventory::scan(dir) {
            Ok(scan) => {
                if let Some(message) = scan.blocker() { problems.push(message); }
                versions = scan.versions;
                advice = scan.advice;
            }
            Err(message) => problems.push(message),
        }
        let folder = dir.join(BACKUPS);
        if folder.is_dir() { backups = Some(folder); }
    }
    if let Err(message) = check_source(mods.as_deref(), signed, local) { problems.push(message); }
    Setup { destination: found.label(&target), scope, versions, problems, advice,
        mods: mods.filter(|p| p.is_dir()), backups }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;

    #[test]
    fn new_profile_preview_never_installs_or_closes_anything() {
        let home = temp_dir("empty-setup");
        let preview = inspect_at(&Found::default(), Target::Official, 4, Some(&home), true, None);
        assert!(preview.problems.is_empty());
        assert!(preview.backups.is_none());
        assert!(preview.versions.iter().all(|v| v == "Not installed"));
        assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
        fs::write(home.join("launcher_profiles.json"), "{bad").unwrap();
        let preview = inspect_at(&Found::default(), Target::Official, 4, Some(&home), false, None);
        assert_eq!(preview.problems.len(), 2);
        assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
    }

    #[test]
    fn signed_setup_reports_a_damaged_record_before_installing() {
        let home = temp_dir("setup-floor");
        let game = home.join(crate::config::CHANNEL.folder);
        fs::create_dir(&game).unwrap();
        fs::write(game.join("release.json"), "broken").unwrap();
        let preview = inspect_at(&Found::default(), Target::Official, 4, Some(&home), true, None);
        assert!(preview.problems.iter().any(|message| message.contains("release.json")));
        assert_eq!(fs::read(game.join("release.json")).unwrap(), b"broken");
        assert!(!game.join("mods").exists());
    }

    #[test]
    fn preview_reads_metadata_and_keeps_conflicts_in_place() {
        let mods = temp_dir("check-setup");
        let jar = |name: &str, data: &[u8]| {
            use std::io::Write;
            let mut archive = zip::ZipWriter::new(fs::File::create(mods.join(name)).unwrap());
            archive.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
            archive.write_all(data).unwrap();
            archive.finish().unwrap();
        };
        jar("renamed.jar", br#"{"id":"fclient","version":"3.2"}"#);
        jar("older.jar", br#"{"id":"sodium"}"#);
        jar("newer.jar", br#"{"id":"sodium"}"#);
        jar("blocked.jar", br#"{"id":"origins"}"#);
        jar(".hidden.jar", br#"{"id":"feather"}"#);
        fs::create_dir(mods.join(BACKUPS)).unwrap();
        let target = Target::Folder { mods: mods.clone() };
        let report = inspect_at(&Found { channel: &crate::config::STABLE, ..Default::default() }, target, 4, None, false, None);
        assert_eq!(report.versions, ["3.2", "Not installed", "2 copies found", "Not installed"]);
        assert_eq!(report.backups, Some(mods.join(BACKUPS)));
        assert_eq!(report.problems.len(), 1);
        assert_eq!(report.mods.as_ref(), Some(&mods));
        assert!(report.advice.iter().any(|a| a.contains("sodium") && a.contains("older.jar") && a.contains("newer.jar")));
        assert!(report.advice.iter().any(|a| a.contains("blocked.jar")));
        assert!(report.problems[0].contains("Origins") && !report.problems[0].contains("Feather"));
        assert_eq!(fs::read_dir(mods).unwrap().count(), 6);
    }
}
