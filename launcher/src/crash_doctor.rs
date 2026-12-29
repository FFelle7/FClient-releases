//! Finds the newest crash log and lets crash-doctor.jar explain it, using the Java that Minecraft already installed.
//! The jar redacts the report. Share preview omits additional lines that may contain private details.

use serde::Deserialize;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

const TIMEOUT: Duration = Duration::from_secs(30);
const DOCTOR: &[u8] = include_bytes!("../assets/crash-doctor.jar");

/// The part of the answer a player needs.
#[derive(Debug, Clone, Deserialize)]
pub struct Report {
    pub status: String,
    #[serde(default)]
    signature_id: Option<String>,
    pub issue: String,
    pub likely_cause: String,
    #[serde(rename = "exact_player_fix_steps")]
    pub steps: Vec<String>,
    #[serde(default)]
    pub details: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    environment: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub snippet: String,
    #[serde(default)]
    pub safe_mode_flag: Option<String>,
    #[serde(skip)]
    pub source: String,
}

impl Report {
    fn parse(json: &str) -> Result<Self, String> {
        let mut report: Self = serde_json::from_str(json).map_err(|_| "The answer could not be read.")?;
        if report.signature_id.as_deref() == Some("corrupt_jar") {
            // The checker can pick up an unrelated JAR elsewhere in the log. Only the first
            // line of the excerpt is the actual match. Check setup can confirm the file.
            report.details.retain(|key, file| key != "file"
                || report.snippet.lines().next().is_some_and(|line| line.contains(file.as_str())));
        }
        Ok(report)
    }

    pub fn has_details(&self) -> bool {
        !self.details.is_empty() || !self.environment.is_empty() || !self.snippet.is_empty()
    }

    /// Only catalog text by default. The longer, redacted answer may contain an excerpt and setup details.
    pub fn preview(&self, detailed: bool) -> String {
        let mut text = format!("FClient · {}\n{}", self.issue, self.likely_cause);
        if !detailed { return text; }
        // A support request needs the diagnosis, not instructions meant for the reporting player.
        for (name, value) in self.details.iter().chain(&self.environment) {
            text.push_str(&format!("\n{name} · {}", share_line(value)));
        }
        if !self.snippet.is_empty() {
            text.push_str("\n\nLog excerpt");
            for line in self.snippet.lines() {
                text.push('\n');
                text.push_str(share_line(line));
            }
        }
        // Keep room for a note in chat, counting supplementary Unicode characters as two units.
        let mut units = 0;
        if let Some((at, _)) = text.char_indices().find(|(_, ch)| {
            units += ch.len_utf16();
            units > 1899
        }) {
            text.truncate(at);
            text.push('…');
        }
        text
    }

    pub fn advice(&self) -> Vec<&str> {
        match self.status.as_str() {
            "healthy" if self.signature_id.is_none() => vec!["If the game did close unexpectedly, check crash-reports in the game folder for a newer report.",
                "Check for hs_err_pid files in that folder too. Review any log before sharing it."],
            "unknown" => vec!["Check the selected profile and reproduce the problem once.",
                "Run this check again before restarting. You can also inspect logs/latest.log in the game folder."],
            _ => self.steps.iter().map(|step| match (self.signature_id.as_deref(), step.as_str()) {
                (Some("corrupt_jar"), s) if s.starts_with("Delete the file") => {
                    if self.details.contains_key("file") {
                        "Move the file listed below out of the mods folder only if Check setup confirms it is damaged. Keep it as a backup."
                    } else {
                        "Use Check setup to identify the damaged file. Move only a confirmed damaged file out of the mods folder."
                    }
                }
                (Some("duplicate_mods"), s) if s.starts_with("Open the mods folder") =>
                    "Use Check setup to find the files with the same mod ID, even if they have different names.",
                (Some("duplicate_mods"), s) if s.starts_with("Keep the newest") =>
                    "Keep one copy compatible with this profile. Move the others outside the mods folder as backups.",
                (Some("mod_startup_crash"), s) if s.contains("delete its settings") =>
                    "If it still crashes, close the game and move that mod’s settings file out of the config folder as a backup.",
                (Some("shader_mods_together"), s) if s.starts_with("Delete the Oculus") =>
                    "Move Oculus out of the mods folder. Use Iris for shaders on Fabric.",
                (Some("iris_pack_broken"), s) if s.starts_with("Delete the pack") =>
                    "Move the affected pack out of the shaderpacks folder and download a fresh copy from its official page.",
                (Some("native_library_missing"), s) if s.contains("delete the FClient installation") =>
                    "Check the game files in your usual launcher and run the FClient update for this profile.",
                (Some("disk_full"), s) if s.contains("screenshots") =>
                    "Move old logs and crash reports to another drive. Keep any screenshots you want to save.",
                (Some("heap_too_big" | "out_of_memory_native"), s) if s.contains("lower memory setting") =>
                    "Lower Memory in FClient for the Minecraft Launcher profile and apply the update. For other profiles, lower the memory limit in your usual launcher.",
                (Some("out_of_memory_heap"), s) if s.contains("more memory") =>
                    "Raise Memory one step in FClient for the Minecraft Launcher profile and apply the update. For other profiles, adjust memory in your usual launcher.",
                (_, s) if s.starts_with("Run the FClient Launcher again and press Play.")
                    || s.starts_with("Open FClient Launcher. Choose Install & open launcher") =>
                    "Select this profile in FClient Launcher and install or update its mods. Start the game in your usual launcher.",
                (_, s) if s.contains("post the report below") || s.starts_with("Post the report below") =>
                    "If you need help, review the text in Share preview and describe what you were doing when it happened.",
                (_, s) if s.contains("below") && self.details.is_empty() && self.snippet.is_empty() =>
                    "Review the original log in the game folder to identify the affected mod.",
                (_, s) => s,
            }).collect(),
        }
    }
}

/// Keep the redacted excerpt useful locally, but omit whole lines from the clipboard
/// when an absolute path, link or credential label survives the checker's redaction.
fn share_line(line: &str) -> &str {
    let lower = line.to_ascii_lowercase();
    let absolute = line.split([' ', '\t', '=', '(', '[', '"', '\'', ':']).any(|part| part.starts_with(['/', '\\']));
    if absolute || ["token", "password", "authorization", "cookie", "session id", "bearer ", "--username",
        "--session", "--proxypass", "api_key", "api-key", "secret"]
        .iter().any(|&label| lower.contains(label)) {
        "[line omitted for privacy]"
    } else {
        line
    }
}

fn source_label(path: &Path, age: Option<Duration>) -> String {
    let kind = if path.ends_with("latest.log") { "Latest game log" }
        else if path.file_name().is_some_and(|s| s.to_string_lossy().starts_with("hs_err_pid")) { "Java crash log" }
        else { "Minecraft crash report" };
    match age.map(|elapsed| elapsed.as_secs()) {
        None => kind.to_owned(),
        Some(0..=59) => format!("{kind} · just now"),
        Some(s @ 60..=3599) => format!("{kind} · {} min ago", s / 60),
        Some(s @ 3600..=86399) => format!("{kind} · {} h ago", s / 3600),
        Some(86400..=172799) => format!("{kind} · 1 day ago"),
        Some(s) => format!("{kind} · {} days ago", s / 86400),
    }
}

/// Explains the last crash in `game`, using a Java from one of the `runtimes` folders. The checker itself is kept in `own`.
pub fn check(game: &Path, own: &Path, runtimes: &[PathBuf]) -> Result<Report, String> {
    let log = newest_log(game).ok_or("No log yet. Start the game once first.")?;
    let java = managed_java(runtimes).ok_or("Start Minecraft once so its Java gets installed.")?;
    let jar = own.join("crash-doctor.jar");
    if fs::read(&jar).ok().as_deref() != Some(DOCTOR) {
        fs::create_dir_all(own).and_then(|_| crate::system::replace_file(&jar, DOCTOR)).map_err(|_| "The crash checker could not be saved.")?;
    }
    let age = modified(&log).and_then(|time| time.elapsed().ok());
    let mut report = Report::parse(&diagnose(&java, &jar, &log)?)?;
    report.source = source_label(&log, age);
    Ok(report)
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok().filter(|m| m.is_file())?.modified().ok()
}

fn newest(dir: &Path, matches: impl Fn(&str) -> bool) -> Option<(SystemTime, PathBuf)> {
    fs::read_dir(dir).ok()?.flatten()
        .filter(|e| e.file_name().to_str().is_some_and(&matches))
        .filter_map(|e| Some((modified(&e.path())?, e.path())))
        .max()
}

/// The crash report or hs_err file from the latest session, otherwise latest.log.
fn newest_log(game: &Path) -> Option<PathBuf> {
    let crash = newest(&game.join("crash-reports"), |n| n.ends_with(".txt"));
    let native = newest(game, |n| n.starts_with("hs_err_pid") && n.ends_with(".log"));
    let log = game.join("logs").join("latest.log");
    let last_run = modified(&log);
    match crash.max(native) {
        // An old report says nothing about a newer session. Both files are written within moments of each other.
        Some((time, path)) if last_run.is_none_or(|run| time + Duration::from_secs(120) >= run) => Some(path),
        _ => last_run.map(|_| log),
    }
}

/// Java 17 or newer from the launchers' own folders: `<root>/<component>/<platform>/<component>/bin/java` for the
/// Minecraft Launcher, `<root>/<name>/bin/java` for the Modrinth App and Prism.
fn managed_java(roots: &[PathBuf]) -> Option<PathBuf> {
    let folders = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let shallow = roots.iter().flat_map(|r| folders(r));
    let deep = roots.iter().flat_map(|r| folders(r)).flat_map(|c| folders(&c)).flat_map(|p| folders(&p));
    shallow.chain(deep)
        .flat_map(|home| [home.join("jre.bundle/Contents/Home"), home])
        .filter_map(|home| Some((java_version(&home)?, java_in(&home)?)))
        .filter(|(version, _)| *version >= 17)
        .max().map(|(_, exe)| exe)
}

fn java_in(home: &Path) -> Option<PathBuf> {
    let exe = home.join("bin").join(if cfg!(windows) { "java.exe" } else { "java" });
    exe.is_file().then_some(exe)
}

fn java_version(home: &Path) -> Option<u32> {
    fs::read_to_string(home.join("release")).ok()?.lines()
        .find_map(|l| l.strip_prefix("JAVA_VERSION="))?
        .trim_matches('"').split(['.', '-', '+']).next()?.parse().ok()
}

/// The report as JSON. Errors are short and never contain a path, because paths contain the player's name.
fn diagnose(java: &Path, jar: &Path, log: &Path) -> Result<String, String> {
    let mut command = Command::new(java);
    command.args(["-Xmx512m", "-jar"]).arg(jar).arg("--json").arg(log)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().map_err(|_| "Java could not be started.")?;
    // Read on another thread. A full pipe would otherwise block Java until the timeout.
    let mut pipe = child.stdout.take().ok_or("Java gave no answer.")?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        pipe.read_to_string(&mut text).map(|_| text)
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("The log took too long to check.".into());
            }
        }
    };
    match reader.join() {
        Ok(Ok(text)) if status.success() && text.starts_with('{') => Ok(text),
        _ => Err("The log could not be read.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;

    fn write(path: PathBuf, minutes_ago: u64) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "x").unwrap();
        let time = SystemTime::now() - Duration::from_secs(minutes_ago * 60);
        fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        path
    }

    #[test]
    fn sharing_defaults_to_the_diagnosis_without_log_text_or_setup() {
        let report: Report = serde_json::from_value(serde_json::json!({
            "status":"diagnosed", "issue":"Broken installation", "likely_cause":"A mod is damaged.",
            "exact_player_fix_steps":["Use a new copy."],
            "snippet":"fixture marker", "environment":{"version":"sample setup"}
        })).unwrap();
        assert_eq!(report.preview(false), "FClient · Broken installation\nA mod is damaged.");
        assert!(report.preview(true).contains("fixture marker") && report.preview(true).contains("sample setup"));
        assert!(!report.preview(true).contains("Use a new copy."));
        assert!(!report.preview(false).contains("fixture marker"));
        assert_eq!(report.advice(), vec!["Use a new copy."]);
        let long = Report { snippet: "🏔".repeat(1500), ..report };
        assert!(long.preview(true).ends_with('…'));
        assert!(long.preview(true).encode_utf16().count() <= 1900);
    }

    #[test]
    fn detailed_preview_omits_remaining_paths_links_and_session_lines() {
        let report = Report::parse(&serde_json::json!({
            "status":"diagnosed", "issue":"Crash", "likely_cause":"Mod error",
            "exact_player_fix_steps":[], "details":{"doing":"Reading /opt/private/settings.txt"},
            "environment":{"gpu":"Sample GPU"},
            "snippet":"Error loading <PATH>/mods/sample.jar\nReading C:\\private.txt\nUsing https://example.test/private\nSession Token is private\nCaused by: ZipException"
        }).to_string()).unwrap();
        let text = report.preview(true);
        assert!(!text.contains("private"));
        assert!(text.contains("sample.jar") && text.contains("Sample GPU") && text.contains("ZipException"));
        assert_eq!(text.matches("[line omitted for privacy]").count(), 4);
        assert!(report.snippet.contains("private"), "the local excerpt remains available for review");
    }

    #[test]
    fn unrelated_jar_is_not_identified_as_the_damaged_file() {
        let report = Report::parse(&serde_json::json!({
            "status":"diagnosed", "signature_id":"corrupt_jar", "issue":"Damaged file", "likely_cause":"Bad archive",
            "exact_player_fix_steps":["Delete the file named in the report below from the mods folder."],
            "details":{"file":"other.jar"}, "snippet":"zip END header not found\nLoading other.jar"
        }).to_string()).unwrap();
        assert!(!report.details.contains_key("file"));
        assert!(!report.preview(true).contains("file · other.jar"));
        assert!(report.advice()[0].starts_with("Use Check setup"));
    }

    #[test]
    fn bundled_advice_matches_the_launcher_controls_and_preserves_backups() {
        let mut jar = zip::ZipArchive::new(std::io::Cursor::new(DOCTOR)).unwrap();
        let rules = jar.by_name("dev/felle/crashdoctor/signatures.json").unwrap();
        let catalog: serde_json::Value = serde_json::from_reader(rules).unwrap();
        for rule in catalog["signatures"].as_array().unwrap() {
            let report: Report = serde_json::from_value(serde_json::json!({
                "status": if rule["healthy"] == true { "healthy" } else { "diagnosed" },
                "signature_id":rule["id"], "issue":rule["issue"], "likely_cause":rule["cause"],
                "exact_player_fix_steps":rule["steps"]
            })).unwrap();
            let steps = report.advice().join(" ");
            let lower = steps.to_ascii_lowercase();
            assert!(!lower.contains("press play") && !lower.contains("post the report below") && !lower.contains("delete"), "{steps}");
            match report.signature_id.as_deref().unwrap() {
                "duplicate_mods" | "corrupt_jar" => assert!(steps.contains("Check setup")),
                "mod_startup_crash" => assert!(steps.contains("backup")),
                "out_of_memory_heap" | "out_of_memory_native" | "heap_too_big" => assert!(steps.contains("usual launcher")),
                "opengl_basic_path" | "nvidia_workaround_active" => assert_eq!(steps, report.steps.join(" ")),
                _ => {}
            }
        }
    }

    #[test]
    fn a_log_source_never_displays_a_file_or_account_name() {
        let minutes = |n: u64| Some(Duration::from_secs(n * 60));
        assert_eq!(source_label(Path::new("person/logs/latest.log"), minutes(0)), "Latest game log · just now");
        assert_eq!(source_label(Path::new("person/hs_err_pid302.log"), minutes(9)), "Java crash log · 9 min ago");
        assert_eq!(source_label(Path::new("person/crash-private-name.txt"), minutes(120)), "Minecraft crash report · 2 h ago");
        assert_eq!(source_label(Path::new("person/latest.log"), minutes(1440)), "Latest game log · 1 day ago");
        assert_eq!(source_label(Path::new("person/latest.log"), minutes(3000)), "Latest game log · 2 days ago");
    }

    #[test]
    fn an_unknown_or_healthy_log_suggests_local_steps_instead_of_sending_raw_logs() {
        for status in ["healthy", "unknown"] {
            let report: Report = serde_json::from_value(serde_json::json!({
                "status":status, "issue":"No match", "likely_cause":"Missing text",
                "exact_player_fix_steps":["Send a file."], "discord":"sample"
            })).unwrap();
            assert!(!report.advice().is_empty());
            assert!(report.advice().iter().all(|s| !s.contains("Send")));
        }
    }

    #[test]
    fn picks_the_log_from_the_latest_session() {
        let game = temp_dir("crash-pick");
        assert_eq!(newest_log(&game), None);
        let old = write(game.join("crash-reports/crash-1-client.txt"), 600);
        assert_eq!(newest_log(&game), Some(old));
        let log = write(game.join("logs/latest.log"), 60);
        assert_eq!(newest_log(&game), Some(log));
        let crash = write(game.join("crash-reports/crash-2-client.txt"), 61);
        assert_eq!(newest_log(&game), Some(crash));
        let native = write(game.join("hs_err_pid42.log"), 5);
        assert_eq!(newest_log(&game), Some(native));
    }

    #[test]
    fn picks_the_newest_managed_java() {
        let root = temp_dir("crash-runtime");
        for (name, version) in [("gamma", "17.0.8"), ("epsilon", "25.0.1"), ("legacy", "1.8.0_51"), ("broken", "?")] {
            let home = root.join(name).join("windows-x64").join(name);
            write(home.join("bin").join(if cfg!(windows) { "java.exe" } else { "java" }), 1);
            fs::write(home.join("release"), format!("JAVA_VERSION=\"{version}\"\n")).unwrap();
        }
        assert!(managed_java(&[temp_dir("crash-empty"), root]).unwrap().to_string_lossy().contains("epsilon"));
        assert_eq!(managed_java(&[temp_dir("crash-empty")]), None);
    }

    #[test]
    fn finds_the_java_inside_a_mac_bundle() {
        let root = temp_dir("crash-mac-runtime");
        let home = root.join("epsilon/mac-os-arm64/epsilon/jre.bundle/Contents/Home");
        write(home.join("bin").join(if cfg!(windows) { "java.exe" } else { "java" }), 1);
        fs::write(home.join("release"), "JAVA_VERSION=\"25.0.1\"\n").unwrap();
        assert!(managed_java(&[root]).is_some_and(|java| java.starts_with(&home)));
    }

    #[test]
    fn a_new_player_gets_a_plain_message() {
        let game = temp_dir("crash-new");
        assert!(check(&game, &game, &[]).unwrap_err().starts_with("No log yet"));
        write(game.join("logs/latest.log"), 1);
        assert!(check(&game, &game, &[]).unwrap_err().starts_with("Start Minecraft once"));
        assert!(!game.join("crash-doctor.jar").exists());
    }

    #[test]
    #[ignore = "needs Java 17 or newer in JAVA_HOME"]
    fn explains_a_real_log_and_hides_the_name() {
        let home = PathBuf::from(std::env::var_os("JAVA_HOME").expect("JAVA_HOME"));
        let java = java_in(&home).unwrap();
        let game = temp_dir("crash-real");
        let jar = game.join("crash-doctor.jar");
        fs::write(&jar, DOCTOR).unwrap();
        let log = Path::new(env!("CARGO_MANIFEST_DIR")).join("../discord-bot/crash_doctor/tests/fixtures/corrupt_jar.log");
        let answer = diagnose(&java, &jar, &log).unwrap();
        assert!(answer.contains("\"signature_id\":\"corrupt_jar\"") && !answer.contains("Testy"), "{answer}");
        let report = Report::parse(&answer).unwrap();
        assert!(!report.steps.is_empty() && answer.contains(&report.issue) && !report.likely_cause.is_empty());
        assert!(!report.preview(false).contains("sodium-fabric.jar"));
        assert!(report.preview(true).contains("sodium-fabric.jar"));
        assert!(!report.preview(true).contains("Delete the file"));
        assert!(!report.preview(true).contains("Testy"));
        assert_eq!(report.details.get("file").map(String::as_str), Some("sodium-fabric.jar"));
        assert!(report.advice()[0].starts_with("Move the file"));
        assert!(diagnose(&java, &jar, Path::new("missing.log")).is_err());
        assert!(diagnose(Path::new("no-such-java"), &jar, &log).is_err());
    }
}
