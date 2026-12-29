//! Adds or refreshes the FClient entry in the Minecraft Launcher's profile list. Every other
//! profile and explicit preference stays as it was.

use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub struct ProfileSpec {
    pub key: &'static str,
    pub name: String,
    pub version_id: String,
    pub game_dir: PathBuf,
    pub java_args: String,
    pub icon_data_url: String,
    /// Used unless the player already chose a Java that works.
    pub java_dir: Option<PathBuf>,
}

const FILES: [&str; 2] = ["launcher_profiles.json", "launcher_profiles_microsoft_store.json"];

// Read the release manifest without launching a user-configured executable.
pub fn java25(exe: &Path) -> bool {
    if !exe.is_absolute() || !exe.is_file() { return false; }
    // Homebrew's bin/java is a link, and the release file is only next to the real one.
    names_java25(exe) || fs::canonicalize(exe).is_ok_and(|real| names_java25(&real))
}

fn names_java25(exe: &Path) -> bool {
    let Some(home) = exe.parent().and_then(Path::parent) else { return false; };
    fs::read_to_string(home.join("release")).is_ok_and(|text| text.lines().any(|line| {
        line.strip_prefix("JAVA_VERSION=").is_some_and(|v|
            v.trim_matches('"').split(['.', '-', '+']).next() == Some("25"))
    }))
}

fn working_java(value: &Value) -> bool {
    value.as_str().map(Path::new).is_some_and(|exe| java25(exe) && crate::system::java_fits(exe))
}

/// Whether the FClient profile already names a Java that can run the game.
#[cfg(any(test, target_os = "macos"))]
pub fn has_working_java(minecraft_dir: &Path, key: &str) -> bool {
    fs::read(minecraft_dir.join(FILES[0])).ok()
        .and_then(|text| serde_json::from_slice::<Value>(&text).ok())
        .is_some_and(|root| working_java(&root["profiles"][key]["javaDir"]))
}

/// Returns `existing` (launcher_profiles.json text) with the FClient profile set.
/// Malformed JSON is an error, so a file we can't understand is never overwritten.
pub fn merge(existing: &str, spec: &ProfileSpec, now_iso: &str) -> Result<String, String> {
    let mut root: Value = if existing.trim().is_empty() {
        json!({"profiles": {}, "settings": {}, "version": 3})
    } else {
        serde_json::from_str(existing).map_err(|e| format!("launcher_profiles.json can't be read ({e})"))?
    };
    let root_obj = root.as_object_mut().ok_or("launcher_profiles.json has an unexpected layout")?;
    let profiles = root_obj.entry("profiles").or_insert_with(|| json!({}));
    let profiles = profiles.as_object_mut().ok_or("launcher_profiles.json has an unexpected profile list")?;

    let mut profile = match profiles.remove(spec.key) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    // If a stale custom override cannot run this release, use the launcher's managed runtime.
    if let Some(value) = profile.get("javaDir")
        && !working_java(value) {
        profile.remove("javaDir");
    }
    if let Some(java) = &spec.java_dir {
        profile.entry("javaDir").or_insert_with(|| json!(java.to_string_lossy()));
    }
    profile.entry("created").or_insert_with(|| json!(now_iso));
    for (key, value) in [
        ("name", json!(spec.name)),
        ("type", json!("custom")),
        ("lastVersionId", json!(spec.version_id)),
        ("gameDir", json!(spec.game_dir.to_string_lossy())),
        ("javaArgs", json!(spec.java_args)),
        ("icon", json!(spec.icon_data_url)),
        ("lastUsed", json!(now_iso)),
    ] {
        profile.insert(key.into(), value);
    }
    profiles.insert(spec.key.into(), Value::Object(profile));
    // Default to closing after Play, but respect a player's explicit choice for all profiles.
    let settings = root_obj.entry("settings").or_insert_with(|| json!({}));
    if let Some(settings) = settings.as_object_mut() {
        settings.entry("keepLauncherOpen").or_insert(json!(false));
    }
    serde_json::to_string_pretty(&root).map_err(|e| e.to_string())
}

struct Update {
    path: PathBuf,
    original: Option<String>,
    merged: String,
    backup: Option<PathBuf>,
}

/// Check the one-time backup location during setup preview too. A directory or an empty
/// placeholder at that path must never be mistaken for a copy of the player's profiles.
fn backup_needed(dir: &Path, name: &str, original: Option<&str>) -> Result<Option<PathBuf>, String> {
    if original.is_none_or(|text| text.trim().is_empty()) {
        return Ok(None);
    }
    let filename = format!("{name}.fclient-backup");
    let path = dir.join(&filename);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => Ok(None),
        Ok(_) => Err(format!("Move {filename} out of the Minecraft folder so FClient can back up your profiles.")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Some(path)),
        Err(e) => Err(format!("Couldn't check {filename}: {e}")),
    }
}

fn prepare(minecraft_dir: &Path, spec: &ProfileSpec, now_iso: &str) -> Result<Vec<Update>, String> {
    let mut updates = Vec::new();
    for (i, name) in FILES.iter().enumerate() {
        let path = minecraft_dir.join(name);
        #[cfg(unix)]
        let path = crate::system::behind_link(path);
        let existing = match fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("Couldn't read {name}: {e}")),
        };
        if existing.is_none() && i > 0 {
            continue; // only the main file is created when missing
        }
        let merged = merge(existing.as_deref().unwrap_or(""), spec, now_iso).map_err(|e| e.replace("launcher_profiles.json", name))?;
        let backup = backup_needed(minecraft_dir, name, existing.as_deref())?;
        updates.push(Update { path, original: existing, merged, backup });
    }
    // The main file can be absent. Create it last, so a failed update never needs to remove a new file.
    updates.sort_by_key(|update| update.original.is_none());
    Ok(updates)
}

/// Check both profile lists before interrupting an open launcher or touching a mod.
pub fn check(minecraft_dir: &Path, spec: &ProfileSpec, now_iso: &str) -> Result<(), String> {
    prepare(minecraft_dir, spec, now_iso).map(|_| ())
}

/// Read again after the launcher closes. Keep the one-time backups separate from this attempt's rollback.
pub fn install(minecraft_dir: &Path, spec: &ProfileSpec, now_iso: &str) -> Result<(), String> {
    let updates = prepare(minecraft_dir, spec, now_iso)?;
    for update in &updates {
        if let (Some(backup), Some(original)) = (&update.backup, &update.original) {
            crate::system::replace_file(backup, original.as_bytes()).map_err(|e| format!("Couldn't back up profiles: {e}"))?;
        }
    }
    commit(&updates)
}

fn commit(updates: &[Update]) -> Result<(), String> {
    for (i, update) in updates.iter().enumerate() {
        let unchanged = match &update.original {
            Some(text) => fs::read_to_string(&update.path).is_ok_and(|value| &value == text),
            None => update.path.try_exists().is_ok_and(|exists| !exists),
        };
        let result = if unchanged {
            crate::system::replace_file(&update.path, update.merged.as_bytes())
                .map_err(|e| format!("Couldn't save the FClient profile: {e}"))
        } else {
            Err("The profile list changed during setup. Close the Minecraft Launcher and try again.".to_string())
        };
        if let Err(reason) = result {
            for prior in updates[..i].iter().rev() {
                if let Some(original) = &prior.original
                    && fs::read_to_string(&prior.path).is_ok_and(|value| value == prior.merged)
                    && crate::system::replace_file(&prior.path, original.as_bytes()).is_ok() { continue; }
                return Err(format!("{reason} Check both profile lists and any .fclient-backup files before retrying."));
            }
            return Err(reason);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;
    use std::fs;

    const NOW: &str = "2026-12-16T22:00:00.000Z";

    fn spec(game_dir: &str) -> ProfileSpec {
        ProfileSpec {
            key: "fclient",
            name: "FClient".into(),
            version_id: "fabric-loader-0.20.1-26.3".into(),
            game_dir: game_dir.into(),
            java_args: "-Xms6G -Xmx6G".into(),
            icon_data_url: "data:image/png;base64,AAAA".into(),
            java_dir: None,
        }
    }

    fn existing() -> String {
        json!({
            "profiles": {
                "latest": {"type": "latest-release", "lastVersionId": "latest-release"},
                "forge": {"name": "forge", "type": "custom", "lastVersionId": "1.20.1-forge-47.4.28",
                          "gameDir": "C:\\Users\\x\\AppData\\Roaming\\.minecraft\\forge-1.20.1"}
            },
            "settings": {"crashAssistance": true},
            "version": 3
        })
        .to_string()
    }

    fn parse(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn java_runtime_release_metadata() {
        let home = temp_dir("java-release");
        fs::create_dir_all(home.join("bin")).unwrap();
        let exe = home.join("bin/javaw.exe");
        fs::write(&exe, []).unwrap();
        assert!(!java25(&exe));
        for (version, valid) in [("21.0.4", false), ("250", false), ("25.0.5", true), ("25", true)] {
            fs::write(home.join("release"), format!("JAVA_VERSION=\"{version}\"\n")).unwrap();
            assert_eq!(java25(&exe), valid);
        }
    }

    #[test]
    fn missing_or_hostile_java_choice_falls_back_to_the_managed_runtime() {
        let home = temp_dir("java-missing");
        fs::create_dir_all(home.join("bin/javaw.exe")).unwrap();
        fs::write(home.join("release"), "JAVA_VERSION=\"25\"\n").unwrap();
        for java in [json!(home.join("gone/javaw.exe")), json!(home.join("bin/javaw.exe")), json!("javaw.exe"), json!("..\\javaw.exe"),
            json!(""), json!("C:"), json!("a\0b"), json!(25), json!(null), json!(["java"])] {
            let text = json!({"profiles": {"fclient": {"javaDir": java}}}).to_string();
            let merged = parse(&merge(&text, &spec("C:\\g"), NOW).unwrap());
            assert!(merged["profiles"]["fclient"].get("javaDir").is_none(), "{java}");
        }
        // Java 25 whose release file is unreadable text counts as missing as well.
        let exe = home.join("ok/bin/javaw.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, []).unwrap();
        fs::write(home.join("ok/release"), [0xff, 0xfe, 0x00]).unwrap();
        assert!(!java25(&exe));
    }

    #[test]
    fn suggested_java_never_replaces_a_working_choice() {
        let spec = ProfileSpec { java_dir: Some("/jdk/bin/java".into()), ..spec("/g") };
        let java = |text: &str| parse(&merge(text, &spec, NOW).unwrap())["profiles"]["fclient"]["javaDir"].clone();
        assert_eq!(java(""), "/jdk/bin/java");
        assert_eq!(java(r#"{"profiles": {"fclient": {"javaDir": "/gone/bin/java"}}}"#), "/jdk/bin/java");
        let mc = temp_dir("java-choice");
        assert!(!has_working_java(&mc, spec.key));
        // This test program stands in for Java: it certainly runs on this computer.
        let exe = mc.join("jdk/bin/java");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        fs::write(mc.join("jdk/release"), "JAVA_VERSION=\"25.0.5\"\n").unwrap();
        let text = json!({"profiles": {"fclient": {"javaDir": exe}}}).to_string();
        assert_eq!(java(&text), json!(exe));
        fs::write(mc.join(FILES[0]), text).unwrap();
        assert!(has_working_java(&mc, spec.key));
    }

    #[test]
    fn merge_never_panics_on_strange_layouts() {
        for text in ["[]", "null", "1", "\"x\"", "{\"profiles\": []}", "{\"profiles\": null}", &"[".repeat(5000), "{\"profiles\": {}", "\u{feff}{}"] {
            assert!(merge(text, &spec("C:\\g"), NOW).is_err(), "{text:.40}");
        }
        for text in ["{}", "{\"settings\": 5}", "{\"profiles\": {\"fclient\": 7}}", " \n"] {
            assert_eq!(parse(&merge(text, &spec("C:\\g"), NOW).unwrap())["profiles"]["fclient"]["name"], "FClient", "{text}");
        }
    }

    #[test]
    fn merge_keeps_other_profiles() {
        let before = parse(&existing());
        let after = parse(&merge(&existing(), &spec("C:\\g"), NOW).unwrap());
        assert_eq!(after["profiles"]["latest"], before["profiles"]["latest"]);
        assert_eq!(after["profiles"]["forge"], before["profiles"]["forge"]);
        assert_eq!(after["settings"]["crashAssistance"], json!(true));
        assert_eq!(after["version"], json!(3));
    }

    #[test]
    fn merge_sets_fields() {
        let after = parse(&merge(&existing(), &spec("C:\\g"), NOW).unwrap());
        let p = &after["profiles"]["fclient"];
        assert_eq!(p["name"], "FClient");
        assert_eq!(p["type"], "custom");
        assert_eq!(p["lastVersionId"], "fabric-loader-0.20.1-26.3");
        assert_eq!(p["gameDir"], "C:\\g");
        assert_eq!(p["javaArgs"], "-Xms6G -Xmx6G");
        assert_eq!(p["icon"], "data:image/png;base64,AAAA");
        assert_eq!(p["lastUsed"], NOW);
        assert_eq!(p["created"], NOW);
    }

    #[test]
    fn an_explicit_launcher_preference_survives_updates() {
        for value in [true, false] {
            let mut custom = parse(&existing());
            custom["settings"]["keepLauncherOpen"] = json!(value);
            let after = parse(&merge(&custom.to_string(), &spec("game"), NOW).unwrap());
            assert_eq!(after["settings"], custom["settings"]);
        }
    }

    #[test]
    fn store_write_failure_restores_the_current_main_list_not_a_stale_backup() {
        let mc = temp_dir("profiles-rollback");
        let main = mc.join(FILES[0]);
        let store = mc.join(FILES[1]);
        fs::write(&main, existing()).unwrap();
        fs::write(&store, existing()).unwrap();
        let backup = mc.join("launcher_profiles.json.fclient-backup");
        fs::write(&backup, "first version").unwrap();
        fs::create_dir(mc.join("launcher_profiles_microsoft_store.json.tmp")).unwrap();
        assert!(install(&mc, &spec("game"), NOW).is_err());
        assert_eq!(fs::read_to_string(&main).unwrap(), existing());
        assert_eq!(fs::read_to_string(&store).unwrap(), existing());
        assert_eq!(fs::read_to_string(&backup).unwrap(), "first version");
    }

    #[test]
    fn an_external_profile_edit_is_preserved_and_the_other_list_recovers() {
        let mc = temp_dir("profiles-edited");
        let main = mc.join(FILES[0]);
        let store = mc.join(FILES[1]);
        fs::write(&main, existing()).unwrap();
        fs::write(&store, existing()).unwrap();
        let updates = prepare(&mc, &spec("game"), NOW).unwrap();
        fs::write(&store, r#"{"profiles":{"new":{}}}"#).unwrap();
        assert!(commit(&updates).unwrap_err().contains("changed"));
        assert_eq!(fs::read_to_string(main).unwrap(), existing());
        assert!(parse(&fs::read_to_string(store).unwrap())["profiles"]["new"].is_object());
    }

    #[test]
    fn merge_closes_minecraft_launcher_after_play() {
        let after = parse(&merge(&existing(), &spec("C:\\g"), NOW).unwrap());
        assert_eq!(after["settings"]["keepLauncherOpen"], json!(false));
        assert_eq!(after["settings"]["crashAssistance"], json!(true));
    }

    #[test]
    fn merge_keeps_created_on_update() {
        let first = merge(&existing(), &spec("C:\\g"), "2026-01-01T00:00:00.000Z").unwrap();
        let after = parse(&merge(&first, &spec("C:\\g"), NOW).unwrap());
        assert_eq!(after["profiles"]["fclient"]["created"], "2026-01-01T00:00:00.000Z");
        assert_eq!(after["profiles"]["fclient"]["lastUsed"], NOW);
    }

    #[test]
    fn merge_empty_file_creates_structure() {
        let after = parse(&merge("  \n", &spec("C:\\g"), NOW).unwrap());
        assert_eq!(after["profiles"]["fclient"]["name"], "FClient");
        assert_eq!(after["version"], json!(3));
    }

    #[test]
    fn merge_rejects_malformed() {
        assert!(merge("{\"profiles\":", &spec("C:\\g"), NOW).is_err());
    }

    #[test]
    fn merge_unicode_path() {
        let dir = "C:\\Users\\BjÃ¸rn Ã†\\AppData\\Roaming\\.fclient";
        let after = parse(&merge(&existing(), &spec(dir), NOW).unwrap());
        assert_eq!(after["profiles"]["fclient"]["gameDir"], dir);
    }

    #[test]
    fn install_updates_store_variant_and_backs_up() {
        let mc = temp_dir("profiles-store");
        fs::write(mc.join("launcher_profiles.json"), existing()).unwrap();
        fs::write(mc.join("launcher_profiles_microsoft_store.json"), existing()).unwrap();
        install(&mc, &spec("C:\\g"), NOW).unwrap();
        for f in ["launcher_profiles.json", "launcher_profiles_microsoft_store.json"] {
            let v = parse(&fs::read_to_string(mc.join(f)).unwrap());
            assert_eq!(v["profiles"]["fclient"]["name"], "FClient", "{f}");
        }
        let backup = fs::read_to_string(mc.join("launcher_profiles.json.fclient-backup")).unwrap();
        assert_eq!(backup, existing());
        assert!(!mc.join("launcher_profiles.json.tmp").exists());
    }

    #[test]
    fn a_blocked_store_backup_stops_setup_before_either_profile_list_changes() {
        for directory in [true, false] {
            let mc = temp_dir("profiles-backup-blocked");
            for name in FILES { fs::write(mc.join(name), existing()).unwrap(); }
            let backup = mc.join("launcher_profiles_microsoft_store.json.fclient-backup");
            if directory { fs::create_dir(&backup).unwrap(); } else { fs::write(&backup, []).unwrap(); }
            let error = check(&mc, &spec("game"), NOW).unwrap_err();
            assert!(error.contains("launcher_profiles_microsoft_store.json.fclient-backup"));
            assert_eq!(install(&mc, &spec("game"), NOW).unwrap_err(), error);
            assert_eq!(backup.is_dir(), directory);
            assert!(!mc.join("launcher_profiles.json.fclient-backup").exists());
            for name in FILES { assert_eq!(fs::read_to_string(mc.join(name)).unwrap(), existing()); }
        }
    }

    #[test]
    fn install_does_not_spend_the_backup_on_an_empty_file() {
        let mc = temp_dir("profiles-empty");
        fs::write(mc.join("launcher_profiles.json"), "").unwrap();
        install(&mc, &spec("C:\\g"), NOW).unwrap();
        assert!(!mc.join("launcher_profiles.json.fclient-backup").exists());
        install(&mc, &spec("C:\\g"), NOW).unwrap();
        assert!(mc.join("launcher_profiles.json.fclient-backup").exists());
    }

    #[test]
    fn install_creates_missing_file_but_not_store_variant() {
        let mc = temp_dir("profiles-missing");
        install(&mc, &spec("C:\\g"), NOW).unwrap();
        assert!(mc.join("launcher_profiles.json").exists());
        assert!(!mc.join("launcher_profiles_microsoft_store.json").exists());
    }

    #[test]
    fn install_leaves_malformed_untouched() {
        let mc = temp_dir("profiles-bad");
        let bad = "{\"profiles\": {\"x\": ";
        fs::write(mc.join("launcher_profiles.json"), bad).unwrap();
        assert!(install(&mc, &spec("C:\\g"), NOW).is_err());
        assert_eq!(fs::read_to_string(mc.join("launcher_profiles.json")).unwrap(), bad);
    }
}
