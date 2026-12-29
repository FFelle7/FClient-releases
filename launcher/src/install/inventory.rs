//! Inspect active JARs without opening any launcher, extracting an archive or changing a mod.
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::Path;

const MANAGED: [&str; 4] = ["fclient", "fabric-api", "sodium", "modmenu"];
const LIMIT: u64 = 1024 * 1024;

enum Jar {
    Fabric(Value),
    Other,
    Unreadable(&'static str),
}

fn inspect(path: &Path) -> io::Result<Jar> {
    let file = fs::File::open(path)?;
    let Ok(mut jar) = zip::ZipArchive::new(file) else { return Ok(Jar::Unreadable("Cannot open archive")); };
    let meta = match jar.by_name("fabric.mod.json") {
        Ok(meta) => meta,
        Err(zip::result::ZipError::FileNotFound) => return Ok(Jar::Other),
        Err(_) => return Ok(Jar::Unreadable("Cannot read mod details")),
    };
    if meta.size() > LIMIT { return Ok(Jar::Unreadable("Mod details exceed 1 MB")); }
    let Ok(json) = serde_json::from_reader::<_, Value>(meta.take(LIMIT)) else {
        return Ok(Jar::Unreadable("Invalid fabric.mod.json"));
    };
    if json["id"].as_str().is_none_or(|s| s.trim().is_empty()) {
        return Ok(Jar::Unreadable("Missing Fabric mod ID"));
    }
    Ok(Jar::Fabric(json))
}

pub(super) fn metadata(path: &Path) -> io::Result<Option<Value>> {
    Ok(match inspect(path)? { Jar::Fabric(meta) => Some(meta), _ => None })
}

/// A player's renamed mod may already use the release filename. Never replace that mod just to install ours.
/// A damaged archive is still repairable after the installer backs it up.
pub(super) fn check_destination(path: &Path, id: &str) -> Result<(), String> {
    let name = display(&path.file_name().unwrap_or_default().to_string_lossy());
    let blocked = || format!("Cannot replace {name}. Move this file to a safe location or choose a separate profile.");
    let metadata = match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(metadata) if metadata.is_file() => metadata,
        _ => return Err(blocked()),
    };
    if metadata.len() == 0 { return Ok(()); }
    match inspect(path) {
        Ok(Jar::Fabric(value)) if value["id"] == id => Ok(()),
        Ok(Jar::Unreadable(_)) => Ok(()),
        Ok(Jar::Fabric(_)) | Ok(Jar::Other) => Err(format!("Another mod or archive uses the name {name}. Rename it or choose a separate profile.")),
        Err(_) => Err(blocked()),
    }
}

// Only classify unambiguous numeric versions. Leave custom labels to the player.
fn older_than(version: &str, required: (u32, u32, u32)) -> Option<bool> {
    let stable = version.split('+').next()?;
    let (core, suffix) = stable.split_once('-').map_or((stable, ""), |(a, b)| (a, b));
    let mut parts = core.split('.');
    let mut number = || {
        let v = parts.next()?;
        if v.is_empty() || !v.bytes().all(|c| c.is_ascii_digit()) { return None; }
        v.parse::<u32>().ok()
    };
    let triple = (number()?, number()?, number()?);
    if parts.next().is_some() { return None; }
    Some(triple < required || (triple == required && !suffix.is_empty()))
}

pub(super) fn old_sodium(version: &str) -> bool {
    older_than(version, (0, 9, 1)) == Some(true)
}

fn old_lithium(version: &str) -> Option<bool> {
    older_than(version, (0, 22, 1))
}

// Do not show a directory or let control characters from metadata change the report layout.
fn display(s: &str) -> String {
    let mut text: String = s.chars().filter(|ch| !ch.is_control() && !matches!(*ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).take(92).collect();
    if s.chars().count() > 92 { text.push('…'); }
    text
}

pub(super) struct Inventory {
    pub versions: [String; 4],
    pub advice: Vec<String>,
    conflicts: BTreeSet<&'static str>,
}

impl Inventory {
    pub fn blocker(&self) -> Option<String> {
        if self.conflicts.is_empty() { return None; }
        let names = self.conflicts.iter().copied().collect::<Vec<_>>().join(", ");
        Some(format!("Incompatible mods found — {names}. Choose a separate profile or disable these mods, then try again. No mods were changed."))
    }
}

pub(super) fn scan(mods: &Path) -> Result<Inventory, String> {
    let mut result = Inventory {
        versions: std::array::from_fn(|_| "Not installed".to_owned()),
        advice: Vec::new(), conflicts: BTreeSet::new(),
    };
    let entries = match fs::read_dir(mods) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(result),
        Err(e) => return Err(format!("Couldn't check the mods folder. Check its permissions and try again. ({e})")),
    };
    let mut by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut unreadable = 0;
    for entry in entries {
        let Ok(entry) = entry else { unreadable += 1; continue; };
        let path = entry.path();
        if !path.extension().is_some_and(|s| s.eq_ignore_ascii_case("jar"))
            || entry.file_name().to_string_lossy().starts_with('.') { continue; }
        if !entry.file_type().is_ok_and(|t| t.is_file()) { unreadable += 1; continue; }
        let filename = display(&entry.file_name().to_string_lossy());
        let meta = match inspect(&path) {
            Ok(Jar::Fabric(value)) => value,
            Ok(Jar::Other) => continue,
            Ok(Jar::Unreadable(reason)) => {
                result.advice.push(format!("{reason} — {filename}. Check the file or download a new copy."));
                continue;
            }
            Err(_) => { unreadable += 1; continue; }
        };
        let Some(id) = meta["id"].as_str() else { continue; };
        let version = meta["version"].as_str().filter(|v| !v.trim().is_empty() && v.len() <= 100 && !v.contains(char::is_control));
        let blocked = match id {
            "optifabric" => Some("OptiFabric"),
            "feather" => Some("Feather"),
            "origins" => Some("Origins"),
            "morechathistory" => Some("More Chat History"),
            "sodium" if version.is_some_and(old_sodium) => {
                result.advice.push(format!("Update {filename}. FClient needs Sodium 0.9.1 or newer if installed."));
                None // Let installation replace it with the tested build.
            }
            "lithium" => match version.and_then(old_lithium) {
                Some(true) => Some("Lithium below 0.22.1"),
                Some(false) => None,
                None => {
                    result.advice.push(format!("Check {filename}. FClient needs Lithium 0.22.1 or newer if installed."));
                    None
                }
            },
            "fellesvisuals" | "fellesoptimizations" | "carpetf" => {
                result.advice.push(format!("Already bundled — {filename}. Keep the standalone copy in a different profile."));
                None
            }
            _ => None,
        };
        if let Some(name) = blocked {
            result.conflicts.insert(name);
            result.advice.push(format!("{name} — {filename}"));
        }
        let names = by_id.entry(display(id)).or_default();
        names.push(filename);
        if let Some(i) = MANAGED.iter().position(|v| *v == id) {
            result.versions[i] = if names.len() > 1 { format!("{} copies found", names.len()) }
                else { version.map(display).unwrap_or_else(|| "Installed".to_owned()) };
        }
    }
    if unreadable != 0 { result.advice.push(format!("Could not inspect {unreadable} entries. Check folder permissions and links.")); }
    for (id, mut names) in by_id {
        if names.len() < 2 { continue; }
        names.sort();
        let rest = names.len() - 2;
        let extra = if rest == 0 { String::new() } else { format!(" and {rest} more") };
        result.advice.push(format!("Multiple copies of {id} — {} and {}{extra}.", names[0], names[1]));
    }
    result.advice.sort();
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;

    fn jar(path: &Path, file: &str, data: &[u8]) {
        use std::io::Write;
        let mut archive = zip::ZipWriter::new(fs::File::create(path).unwrap());
        archive.start_file(file, zip::write::SimpleFileOptions::default()).unwrap();
        archive.write_all(data).unwrap();
        archive.finish().unwrap();
    }

    #[test]
    fn interprets_only_numeric_lithium_versions() {
        for version in ["0.9.9", "0.22.0+mc26.3", "0.22.1-rc.2+mc26.3"] {
            assert_eq!(old_lithium(version), Some(true), "{version}");
        }
        for version in ["0.22.1", "0.22.10", "0.22.1+mc26.3", "1.0.0-rc"] {
            assert_eq!(old_lithium(version), Some(false), "{version}");
        }
        for version in ["mc26.3", "dev", "0.22", "0.22.1.1", "0.22.beta", ""] {
            assert_eq!(old_lithium(version), None, "{version}");
        }
    }

    #[test]
    fn old_sodium_is_flagged_but_can_be_repaired_by_the_installer() {
        let dir = temp_dir("inventory-sodium");
        jar(&dir.join("old.jar"), "fabric.mod.json", br#"{"id":"sodium","version":"0.9.0+mc26.3"}"#);
        let inventory = scan(&dir).unwrap();
        assert!(inventory.blocker().is_none());
        assert!(inventory.advice.iter().any(|a| a.contains("old.jar") && a.contains("0.9.1")));
        assert!(!old_sodium("0.9.1+mc26.3"));
        assert!(!old_sodium("0.10.0"));
        assert!(!old_sodium("custom"));
    }

    #[test]
    fn existing_files_must_belong_to_the_expected_mod_or_be_repairable() {
        let dir = temp_dir("replacement-check");
        let dest = dir.join("addon.jar");
        check_destination(&dest, "sodium").unwrap();
        fs::write(&dest, b"truncated").unwrap();
        check_destination(&dest, "sodium").unwrap();
        jar(&dest, "fabric.mod.json", br#"{"id":"sodium"}"#);
        check_destination(&dest, "sodium").unwrap();
        assert!(check_destination(&dest, "fabric-api").unwrap_err().contains("addon.jar"));
        jar(&dest, "resources/icon.png", b"resource");
        assert!(check_destination(&dest, "sodium").is_err());
        assert!(check_destination(&dir, "sodium").is_err());
    }

    #[test]
    fn reports_the_actual_file_name_for_renamed_and_bundled_mods() {
        let dir = temp_dir("inventory-copies");
        for name in ["z.jar", "a.jar", "extra.JAR"] {
            jar(&dir.join(name), "fabric.mod.json", br#"{"id":"myhud"}"#);
        }
        jar(&dir.join("old.jar"), "fabric.mod.json", br#"{"id":"lithium","version":"0.21.8"}"#);
        jar(&dir.join("visual.jar"), "fabric.mod.json", br#"{"id":"fellesvisuals"}"#);
        jar(&dir.join("off.jar.disabled"), "fabric.mod.json", br#"{"id":"feather"}"#);
        jar(&dir.join(".hidden.jar"), "fabric.mod.json", br#"{"id":"origins"}"#);
        let inventory = scan(&dir).unwrap();
        assert!(inventory.blocker().unwrap().contains("Lithium below 0.22.1"));
        assert_eq!(inventory.advice.len(), 3);
        let text = inventory.advice.join("\n");
        assert!(text.contains("myhud") && text.contains("a.jar and extra.JAR and 1 more"));
        assert!(text.contains("old.jar") && text.contains("visual.jar") && !text.contains("hidden"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 7);
        fs::remove_file(dir.join("old.jar")).unwrap();
        jar(&dir.join("modern.jar"), "fabric.mod.json", br#"{"id":"lithium","version":"0.22.1+mc26.3"}"#);
        assert!(scan(&dir).unwrap().blocker().is_none());
    }

    #[test]
    fn invalid_archives_are_named_without_claiming_unrelated_jars_are_broken() {
        let dir = temp_dir("inventory-invalid");
        fs::write(dir.join("incomplete.jar"), b"cut short").unwrap();
        jar(&dir.join("missing-id.jar"), "fabric.mod.json", br#"{}"#);
        jar(&dir.join("unreadable.jar"), "fabric.mod.json", b"{");
        jar(&dir.join("other.jar"), "META-INF/MANIFEST.MF", b"title");
        jar(&dir.join("mod.jar"), "fabric.mod.json", br#"{"id":"lithium","version":"custom"}"#);
        let got = scan(&dir).unwrap();
        assert!(got.blocker().is_none());
        assert_eq!(got.advice.len(), 4);
        let text = got.advice.join("\n");
        assert!(text.contains("incomplete.jar") && text.contains("unreadable.jar") && text.contains("missing-id.jar"));
        assert!(!text.contains("other.jar") && !text.contains(&*dir.to_string_lossy()));
        assert!(text.contains("mod.jar") && text.contains("0.22.1"));
        assert_eq!(fs::read(dir.join("incomplete.jar")).unwrap(), b"cut short");
        assert_eq!(display("abc\u{202e}d\r\n.jar"), "abcd.jar");
    }
}
