//! Fixed launcher settings and the player's memory preference.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

pub const MC_VERSION: &str = "26.3";
pub const LOADER_VERSION: &str = "0.20.1";
pub const RELEASE_REPO: &str = "FFelle7/FClient-releases";

/// Everything the stable and the beta launcher must not share on one computer.
#[derive(Debug)]
pub struct Channel {
    pub beta: bool,
    /// The window, shortcut and program folder.
    pub name: &'static str,
    pub profile_key: &'static str,
    pub profile_name: &'static str,
    /// The game folder inside `.minecraft`.
    pub folder: &'static str,
    /// The launcher's own files in `%LOCALAPPDATA%`.
    pub state: &'static str,
    /// The profile this launcher creates in other launchers.
    pub new_profile: &'static str,
    /// First line of the signed text, so a signature for one channel is worthless in the other.
    pub signed_as: &'static str,
}

pub const STABLE: Channel = Channel {
    beta: false,
    name: "FClient",
    // Previous unsigned previews used 1.3.x. Never install 1.0 over that profile.
    profile_key: "fclient-preview-v7",
    profile_name: "FClient Preview 1.0",
    folder: "fclient-preview-v7",
    state: "FClient Preview Launcher",
    new_profile: "FClient Preview (26.3)",
    signed_as: "FClient-jar-v1",
};

/// Installs only signed builds that came with it, into places of its own. It never looks at the public releases.
pub const BETA: Channel = Channel {
    beta: true,
    name: "FClient Beta",
    profile_key: "fclient-beta",
    profile_name: "FClient Beta",
    folder: "fclient-beta",
    state: "FClient Launcher Beta",
    new_profile: "FClient Beta 26.3",
    signed_as: "FClient-beta-v1",
};

/// Chosen when the launcher is built (`FCLIENT_CHANNEL`), never by a file or setting on the player's computer.
pub const CHANNEL: &Channel = if cfg!(beta_channel) { &BETA } else { &STABLE };

impl Default for &'static Channel {
    fn default() -> Self {
        CHANNEL
    }
}

pub const MEMORY_CHOICES: [u32; 5] = [3, 4, 6, 8, 12];
pub const USER_AGENT: &str = concat!("FClient-Launcher/", env!("CARGO_PKG_VERSION"));

/// The Fabric version id the Minecraft Launcher shows, e.g. `fabric-loader-0.20.1-26.3`.
pub fn version_id() -> String {
    format!("fabric-loader-{LOADER_VERSION}-{MC_VERSION}")
}

/// Treat the player's setting as a ceiling. Matching Xms to Xmx disables ZGC
/// uncommit and keeps even temporary world-loading peaks committed.
pub fn java_args(gb: u32) -> String {
    args(gb, cfg!(target_os = "macos"))
}

/// macOS stops at OpenGL 4.1, which has no direct state access, and borderless capture is for Windows with Vulkan.
/// FClient checks both itself; naming them here keeps them off even if one becomes a default later.
const MAC_GRAPHICS: &str = " -Dfclient.namedFramebufferClear=false -Dfclient.captureBorderless=false";

fn args(gb: u32, mac: bool) -> String {
    format!(
        "-Xms1G -Xmx{gb}G -Xss4m -XX:+UseZGC -XX:ZUncommitDelay=60 -XX:+UseCompactObjectHeaders -XX:+DisableExplicitGC -XX:+PerfDisableSharedMem{}",
        if mac { MAC_GRAPHICS } else { "" }
    )
}

/// A sensible heap for the machine: 6 GB with 16 GB of RAM or more, 4 GB from 8 GB, else 3 GB.
pub fn default_memory_gb(total_ram_bytes: u64) -> u32 {
    // Systems report slightly less than the installed amount, so allow ~5% slack.
    let gib = total_ram_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gib >= 15.0 {
        6
    } else if gib >= 7.5 {
        4
    } else {
        3
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub memory_gb: u32,
}

/// Some Windows editors write a UTF-8 byte order mark when saving preferences.
pub(crate) fn read_preference<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok()
}

impl Settings {
    const FILE: &str = "launcher.json";

    /// Reads `<dir>/launcher.json`; anything missing or unreadable gives `default_gb`.
    pub fn load(dir: &Path, default_gb: u32) -> Settings {
        read_preference::<Self>(&dir.join(Self::FILE))
            .filter(|s| MEMORY_CHOICES.contains(&s.memory_gb))
            .unwrap_or(Settings { memory_gb: default_gb })
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        if !MEMORY_CHOICES.contains(&self.memory_gb) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Choose one of the listed memory limits."));
        }
        std::fs::create_dir_all(dir)?;
        crate::system::replace_file(&dir.join(Self::FILE), serde_json::to_string_pretty(self)?.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn java_args_six() {
        assert_eq!(
            args(6, false),
            "-Xms1G -Xmx6G -Xss4m -XX:+UseZGC -XX:ZUncommitDelay=60 -XX:+UseCompactObjectHeaders -XX:+DisableExplicitGC -XX:+PerfDisableSharedMem"
        );
    }

    #[test]
    fn channels_share_nothing() {
        let all = |c: &Channel| [c.name, c.profile_key, c.folder, c.state, c.new_profile, c.signed_as];
        for (stable, beta) in all(&STABLE).iter().zip(all(&BETA)) {
            assert!(!stable.eq_ignore_ascii_case(beta), "{stable}");
        }
        assert_eq!(CHANNEL.beta, cfg!(beta_channel));
    }

    #[test]
    fn default_memory_by_ram() {
        assert_eq!(default_memory_gb(32 * GIB), 6);
        assert_eq!(default_memory_gb(16 * GIB), 6);
        assert_eq!(default_memory_gb(12 * GIB), 4);
        assert_eq!(default_memory_gb(8 * GIB), 4);
        assert_eq!(default_memory_gb(6 * GIB), 3);
    }

    #[test]
    fn version_id_matches_fabric() {
        assert_eq!(version_id(), "fabric-loader-0.20.1-26.3");
    }

    #[test]
    fn settings_round_trip() {
        let dir = temp_dir("settings");
        Settings { memory_gb: 8 }.save(&dir).unwrap();
        assert_eq!(Settings::load(&dir, 6).memory_gb, 8);
    }

    #[test]
    fn memory_choices_survive_windows_text_edits_and_reject_invalid_updates() {
        let dir = temp_dir("settings-windows");
        let file = dir.join(Settings::FILE);
        std::fs::write(&file, "\u{feff}{\"memory_gb\":8}\r\n").unwrap();
        assert_eq!(Settings::load(&dir, 4).memory_gb, 8);
        assert_eq!(Settings { memory_gb: 0 }.save(&dir).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(Settings::load(&dir, 4).memory_gb, 8);
        for invalid in [r#"{"memory_gb":0}"#, r#"{"memory_gb":"6"}"#, "{"] {
            std::fs::write(&file, invalid).unwrap();
            assert_eq!(Settings::load(&dir, 4).memory_gb, 4);
        }
    }

    #[test]
    fn settings_default_when_missing() {
        let dir = temp_dir("settings-missing");
        assert_eq!(Settings::load(&dir, 4).memory_gb, 4);
    }
}
