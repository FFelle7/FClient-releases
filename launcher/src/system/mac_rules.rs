//! What the launcher decides on a Mac, kept apart from the calls that need one: these run in every test on Windows too.

use super::Java;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    Arm64,
    X86_64,
}

/// Mojang's name for the Java of each Mac, as used in its runtime folder.
impl Arch {
    fn runtime_folder(self) -> &'static str {
        match self {
            Arch::Arm64 => "mac-os-arm64",
            Arch::X86_64 => "mac-os",
        }
    }
}

/// `~/Library/Application Support/minecraft`: unlike on Windows, without a dot.
pub fn minecraft_dir(home: &Path) -> PathBuf {
    home.join("Library/Application Support/minecraft")
}

/// Keep the profile, update record and running-game detection in the same folder.
pub fn game_dir(home: &Path) -> PathBuf {
    minecraft_dir(home).join(crate::config::CHANNEL.folder)
}

/// Where the Minecraft Launcher gets installed: for everyone, or by a player who isn't an administrator.
pub fn launcher_apps(home: &Path) -> [PathBuf; 2] {
    [PathBuf::from("/Applications/Minecraft.app"), home.join("Applications/Minecraft.app")]
}

/// The Minecraft Launcher itself: the installed app, or the updated copy it keeps in the game folder.
/// Its helpers sit deeper in the bundle and never write profiles. Minecraft's own `java` is somewhere else entirely.
pub fn is_launcher(executable: &str) -> bool {
    let path = executable.to_lowercase();
    ["/minecraft.app/contents/macos/", "/launcher.bundle/contents/macos/"].iter().any(|bundle| {
        path.rsplit_once(bundle).is_some_and(|(before, name)| {
            !name.is_empty() && !name.contains('/')
                && (*bundle != "/launcher.bundle/contents/macos/" || before.contains("/application support/minecraft/"))
        })
    })
}

/// Rows of `ps -o pid=,…=`. `None` when they can't be trusted: every real list contains this launcher (`own`).
/// A program's arguments may contain line breaks, so a row without a number is the rest of the one before.
fn processes(list: &str, own: u32) -> Option<Vec<(u32, &str)>> {
    let rows: Vec<(u32, &str)> = list.lines()
        .filter_map(|row| {
            let row = row.trim();
            let (pid, rest) = row.split_once(' ').unwrap_or((row, ""));
            Some((pid.parse().ok()?, rest.trim_start()))
        })
        .collect();
    rows.iter().any(|(pid, _)| *pid == own).then_some(rows)
}

/// Process ids of the open Minecraft Launcher, from `ps -o pid=,comm=`.
pub fn launcher_pids(list: &str, own: u32) -> Option<Vec<u32>> {
    Some(processes(list, own)?.into_iter().filter(|(_, path)| is_launcher(path)).map(|(pid, _)| pid).collect())
}

/// Whether Minecraft runs from FClient's folder, from `ps -o pid=,command=`. macOS lets anyone replace a jar that is
/// open, so this has to be asked. The list holds the player's access token: it must never reach a message or a file.
pub fn plays_from(list: &str, own: u32, game: &Path) -> Option<bool> {
    let wanted = format!(" --gamedir {}", game.to_string_lossy().to_lowercase());
    Some(processes(list, own)?.iter().any(|(_, command)| {
        let command = command.to_lowercase();
        command.match_indices(&wanted).any(|(at, _)| {
            let rest = &command[at + wanted.len()..];
            rest.is_empty() || rest.starts_with(" -")
        })
    }))
}

/// The processors a program was built for, from the first bytes of the file (Mach-O, or several in one file).
fn built_for(head: &[u8]) -> Vec<Arch> {
    let arch = |bytes: [u8; 4], big: bool| match if big { u32::from_be_bytes(bytes) } else { u32::from_le_bytes(bytes) } {
        0x0100_000C => Some(Arch::Arm64),
        0x0100_0007 => Some(Arch::X86_64),
        _ => None,
    };
    let word = |at: usize| head.get(at..at + 4).and_then(|b| <[u8; 4]>::try_from(b).ok());
    let entry = match word(0) {
        Some([0xCF, 0xFA, 0xED, 0xFE]) => return word(4).and_then(|b| arch(b, false)).into_iter().collect(),
        Some([0xCA, 0xFE, 0xBA, 0xBE]) => 20,
        Some([0xCA, 0xFE, 0xBA, 0xBF]) => 32,
        _ => return vec![],
    };
    // Compiled Java classes begin with the same four bytes, followed by a much larger number.
    let count = word(4).map_or(0, u32::from_be_bytes);
    if count > 16 {
        return vec![];
    }
    (0..count as usize).filter_map(|i| arch(word(8 + i * entry)?, true)).collect()
}

/// Whether `program` runs on this processor without Rosetta.
pub fn runs_natively(program: &Path, arch: Arch) -> bool {
    let mut head = Vec::new();
    fs::File::open(program).is_ok_and(|file| file.take(1024).read_to_end(&mut head).is_ok()) && built_for(&head).contains(&arch)
}

fn children(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path()).collect();
    found.sort();
    found
}

/// Every `bin/java` in the usual places, best kept ones first. `root` is `/` outside of tests.
fn installed_java(root: &Path, home: &Path) -> Vec<PathBuf> {
    let mut homes: Vec<PathBuf> = Vec::new();
    for library in [root.join("Library"), home.join("Library")] {
        homes.extend(children(&library.join("Java/JavaVirtualMachines")).into_iter().map(|jdk| jdk.join("Contents/Home")));
    }
    // Homebrew on Apple silicon, then on Intel. The `opt` link stays valid when Homebrew updates Java.
    for brew in ["opt/homebrew/opt", "usr/local/opt"] {
        homes.extend(["openjdk@25", "openjdk"].map(|name| root.join(brew).join(name).join("libexec/openjdk.jdk/Contents/Home")));
    }
    let support = home.join("Library/Application Support");
    for managed in [home.join(".sdkman/candidates/java"), support.join("PrismLauncher/java"), support.join("ModrinthApp/meta/java_versions")] {
        for java in children(&managed) {
            homes.extend([java.clone(), java.join("Contents/Home"), java.join("jre.bundle/Contents/Home")]);
            homes.extend(children(&java).into_iter()
                .filter(|inner| inner.extension().is_some_and(|ext| ext == "jdk" || ext == "jre"))
                .map(|bundle| bundle.join("Contents/Home")));
        }
    }
    homes.into_iter().map(|java| java.join("bin/java")).collect()
}

/// The Minecraft Launcher brings its own Java 25 for both kinds of Mac, so usually there is nothing to choose.
/// An Intel launcher opened through Rosetta can leave an Intel Java on Apple silicon though; then another one is better.
pub fn choose_java(root: &Path, home: &Path, minecraft: &Path, arch: Arch, java25: &dyn Fn(&Path) -> bool) -> Java {
    let managed = |arch: Arch| {
        let name = "java-runtime-epsilon";
        minecraft.join("runtime").join(name).join(arch.runtime_folder()).join(name).join("jre.bundle/Contents/Home/bin/java")
    };
    if arch == Arch::X86_64 || managed(arch).is_file() || !managed(Arch::X86_64).is_file() {
        return Java::default();
    }
    match installed_java(root, home).into_iter().find(|java| java25(java) && runs_natively(java, arch)) {
        Some(java) => Java { dir: Some(java), note: None },
        None => Java {
            dir: None,
            note: Some("Minecraft uses Java for Intel Macs here, which is slower. Install Java 25 for Apple silicon and press Play again.".into()),
        },
    }
}

/// Whether the player switched FClient to Vulkan. Without that line, or without the file, FClient starts with OpenGL.
pub fn vulkan_chosen(options: &str) -> bool {
    options.lines().filter_map(|line| line.strip_prefix("preferredGraphicsBackend:")).next_back()
        .is_some_and(|value| value.trim().trim_matches('"').eq_ignore_ascii_case("vulkan"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::java25;
    use crate::testutil::temp_dir;

    const HOME: &str = "/Users/bjørn";
    const ARM: [u8; 8] = [0xCF, 0xFA, 0xED, 0xFE, 0x0C, 0, 0, 1];
    const INTEL: [u8; 8] = [0xCF, 0xFA, 0xED, 0xFE, 0x07, 0, 0, 1];

    #[test]
    fn folders_follow_mac_conventions() {
        let home = Path::new(HOME);
        assert_eq!(minecraft_dir(home), home.join("Library").join("Application Support").join("minecraft"));
        assert_eq!(game_dir(home), minecraft_dir(home).join(crate::config::CHANNEL.folder));
        assert!(launcher_apps(home).iter().all(|app| app.ends_with("Applications/Minecraft.app")));
    }

    #[test]
    fn only_the_minecraft_launcher_is_recognised() {
        for yes in [
            "/Applications/Minecraft.app/Contents/MacOS/launcher",
            "/Users/a b/Applications/Minecraft.app/Contents/MacOS/launcher",
            "/applications/minecraft.app/contents/macos/launcher",
            "/private/var/folders/x/T/AppTranslocation/1-2/d/Minecraft.app/Contents/MacOS/launcher",
            "/Users/a/Library/Application Support/minecraft/launcher/launcher.bundle/Contents/MacOS/launcher",
        ] {
            assert!(is_launcher(yes), "{yes}");
        }
        for no in [
            "/Users/a/Library/Application Support/minecraft/runtime/java-runtime-epsilon/mac-os-arm64/java-runtime-epsilon/jre.bundle/Contents/Home/bin/java",
            "/Applications/Minecraft.app/Contents/Frameworks/launcher Helper.app/Contents/MacOS/launcher Helper",
            "/Applications/FClient Launcher.app/Contents/MacOS/FClient-Launcher",
            "/Applications/Not Minecraft.app/Contents/MacOS/launcher",
            "/Applications/Other.app/Contents/launcher.bundle/Contents/MacOS/launcher",
            "/usr/bin/java", "java", "launcher", "/Applications/Minecraft.app/Contents/MacOS/", "",
        ] {
            assert!(!is_launcher(no), "{no}");
        }
    }

    #[test]
    fn process_list_is_only_trusted_when_it_is_complete() {
        let list = "    1 /sbin/launchd\n  501 /Applications/Minecraft.app/Contents/MacOS/launcher\n12345 /tmp/FClient-Launcher\n  502 /usr/bin/java\n";
        assert_eq!(launcher_pids(list, 12345), Some(vec![501]));
        assert_eq!(launcher_pids("12345 /tmp/FClient-Launcher", 12345), Some(vec![]));
        assert_eq!(launcher_pids("  88 \n  89\n  90 sh -c a\nb c\n12345 me\n", 12345), Some(vec![]), "ended programs and line breaks");
        // Not knowing counts as running everywhere this is used.
        for broken in ["", "\n", "ps: illegal option", "1 /sbin/launchd\n", "x12345 /y\n"] {
            assert_eq!(launcher_pids(broken, 12345), None, "{broken:?}");
        }
    }

    #[test]
    fn a_running_game_is_found_by_its_folder() {
        let game = game_dir(Path::new(HOME));
        let folder = game.to_string_lossy().into_owned();
        let running = |command: &str| plays_from(&format!("  7 {command}\n  9 me\n"), 9, &game);
        assert_eq!(running(&format!("/x/bin/java -Xmx4G Main --gameDir {folder} --assetsDir /a --accessToken secret")), Some(true));
        assert_eq!(running(&format!("/x/bin/java Main --gameDir {folder}")), Some(true));
        assert_eq!(running(&format!("/x/bin/java Main --gameDir {folder}-old --assetsDir /a")), Some(false));
        assert_eq!(running(&format!("/x/bin/java Main --gameDir {folder} copy --assetsDir /a")), Some(false));
        assert_eq!(running("/x/bin/java Main --gameDir /Users/a/Library/Application Support/minecraft --assetsDir /a"), Some(false));
        assert_eq!(running(&format!("/usr/bin/open {folder}")), Some(false));
        assert_eq!(plays_from("7 java\n", 9, &game), None);
    }

    fn fat(magic: u8, entry: usize, types: &[u8]) -> Vec<u8> {
        let mut head = vec![0xCA, 0xFE, 0xBA, magic, 0, 0, 0, types.len() as u8];
        for kind in types {
            let mut row = vec![0; entry];
            row[0] = 1;
            row[3] = *kind;
            head.extend(row);
        }
        head
    }

    #[test]
    fn processor_is_read_from_the_program() {
        assert_eq!(built_for(&ARM), [Arch::Arm64]);
        assert_eq!(built_for(&INTEL), [Arch::X86_64]);
        assert_eq!(built_for(&fat(0xBE, 20, &[7, 12])), [Arch::X86_64, Arch::Arm64]);
        assert_eq!(built_for(&fat(0xBF, 32, &[12])), [Arch::Arm64]);
        // Cut off, a Windows program, a script, a compiled Java class, 32-bit Intel.
        for other in [&ARM[..6], b"MZ\x90\0\0\0\0\0", b"#!/bin/sh\n", &[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 69, 0, 0], &fat(0xBE, 20, &[7])[..10],
            &[0xCE, 0xFA, 0xED, 0xFE, 7, 0, 0, 0], b""] {
            assert_eq!(built_for(other), [], "{other:?}");
        }
    }

    fn java(home: &Path, version: &str, head: &[u8]) {
        fs::create_dir_all(home.join("bin")).unwrap();
        fs::write(home.join("bin/java"), head).unwrap();
        fs::write(home.join("release"), format!("JAVA_VERSION=\"{version}\"\n")).unwrap();
    }

    fn managed(minecraft: &Path, folder: &str) -> PathBuf {
        minecraft.join("runtime/java-runtime-epsilon").join(folder).join("java-runtime-epsilon/jre.bundle/Contents/Home")
    }

    #[test]
    fn java_is_found_in_every_usual_place() {
        let places = [
            "Library/Java/JavaVirtualMachines/temurin-25.jdk/Contents/Home",
            "Users/a/Library/Java/JavaVirtualMachines/temurin-25.jdk/Contents/Home",
            "opt/homebrew/opt/openjdk@25/libexec/openjdk.jdk/Contents/Home",
            "usr/local/opt/openjdk/libexec/openjdk.jdk/Contents/Home",
            "Users/a/.sdkman/candidates/java/25.0.5-tem",
            "Users/a/.sdkman/candidates/java/25.0.5-zulu/zulu-25.jdk/Contents/Home",
            "Users/a/Library/Application Support/PrismLauncher/java/java-runtime-epsilon/jre.bundle/Contents/Home",
            "Users/a/Library/Application Support/ModrinthApp/meta/java_versions/zulu25-jre/zulu-25.jre/Contents/Home",
        ];
        for place in places {
            let root = temp_dir("mac-java");
            let (home, java_home) = (root.join("Users/a"), root.join(place));
            let minecraft = minecraft_dir(&home);
            java(&managed(&minecraft, "mac-os"), "25.0.5", &INTEL);
            java(&java_home, "25.0.5", &ARM);
            let found = choose_java(&root, &home, &minecraft, Arch::Arm64, &java25);
            assert_eq!(found, Java { dir: Some(java_home.join("bin/java")), note: None }, "{place}");
        }
    }

    #[test]
    fn java_through_rosetta_is_avoided_or_explained() {
        let root = temp_dir("mac-rosetta");
        let home = root.join("Users/a");
        let minecraft = minecraft_dir(&home);
        let choose = |arch| choose_java(&root, &home, &minecraft, arch, &java25);
        let jdks = root.join("Library/Java/JavaVirtualMachines");
        java(&jdks.join("good.jdk/Contents/Home"), "25.0.5", &ARM);
        assert_eq!(choose(Arch::Arm64), Java::default(), "nothing downloaded yet: the Minecraft Launcher picks the right one");
        java(&managed(&minecraft, "mac-os"), "25.0.5", &INTEL);
        assert!(choose(Arch::Arm64).dir.is_some());
        assert_eq!(choose(Arch::X86_64), Java::default(), "an Intel Mac is fine with it");
        // Wrong version and wrong processor don't help.
        java(&jdks.join("good.jdk/Contents/Home"), "21.0.4", &ARM);
        java(&jdks.join("intel.jdk/Contents/Home"), "25.0.5", &INTEL);
        let none = choose(Arch::Arm64);
        assert!(none.dir.is_none() && none.note.unwrap().contains("Apple silicon"));
        java(&managed(&minecraft, "mac-os-arm64"), "25.0.5", &ARM);
        assert_eq!(choose(Arch::Arm64), Java::default());
    }

    #[test]
    fn opengl_unless_the_player_chose_vulkan() {
        for opengl in ["", "version:5023\nfov:0.0\n", "preferredGraphicsBackend:\"default\"", "preferredGraphicsBackend:\"opengl\"\n",
            "xpreferredGraphicsBackend:\"vulkan\"", "preferredGraphicsBackend:"] {
            assert!(!vulkan_chosen(opengl), "{opengl}");
        }
        assert!(vulkan_chosen("version:5023\r\npreferredGraphicsBackend:\"vulkan\"\r\n"));
    }

    const PLIST: &str = include_str!("../../packaging/macos/Info.plist");

    /// The value after a key, for the flat list of strings and switches this file is.
    fn plist(key: &str) -> Option<&'static str> {
        let rest = PLIST.split_once(&format!("<key>{key}</key>"))?.1.trim_start();
        if rest.starts_with("<true/>") {
            return Some("true");
        }
        Some(rest.strip_prefix("<string>")?.split_once("</string>")?.0)
    }

    #[test]
    fn app_description_is_complete() {
        for (key, value) in [
            ("CFBundleIdentifier", "io.github.ffelle7.fclient-launcher"), ("CFBundleName", "FClient Launcher"), ("CFBundlePackageType", "APPL"),
            ("CFBundleExecutable", "FClient-Launcher"), ("CFBundleIconFile", "FClient"), ("LSMinimumSystemVersion", "11.0"),
            ("NSHighResolutionCapable", "true"), ("CFBundleShortVersionString", "@VERSION@"), ("CFBundleVersion", "@VERSION@"),
        ] {
            assert_eq!(plist(key), Some(value), "{key}");
        }
        assert_eq!(PLIST.matches("<key>").count(), PLIST.matches("</key>").count());
        // A universal app must not be opened through Rosetta on Apple silicon.
        let order = PLIST.split_once("LSArchitecturePriority").unwrap().1;
        assert!(order.find("arm64").unwrap() < order.find("x86_64").unwrap());
        // The script fills in Cargo's version, which has to be a plain number for macOS.
        assert!(env!("CARGO_PKG_VERSION").bytes().all(|b| b.is_ascii_digit() || b == b'.'));
    }
}
