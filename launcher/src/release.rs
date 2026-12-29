//! Which FClient releases this launcher trusts: signed ones, never older than the newest it installed.

use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::path::Path;

/// Set when building the public launcher. Without it, nothing is installed from the network.
pub const PUBLIC_KEY: Option<&str> = option_env!("FCLIENT_RELEASE_PUBLIC_KEY");
/// The oldest release a fresh install accepts, so a signed but outdated jar can't be served to new players.
pub const MINIMUM: Option<&str> = option_env!("FCLIENT_MINIMUM_RELEASE");

/// `signed_as` names the channel, see [`crate::config::Channel`].
pub fn verify(signed_as: &str, key: &str, name: &str, digest: &str, signature: &[u8]) -> Result<(), String> {
    let invalid = || "Invalid FClient release signature or metadata.".to_string();
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit())
        || digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b)) {
        return Err(invalid());
    }
    let mut bytes = [0; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&key[i*2..i*2+2],16).map_err(|_| invalid())?;
    }
    let public = VerifyingKey::from_bytes(&bytes).map_err(|_| invalid())?;
    let message = format!("{signed_as}\n{name}\n{}\n", digest.to_ascii_lowercase());
    public.verify_strict(message.as_bytes(), &Signature::from_slice(signature).map_err(|_| invalid())?)
        .map_err(|_| invalid())
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Number(u64),
    Text(String),
}

/// `1.3.2-beta.1-rc.16` read left to right: every `-` starts an earlier stage of what comes before it,
/// so `1.3.2-beta.1-rc.16` < `1.3.2-beta.1` < `1.3.2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    core: [u64; 4],
    stages: Vec<Vec<Part>>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.split('+').next()?;
        let mut segments = text.split('-');
        let mut core = [0; 4];
        for (i, number) in segments.next()?.split('.').enumerate() {
            *core.get_mut(i)? = digits(number)?;
        }
        let stages = segments
            .map(|stage| {
                stage.split('.').map(|part| {
                    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                        return None;
                    }
                    if part.bytes().all(|b| b.is_ascii_digit()) {
                        return digits(part).map(Part::Number);
                    }
                    Some(Part::Text(part.to_ascii_lowercase()))
                }).collect()
            })
            .collect::<Option<Vec<Vec<Part>>>>()?;
        Some(Version { core, stages })
    }

    /// The version inside a release file name, `FClient-1.4.0.jar`.
    pub fn of_jar(name: &str) -> Option<Version> {
        Version::parse(name.strip_prefix("FClient-")?.strip_suffix(".jar")?)
    }
}

/// Historical previews remain comparable but only canonical channel versions
/// may enter through the signed installer.
pub fn channel_jar(name: &str, beta: bool) -> bool {
    let Some(text) = name.strip_prefix("FClient-").and_then(|v| v.strip_suffix(".jar")) else { return false };
    let (base, rc) = text.split_once("-rc.").map_or((text, None), |(base, rc)| (base, Some(rc)));
    let number = |part: &str| digits(part).is_some_and(|n| n.to_string() == part);
    base.split('.').count() == 3 && base.split('.').all(number)
        && if beta { rc.is_some_and(|n| number(n) && n != "0") } else { rc.is_none() }
}

fn digits(text: &str) -> Option<u64> {
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse().ok())?
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        // The first difference decides; when one runs out of stages first, it is the later version.
        self.core.cmp(&other.core)
            .then_with(|| self.stages.iter().zip(&other.stages).map(|(a, b)| a.cmp(b)).find(|o| o.is_ne()).unwrap_or(Ordering::Equal))
            .then_with(|| other.stages.len().cmp(&self.stages.len()))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The newest signed release this launcher put in place, kept next to the player's settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Installed {
    pub name: String,
    pub sha256: String,
}

impl Installed {
    const FILE: &str = "release.json";

    /// Only a genuinely new installation can proceed without a recorded floor.
    pub fn for_channel(game: &Path, beta: bool) -> Result<Option<Installed>, String> {
        match game.join(Self::FILE).symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(meta) if meta.is_file() && meta.len() <= 4096 => {
                if let Some(record) = Self::load(game).filter(|i| channel_jar(&i.name, beta)) {
                    return Ok(Some(record));
                }
            }
            _ => {}
        }
        Err("Cannot verify this profile's release.json. Restore the original record or choose a separate profile.".into())
    }

    /// Parse the record after its file type has been checked.
    pub(crate) fn load(game: &Path) -> Option<Installed> {
        let text = std::fs::read_to_string(game.join(Self::FILE)).ok()?;
        serde_json::from_str::<Installed>(&text).ok()
            .filter(|i| Version::of_jar(&i.name).is_some()
                && i.name.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b))
                && i.sha256.len() == 64 && i.sha256.bytes().all(|b| b.is_ascii_hexdigit()))
    }

    pub fn save(&self, game: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::system::replace_file(&game.join(Self::FILE), text.as_bytes())
            .map_err(|e| format!("Couldn't record the installed release: {e}"))
    }
}

/// Refuses a correctly signed release that would take the player back in time.
/// The version comes from the file name, which the signature covers.
pub fn check_order(name: &str, digest: &str, installed: Option<&Installed>, minimum: Option<&str>) -> Result<(), String> {
    let version = Version::of_jar(name).ok_or("The FClient release has an unexpected file name.")?;
    if let Some(minimum) = minimum {
        let minimum = Version::parse(minimum).ok_or("This launcher was built with an invalid minimum release.")?;
        if version < minimum {
            return Err("This FClient release is older than this launcher allows.".into());
        }
    }
    let Some(installed) = installed else { return Ok(()) };
    let floor = Version::of_jar(&installed.name).ok_or("The installed release record is invalid.")?;
    match version.cmp(&floor) {
        Ordering::Less => Err("This FClient release is older than the one you already had.".into()),
        Ordering::Equal if !digest.eq_ignore_ascii_case(&installed.sha256) =>
            Err("This FClient release changed without a new version number.".into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;

    const STABLE: &str = config::STABLE.signed_as;

    use crate::testutil::temp_dir;
    use ed25519_dalek::{Signer, SigningKey};
    #[test]
    fn binds_name_and_digest() {
        let signer = SigningKey::from_bytes(&[7;32]);
        let key = signer.verifying_key().to_bytes().map(|b|format!("{b:02x}")).concat();
        let digest = "a".repeat(64);
        let sig = signer.sign(format!("FClient-jar-v1\nFClient.jar\n{digest}\n").as_bytes()).to_bytes();
        assert!(verify(STABLE, &key,"FClient.jar",&digest,&sig).is_ok());
        assert!(verify(STABLE, &key,"FClient2.jar",&digest,&sig).is_err());
        assert!(verify(STABLE, &key,"FClient.jar",&"b".repeat(64),&sig).is_err());
        assert!(verify(STABLE, &key,"FClient.jar",&digest,&sig[..63]).is_err());
        assert!(verify(STABLE, "","FClient.jar",&digest,&sig).is_err());
    }

    #[test]
    fn rejects_hostile_keys_names_and_signatures_without_panicking() {
        let signer = SigningKey::from_bytes(&[7;32]);
        let key = signer.verifying_key().to_bytes().map(|b|format!("{b:02x}")).concat();
        let digest = "a".repeat(64);
        let sig = signer.sign(format!("FClient-jar-v1\nFClient-1.jar\n{digest}\n").as_bytes()).to_bytes();
        // The identity point makes any signature "valid" for lenient verifiers.
        let small_order = format!("01{}", "00".repeat(31));
        for bad in [small_order.as_str(), &"0".repeat(64), &"f".repeat(64), &"é".repeat(32), &"g".repeat(64), &key[..62]] {
            assert!(verify(STABLE, bad, "FClient-1.jar", &digest, &sig).is_err(), "{bad}");
            assert!(verify(STABLE, bad, "FClient-1.jar", &digest, &[0; 64]).is_err(), "{bad}");
        }
        for bad in ["FClient-1.jar\n", "FClient-1.jar\nevil", "../FClient-1.jar", "FClient 1.jar", "FClïent.jar"] {
            assert!(verify(STABLE, &key, bad, &digest, &sig).is_err(), "{bad:?}");
        }
        let mut long = sig.to_vec();
        long.push(0);
        assert!(verify(STABLE, &key, "FClient-1.jar", &digest, &long).is_err());
        assert!(verify(STABLE, &key, "FClient-1.jar", &digest, &[]).is_err());
        let mut flipped = sig;
        flipped[63] ^= 0x80;
        assert!(verify(STABLE, &key, "FClient-1.jar", &digest, &flipped).is_err());
        assert!(verify(STABLE, &key, "FClient-1.jar", &digest.to_uppercase(), &sig).is_ok(), "GitHub may use either case");
    }

    #[test]
    fn no_changed_bit_and_no_other_key_is_accepted() {
        let signer = SigningKey::from_bytes(&[7;32]);
        let key = signer.verifying_key().to_bytes().map(|b|format!("{b:02x}")).concat();
        let (name, digest) = ("FClient-1.4.0.jar", "a".repeat(64));
        let message = |name: &str| format!("FClient-jar-v1\n{name}\n{digest}\n");
        let sig = signer.sign(message(name).as_bytes()).to_bytes();
        assert!(verify(STABLE, &key, name, &digest, &sig).is_ok());
        for bit in 0..512 {
            let mut forged = sig;
            forged[bit / 8] ^= 1 << (bit % 8);
            assert!(verify(STABLE, &key, name, &digest, &forged).is_err(), "bit {bit}");
        }
        let other = SigningKey::from_bytes(&[8;32]).sign(message(name).as_bytes()).to_bytes();
        assert!(verify(STABLE, &key, name, &digest, &other).is_err());
        // A real signature for one file can't be moved to another version, case or format.
        for wrong in ["FClient-1.4.1.jar", "FClient-1.4.jar", "fclient-1.4.0.jar", "FClient-1.4.0+1.jar"] {
            assert!(verify(STABLE, &key, wrong, &digest, &sig).is_err(), "{wrong}");
        }
        for text in [format!("{name}\n{digest}\n"), format!("FClient-jar-v2\n{name}\n{digest}\n"), message(name).trim_end().to_string()] {
            assert!(verify(STABLE, &key, name, &digest, &signer.sign(text.as_bytes()).to_bytes()).is_err(), "{text:?}");
        }
    }

    #[test]
    fn version_order_is_consistent_for_unequal_lengths() {
        let versions: Vec<Version> = ["1.0", "1.0-a", "1.0-a-b", "1.0-a-b-c", "1.0-a.1", "1.0-1", "1.0-1-a", "1.1"]
            .iter().map(|v| Version::parse(v).unwrap()).collect();
        for a in &versions {
            assert_eq!(a.cmp(a), Ordering::Equal);
            for b in &versions {
                assert_eq!(a.cmp(b), b.cmp(a).reverse(), "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn versions_follow_the_release_history() {
        let ordered = ["0.9.9", "1.0.0-rc.2", "1.0.0-rc.10", "1.0.0", "1.0.1", "1.3.2-beta.1-rc.6", "1.3.2-beta.1-rc.16",
            "1.3.2-beta.1-rc.21", "1.3.2-beta.1-rc.21.wave.2.80", "1.3.2-beta.1", "1.3.2-beta.2", "1.3.2-rc.1", "1.3.2", "1.10.0"];
        for pair in ordered.windows(2) {
            assert!(Version::parse(pair[0]).unwrap() < Version::parse(pair[1]).unwrap(), "{pair:?}");
        }
        assert_eq!(Version::parse("1.2"), Version::parse("1.2.0"));
        assert_eq!(Version::parse("1.2.0+build.7"), Version::parse("1.2.0"));
        for bad in ["", "v1", "1..2", "1.2.3.4.5", "1.0-", "1.0-rc..1", "-1", "99999999999999999999", "1.0-é", "1. 0"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert!(Version::of_jar("FClient-1.0.0.jar").is_some());
        for bad in ["FClient.jar", "fclient-1.0.0.jar", "FClient-latest.jar", "FClient-1.0.0.zip"] {
            assert_eq!(Version::of_jar(bad), None, "{bad}");
        }
    }

    #[test]
    fn shipped_and_planned_versions_only_go_up() {
        let data: serde_json::Value = serde_json::from_str(include_str!("../version-vectors.json")).unwrap();
        for (name, beta) in [("stable", false), ("beta", true)] {
            for (group, ok) in [("accept", true), ("reject", false)] {
                for candidate in data[name][group].as_array().unwrap() {
                    let file = format!("FClient-{}.jar", candidate.as_str().unwrap());
                    assert_eq!(channel_jar(&file, beta), ok, "{name} {file}");
                }
            }
        }
        let list = |key: &str| -> Vec<String> { serde_json::from_value(data[key].clone()).unwrap() };
        let all = [list("shipped"), list("planned")].concat();
        assert!(all.len() > 25);
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate() {
                assert_eq!(Version::parse(a).unwrap().cmp(&Version::parse(b).unwrap()), i.cmp(&j), "{a} {b}");
            }
        }
        // Whoever has any shipped build recorded can install every planned one, and nobody is taken back.
        let digest = "a".repeat(64);
        for old in list("shipped") {
            let have = Installed { name: format!("FClient-{old}.jar"), sha256: "b".repeat(64) };
            for new in list("planned") {
                let new = Installed { name: format!("FClient-{new}.jar"), sha256: digest.clone() };
                assert!(check_order(&new.name, &digest, Some(&have), None).is_ok());
                assert!(check_order(&have.name, &have.sha256, Some(&new), None).is_err());
            }
        }
        // The separate 1.0 profile never resets the floor on an existing preview install.
        assert!(check_order("FClient-1.0.0.jar", &digest, Some(&Installed { name: "FClient-1.3.0.jar".into(), sha256: digest.clone() }), None).is_err());
    }

    #[test]
    fn refuses_replayed_and_replaced_releases() {
        let digest = "a".repeat(64);
        let have = Installed { name: "FClient-1.4.0.jar".into(), sha256: digest.clone() };
        assert!(check_order("FClient-1.4.1.jar", &"b".repeat(64), Some(&have), None).is_ok());
        assert!(check_order("FClient-1.4.0.jar", &digest.to_uppercase(), Some(&have), None).is_ok(), "repair");
        assert!(check_order("FClient-1.4.0.jar", &"b".repeat(64), Some(&have), None).is_err());
        assert!(check_order("FClient-1.4.0+2.jar", &"b".repeat(64), Some(&have), None).is_err());
        assert!(check_order("FClient-1.3.9.jar", &digest, Some(&have), None).is_err());
        assert!(check_order("FClient-1.4.0-rc.9.jar", &digest, Some(&have), None).is_err());
        assert!(check_order("FClient-latest.jar", &digest, None, None).is_err());
        assert!(check_order("FClient-1.0.0.jar", &digest, None, None).is_ok());
        assert!(check_order("FClient-1.0.0.jar", &digest, None, Some("1.0.0")).is_ok());
        assert!(check_order("FClient-1.0.0-rc.1.jar", &digest, None, Some("1.0.0")).is_err());
        assert!(check_order("FClient-1.0.0.jar", &digest, None, Some("oops")).is_err());
    }

    #[test]
    fn installed_record_survives_restarts_and_ignores_damage() {
        let game = temp_dir("release-record");
        assert_eq!(Installed::load(&game), None);
        let record = Installed { name: "FClient-1.4.0.jar".into(), sha256: "c".repeat(64) };
        record.save(&game).unwrap();
        assert_eq!(Installed::load(&game), Some(record));
        for bad in ["", "{", r#"{"name":"x","sha256":"y"}"#, r#"{"name":"FClient-1.jar","sha256":"short"}"#] {
            std::fs::write(game.join("release.json"), bad).unwrap();
            assert_eq!(Installed::load(&game), None, "{bad}");
        }
    }

    #[test]
    fn embedded_release_settings_are_usable() {
        if let Some(key) = PUBLIC_KEY {
            let bytes: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&key[i*2..i*2+2], 16).unwrap()).collect();
            let key = VerifyingKey::from_bytes(&bytes.try_into().unwrap()).expect("not an Ed25519 public key");
            assert!(!key.is_weak());
        }
        if let Some(minimum) = MINIMUM {
            Version::parse(minimum).expect("not a version");
        }
    }

    #[test]
    #[ignore = "requires Node and FCLIENT_TEST_JAR pointing to a local review build"]
    fn accepts_node_signature() {
        let out = std::process::Command::new("node")
            .args(["../tools/sign-release.mjs", &std::env::var("FCLIENT_TEST_JAR").unwrap(), if config::CHANNEL.beta { "beta" } else { "stable" }, "--self-test"])
            .output().unwrap();
        assert!(out.status.success());
        let (own, other) = if config::CHANNEL.beta { (&config::BETA, &config::STABLE) } else { (&config::STABLE, &config::BETA) };
        let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let sig: Vec<u8> = serde_json::from_value(data["signature"].clone()).unwrap();
        let (hex, name, digest) = (data["hex"].as_str().unwrap(), data["name"].as_str().unwrap(), data["digest"].as_str().unwrap());
        verify(own.signed_as, hex, name, digest, &sig).unwrap();
        if own.beta {
            crate::install::tests::install_signed_beta(hex, name, digest, &sig);
        }
        assert!(verify(other.signed_as, hex, name, digest, &sig).is_err(), "signed for the other channel");
        // The same signature must not carry over to another version of the file.
        assert!(verify(own.signed_as, hex, &name.replace("FClient-", "FClient-9"), digest, &sig).is_err());
    }
}
