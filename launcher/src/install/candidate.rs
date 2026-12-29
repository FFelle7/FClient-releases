//! The beta channel's only source: a signed FClient jar in the folder this launcher was opened from.
//! It never asks the internet for a release, so a beta build can't reach stable players or the other way round.

use super::{Asset, file_name, hex, sha256_of};
use crate::config::Channel;
use crate::net::file_error;
use crate::release::{self, Version};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_SIZE: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Candidate {
    pub path: PathBuf,
    pub asset: Asset,
}

pub(super) fn signature_of(jar: &Path) -> Option<Vec<u8>> {
    let mut signature = Vec::new();
    fs::File::open(format!("{}.sig", jar.display())).ok()?.take(65).read_to_end(&mut signature).ok()?;
    Some(signature)
}

pub(super) fn check(channel: &Channel, key: &str, path: &Path, signature: &[u8]) -> Result<Candidate, String> {
    let name = file_name(path);
    if fs::symlink_metadata(path).map_or(true, |m| !m.is_file() || m.len() > MAX_SIZE) {
        return Err(format!("{name} isn't a usable file."));
    }
    let digest = hex(&sha256_of(path).map_err(file_error)?);
    release::verify(channel.signed_as, key, &name, &digest, signature)
        .map_err(|_| format!("{name} isn't a signed {} build. Download the whole ZIP again.", channel.name))?;
    super::named_as_declared(path)?;
    if !release::channel_jar(&name, channel.beta) {
        return Err(format!("{name} has the wrong version for {}.", channel.name));
    }
    Ok(Candidate { path: path.into(), asset: Asset { name, url: String::new(), sha256: Some(digest), sha512: None } })
}

/// The newest valid build next to the launcher. Jars without a `.sig` file are someone's other downloads and are ignored,
/// but if there are signed ones and none is valid, that is an error instead of quietly playing something else.
pub fn find(dir: &Path, channel: &Channel, key: &str) -> Result<Option<Candidate>, String> {
    let mut best: Option<(Version, Candidate)> = None;
    let mut problem = None;
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(version) = Version::of_jar(&file_name(&path)) else { continue };
        let Some(signature) = signature_of(&path) else { continue };
        match check(channel, key, &path, &signature) {
            Ok(candidate) if best.as_ref().is_none_or(|(newest, _)| version > *newest) => best = Some((version, candidate)),
            Ok(_) => {}
            Err(e) => problem = Some(e),
        }
    }
    match (best, problem) {
        (Some((_, candidate)), _) => Ok(Some(candidate)),
        (None, Some(problem)) => Err(problem),
        (None, None) => Ok(None),
    }
}

/// Copies the build next to `dest`, checks the copy and only then moves it there.
pub fn copy(candidate: &Candidate, dest: &Path) -> Result<(), String> {
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let mut output = fs::File::create_new(&part).map_err(file_error)?;
    let copied = fs::File::open(&candidate.path)
        .and_then(|source| std::io::copy(&mut source.take(MAX_SIZE + 1), &mut output))
        .and_then(|_| output.sync_all());
    drop(output);
    let copied = copied
        .map_err(file_error)
        .and_then(|_| super::verify_file(&part, candidate.asset.sha256.as_deref(), None))
        .and_then(|_| fs::rename(&part, dest).map_err(file_error));
    if copied.is_err() {
        let _ = fs::remove_file(&part);
    }
    copied.map_err(|e| format!("Couldn't copy {}: {e}", candidate.asset.name))
}
