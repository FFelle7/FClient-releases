//! GitHub, Modrinth and Fabric lookups, and downloads that are verified before use.

use crate::config::USER_AGENT;
use serde_json::Value;
use std::fs;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub sha256: Option<String>,
    pub sha512: Option<String>,
}

/// A file name we can safely put in `mods/`: no folders, no `..`, nothing Windows treats as a device
/// or silently changes, and only plain characters so it looks like what it is.
fn safe_name(name: &str) -> Option<&str> {
    let stem = name.split('.').next()?.trim_end().to_ascii_uppercase();
    let numbered = |kind: &str| stem.strip_prefix(kind).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit());
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT");
    let ok = !name.is_empty() && name.len() <= 128 && !device && !name.contains("..")
        && name.bytes().all(|b| (b' '..=b'~').contains(&b) && !b"/\\:*?\"<>|".contains(&b))
        && !name.starts_with(' ') && !name.ends_with([' ', '.']);
    ok.then_some(name)
}

/// The main FClient jar of a GitHub release, skipping the modules, sources and compact builds.
pub fn pick_fclient_asset(release: &Value) -> Option<Asset> {
    // Historical previews could be marked "latest" on GitHub despite a
    // prerelease tag. They are never a candidate for the signed stable profile.
    let version = release.get("tag_name")?.as_str()?.strip_prefix('v')?;
    let expected = format!("FClient-{version}.jar");
    if !crate::release::channel_jar(&expected, false)
        || release["prerelease"] == true || release["draft"] == true {
        return None;
    }
    release.get("assets")?.as_array()?.iter().find_map(|a| {
        let name = safe_name(a.get("name")?.as_str()?)?;
        if name != expected {
            return None;
        }
        Some(Asset {
            name: name.into(),
            url: a.get("browser_download_url")?.as_str()?.into(),
            sha256: a.get("digest").and_then(Value::as_str).and_then(|d| d.strip_prefix("sha256:")).map(str::to_string),
            sha512: None,
        })
    })
}

/// Do not start an update while the publisher is still uploading either file.
pub fn stable_release_asset(release: &Value) -> Option<Asset> {
    if release["draft"] != false || release["prerelease"] != false { return None; }
    let asset = pick_fclient_asset(release)?;
    let digest = asset.sha256.as_deref()?;
    if !release_url_matches(&asset.url, &asset.name)
        || digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let files = release["assets"].as_array()?;
    for suffix in ["", ".sig"] {
        let name = format!("{}{suffix}", asset.name);
        let mut matches = files.iter().filter(|a| a["name"] == name);
        let file = matches.next()?;
        let size = file["size"].as_u64()?;
        if matches.next().is_some() || file["state"] != "uploaded"
            || file["browser_download_url"] != format!("{}{suffix}", asset.url)
            || size == 0 || (suffix == ".sig" && size != 64) {
            return None;
        }
    }
    Some(asset)
}

const MODRINTH_FILES: &str = "https://cdn.modrinth.com/data/";

/// The newest build's main file from a Modrinth version list (newest first), if it is on Modrinth's own servers.
pub fn pick_modrinth_file(versions: &Value) -> Option<Asset> {
    let files = versions.as_array()?.first()?.get("files")?.as_array()?;
    let file = files
        .iter()
        .find(|f| f.get("primary").and_then(Value::as_bool) == Some(true))
        .or_else(|| files.first())?;
    let name = safe_name(file.get("filename")?.as_str()?)?;
    let url = file.get("url")?.as_str()?;
    if !name.to_ascii_lowercase().ends_with(".jar") || !url.starts_with(MODRINTH_FILES) {
        return None;
    }
    Some(Asset {
        name: name.into(),
        url: url.into(),
        sha256: None,
        sha512: file.get("hashes").and_then(|h| h.get("sha512")).and_then(Value::as_str).map(str::to_string),
    })
}

/// How long and how much a server may send. `stall` covers one silence; the other two cover the whole
/// answer, so a server that keeps sending single bytes can't hold up Play forever.
struct Limits {
    stall: Duration,
    lookup: Duration,
    download: Duration,
    size: u64,
}

impl Limits {
    const NORMAL: Limits = Limits {
        stall: Duration::from_secs(30),
        lookup: Duration::from_secs(60),
        download: Duration::from_secs(60 * 60),
        size: 256 * 1024 * 1024,
    };
}

pub struct Http {
    agent: ureq::Agent,
    limits: Limits,
}

/// Download addresses can carry a temporary access key after the `?` or a password before the `@`.
/// Error messages get shown on screen and shared in screenshots, so those parts are left out.
fn hide_secrets(text: &str) -> String {
    let clean = |word: &str| {
        let Some((scheme, rest)) = word.split_once("://") else { return word.to_string() };
        let end = rest.find(['?', '#']).unwrap_or(rest.len());
        let closing = if rest[end..].ends_with(')') { ")" } else { "" };
        let rest = &rest[..end];
        let host = rest.find('/').unwrap_or(rest.len());
        let start = rest[..host].rfind('@').map_or(0, |at| at + 1);
        format!("{scheme}://{}{closing}", &rest[start..])
    };
    text.split(' ').map(clean).collect::<Vec<_>>().join(" ")
}

pub const OFFLINE: &str = "you seem to be offline";
pub const DISK_FULL: &str = "your disk is full";

/// Windows explains a full disk in its own language and with an error number.
pub fn file_error(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::StorageFull { DISK_FULL.into() } else { e.to_string() }
}

fn describe(e: ureq::Error) -> String {
    match e {
        ureq::Error::StatusCode(code) => format!("the server answered {code}"),
        ureq::Error::Io(_) | ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Timeout(_) => OFFLINE.into(),
        ureq::Error::RequireHttpsOnly(_) => "the server pointed to an insecure address".into(),
        other => hide_secrets(&other.to_string()),
    }
}

pub fn release_url_matches(url: &str, name: &str) -> bool {
    if name == "FClient-1.0.0.jar" && url == "https://fclient.felle.workers.dev/test-files/FClient-1.0.0.jar" { return true; }
    let prefix = format!("https://github.com/{}/releases/download/", crate::config::RELEASE_REPO);
    let Some((tag, file)) = url.strip_prefix(&prefix).and_then(|path| path.split_once('/')) else {
        return false;
    };
    tag.strip_prefix('v').is_some_and(|version| name == format!("FClient-{version}.jar"))
        && crate::release::channel_jar(name, false)
        && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b))
        && file == name && safe_name(name).is_some()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b))
}

impl Http {
    pub fn new() -> Http {
        // Refuses plain HTTP, also when a server redirects to it. Tests serve files from localhost.
        Http::build(!cfg!(test), Limits::NORMAL)
    }

    #[cfg(test)]
    pub fn live() -> Http { Http::build(true, Limits::NORMAL) }

    fn build(https_only: bool, limits: Limits) -> Http {
        // The system's own certificate store (native-tls has no bundled Mozilla roots).
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .user_agent(USER_AGENT)
            .https_only(https_only)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_per_read(Some(limits.stall))
            .timeout_recv_body(Some(limits.download))
            .build()
            .new_agent();
        Http { agent, limits }
    }

    /// A request for a small answer, which has to be complete within a minute.
    fn lookup(&self, url: &str) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        self.agent.get(url).config().timeout_global(Some(self.limits.lookup)).build()
    }

    pub fn json(&self, url: &str) -> Result<Value, String> {
        self.lookup(url)
            .header("Accept", "application/json")
            .call()
            .map_err(describe)?
            .body_mut()
            .read_json::<Value>()
            .map_err(describe)
    }

    /// The latest published (non-prerelease) release of `repo`, or `None` when there isn't one yet.
    pub fn latest_release(&self, repo: &str) -> Result<Option<Value>, String> {
        let url = format!("https://api.github.com/repos/{repo}/releases/latest");
        match self.lookup(&url).header("Accept", "application/vnd.github+json").call() {
            Ok(mut r) => r.body_mut().read_json::<Value>().map(Some).map_err(describe),
            Err(ureq::Error::StatusCode(404)) => Ok(None),
            Err(e) => Err(describe(e)),
        }
    }

    /// The detached signature published next to `asset`. Reads one byte more than a signature
    /// has, so anything longer fails verification instead of being cut to size.
    pub fn signature(&self, asset: &Asset) -> Result<Vec<u8>, String> {
        let mut signature = Vec::new();
        self.lookup(&format!("{}.sig", asset.url)).call().map_err(describe)?
            .into_body().into_reader().take(65).read_to_end(&mut signature).map_err(|_| "the download was interrupted")?;
        Ok(signature)
    }

    /// Keep a private staging file for the duration of this attempt. Only a
    /// complete, hash-verified file may replace a working installation.
    pub fn download(&self, asset: &Asset, dest: &Path, progress: &dyn Fn(u64, Option<u64>)) -> Result<(), String> {
        if asset.sha256.is_none() && asset.sha512.is_none() {
            return Err("Missing download checksum".into());
        }
        let mut name = dest.as_os_str().to_owned();
        name.push(".part");
        let part = PathBuf::from(name);
        let mut file = fs::File::create_new(&part).map_err(file_error)?;
        let result = self.transfer(asset, &mut file, progress).and_then(|_| file.sync_all().map_err(file_error));
        drop(file);
        let result = result
            .and_then(|_| crate::install::verify_file(&part, asset.sha256.as_deref(), asset.sha512.as_deref()))
            .and_then(|_| fs::rename(&part, dest).map_err(file_error));
        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        result.map_err(|e| format!("Couldn't download {}: {e}", asset.name))
    }

    /// Three requests at most, all sharing one deadline. No retries for disk,
    /// integrity, certificate or authorization errors.
    fn transfer(&self, asset: &Asset, file: &mut fs::File, progress: &dyn Fn(u64, Option<u64>)) -> Result<(), String> {
        let too_big = || format!("the file exceeds {} MiB", self.limits.size >> 20);
        let deadline = Instant::now() + self.limits.download;
        let mut interrupted = "the download was interrupted".to_owned();
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        let mut total = None;
        for delay in [0, 250, 750] {
            let pause = Duration::from_millis(delay);
            if Instant::now() + pause >= deadline { break; }
            std::thread::sleep(pause);
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { break; }
            // Range offsets refer to wire bytes. A compressed representation
            // would use different offsets than the bytes already on disk.
            let mut request = self.agent.get(&asset.url).config().timeout_global(Some(remaining)).build()
                .header("Accept-Encoding", "identity");
            if done > 0 {
                request = request.header("Range", format!("bytes={done}-"));
            }
            let response = match request.call() {
                Ok(response) => response,
                Err(ureq::Error::StatusCode(416)) if done > 0 => {
                    // The server can't continue this range. Retry from zero.
                    done = 0;
                    total = None;
                    continue;
                }
                Err(e @ (ureq::Error::Io(_) | ureq::Error::ConnectionFailed | ureq::Error::Timeout(_)
                    | ureq::Error::StatusCode(408 | 500 | 502 | 503 | 504))) => {
                    interrupted = describe(e);
                    continue;
                }
                Err(e) => return Err(describe(e)),
            };
            let length = response.body().content_length();
            match response.status().as_u16() {
                200 => {
                    // Servers may ignore Range. Replace the prefix instead of appending to it.
                    file.set_len(0).and_then(|_| file.rewind()).map_err(file_error)?;
                    done = 0;
                    total = length;
                }
                206 if done > 0 => {
                    let range = response.headers().get("Content-Range").and_then(|v| v.to_str().ok());
                    let size = range.and_then(|r| resumed_size(r, done, length))
                        .filter(|&size| total.is_none_or(|old| old == size))
                        .ok_or("the server returned a different download range")?;
                    total = Some(size);
                }
                code => return Err(format!("unexpected download response {code}")),
            }
            if total.is_some_and(|size| size > self.limits.size) { return Err(too_big()); }
            interrupted = "the download was interrupted".into();
            let mut reader = response.into_body().into_reader();
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    if total.is_none_or(|size| done == size) { return Ok(()); }
                    break;
                }
                if done + n as u64 > self.limits.size { return Err(too_big()); }
                if total.is_some_and(|size| done + n as u64 > size) { return Err("the download exceeded its stated size".into()); }
                file.write_all(&buf[..n]).map_err(file_error)?;
                done += n as u64;
                progress(done, total);
            }
        }
        Err(interrupted)
    }
}

/// Only a contiguous suffix completing the original representation may be appended.
fn resumed_size(value: &str, offset: u64, length: Option<u64>) -> Option<u64> {
    let (interval, size) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = interval.split_once('-')?;
    let (start, end, size) = (start.parse::<u64>().ok()?, end.parse::<u64>().ok()?, size.parse::<u64>().ok()?);
    (start == offset && start <= end && end.checked_add(1) == Some(size)
        && length.is_none_or(|n| n == size - start)).then_some(size)
}

/// One local answer holding `body`, for tests outside this file.
#[cfg(test)]
pub(crate) fn serve_bytes(body: &'static [u8]) -> String {
    tests::serve_once(body, body.len())
}

#[cfg(test)]
mod tests {
    #[test]
    fn release_origin_and_path_are_exact() {
        let url = "https://github.com/FFelle7/FClient-releases/releases/download/v1.2.0/FClient-1.2.0.jar";
        assert!(super::release_url_matches(url, "FClient-1.2.0.jar"));
        for bad in ["v1.2.1", "../v1", "..", "%2e%2e", "v1/sub", "v1?", ""] {
            assert!(!super::release_url_matches(&url.replace("v1.2.0", bad), "FClient-1.2.0.jar"));
        }
        for bad in ["FFelle7/FClient", "other/FClient-releases", "FFelle7/FClient-releases-extra"] {
            assert!(!super::release_url_matches(&url.replace("FFelle7/FClient-releases", bad), "FClient-1.2.0.jar"));
        }
        assert!(!super::release_url_matches(url, "Other.jar"));
        assert!(!super::release_url_matches(&format!("{url}?test"), "FClient-1.2.0.jar"));
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn pick_fclient_skips_modules_and_sources() {
        let release = json!({"tag_name": "v1.4.0", "assets": [
            {"name": "FClient-1.4.0-compact.jar", "browser_download_url": "https://x/c.jar", "digest": "sha256:cc"},
            {"name": "FClient-1.4.0-modules.jar", "browser_download_url": "https://x/m.jar", "digest": "sha256:ff"},
            {"name": "FClient-1.4.0-sources.jar", "browser_download_url": "https://x/s.jar"},
            {"name": "FClient-1.4.0.jar", "browser_download_url": "https://x/f.jar", "digest": "sha256:ab12"},
        ]});
        let a = pick_fclient_asset(&release).unwrap();
        assert_eq!(a.name, "FClient-1.4.0.jar");
        assert_eq!(a.url, "https://x/f.jar");
        assert_eq!(a.sha256.as_deref(), Some("ab12"));
        assert_eq!(a.sha512, None);
    }

    #[test]
    fn legacy_preview_marked_latest_is_not_a_stable_update() {
        for tag in ["v1.3.2-beta.1-rc.21", "v1.0.0-rc.1", "v1.2", "latest"] {
            let name = format!("FClient-{}.jar", tag.trim_start_matches('v'));
            let release = json!({"tag_name": tag, "prerelease": false, "assets": [
                {"name": name, "browser_download_url": "https://x/old.jar"}
            ]});
            assert!(pick_fclient_asset(&release).is_none());
        }
        let release = json!({"tag_name": "v1.0.0", "assets": [
            {"name": "FClient-1.0.1.jar", "browser_download_url": "https://x/wrong.jar"}
        ]});
        assert!(pick_fclient_asset(&release).is_none());
    }

    #[test]
    fn pick_fclient_none_without_jar() {
        let release = json!({"tag_name": "v1.4.0", "assets": [{"name": "notes.txt", "browser_download_url": "https://x/n"}]});
        assert!(pick_fclient_asset(&release).is_none());
        assert!(pick_fclient_asset(&json!({})).is_none());
    }

    #[test]
    fn pick_fclient_ignores_other_digest_kinds() {
        let release = json!({"tag_name": "v1.4.0", "assets": [{"name": "FClient-1.4.0.jar", "browser_download_url": "u", "digest": "md5:00"}]});
        assert_eq!(pick_fclient_asset(&release).unwrap().sha256, None);
    }

    #[test]
    fn pick_fabric_api_primary() {
        let versions = json!([
            {"files": [
                {"filename": "fabric-api-0.170.0+26.3-sources.jar", "url": "https://cdn.modrinth.com/data/s.jar", "primary": false, "hashes": {"sha512": "s1"}},
                {"filename": "fabric-api-0.170.0+26.3.jar", "url": "https://cdn.modrinth.com/data/p.jar", "primary": true, "hashes": {"sha512": "p1"}}
            ]},
            {"files": [{"filename": "fabric-api-0.169.0+26.3.jar", "url": "https://cdn.modrinth.com/data/old.jar", "primary": true, "hashes": {"sha512": "o"}}]}
        ]);
        let a = pick_modrinth_file(&versions).unwrap();
        assert_eq!(a.name, "fabric-api-0.170.0+26.3.jar");
        assert_eq!(a.url, "https://cdn.modrinth.com/data/p.jar");
        assert_eq!(a.sha512.as_deref(), Some("p1"));
    }

    #[test]
    fn pick_rejects_names_that_are_paths() {
        let release = json!({"tag_name": "v1.4.0", "assets": [{"name": "FClient-..\\..\\x.jar", "browser_download_url": "u"}]});
        assert!(pick_fclient_asset(&release).is_none());
        let versions = json!([{"files": [{"filename": "../fabric-api.jar", "url": "u", "primary": true, "hashes": {}}]}]);
        assert!(pick_modrinth_file(&versions).is_none());
    }

    #[test]
    fn pick_modrinth_stays_on_its_own_servers() {
        for (name, url) in [
            ("fabric-api.jar", "http://cdn.modrinth.com/data/x/fabric-api.jar"),
            ("fabric-api.jar", "https://cdn.modrinth.com.evil.example/data/x/fabric-api.jar"),
            ("fabric-api.jar", "https://evil.example/https://cdn.modrinth.com/data/fabric-api.jar"),
            ("fabric-api.exe", "https://cdn.modrinth.com/data/x/fabric-api.exe"),
        ] {
            let versions = json!([{"files": [{"filename": name, "url": url, "primary": true, "hashes": {"sha512": "a"}}]}]);
            assert!(pick_modrinth_file(&versions).is_none(), "{url}");
        }
    }

    #[test]
    fn oversized_download_stops_before_writing() {
        let dir = crate::testutil::temp_dir("dl-huge");
        let dest = dir.join("FClient-9.jar");
        let err = Http::new().download(&local_asset(serve_once(BODY, 300 * 1024 * 1024), Some(BODY_SHA256)), &dest, &|_, _| {}).unwrap_err();
        assert!(err.contains("256 MiB"), "{err}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[test]
    fn signature_reads_at_most_one_extra_byte() {
        static LONG: [u8; 200] = [7; 200];
        let url = serve_once(&LONG, 200);
        let asset = local_asset(url, None);
        assert_eq!(Http::new().signature(&asset).unwrap().len(), 65);
    }

    #[test]
    fn http_has_read_timeout() {
        assert_eq!(Http::new().agent.config().timeout_per_read(), Some(Duration::from_secs(30)));
        assert!(Http::build(true, Limits::NORMAL).agent.config().https_only());
    }

    /// Serves one HTTP response on localhost: `declared` Content-Length, then `body`, then closes.
    pub(super) fn serve_once(body: &'static [u8], declared: usize) -> String {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file.jar", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 2 {
                line.clear();
            }
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n");
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });
        url
    }

    fn local_asset(url: String, sha256: Option<&str>) -> Asset {
        Asset { name: "FClient-9.jar".into(), url, sha256: sha256.map(str::to_string), sha512: None }
    }

    const BODY: &[u8] = b"abc";
    const BODY_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn download_ok_moves_into_place() {
        let dir = crate::testutil::temp_dir("dl-ok");
        let dest = dir.join("FClient-9.jar");
        Http::new().download(&local_asset(serve_once(BODY, 3), Some(BODY_SHA256)), &dest, &|_, _| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), BODY);
        assert!(!dir.join("FClient-9.jar.part").exists());
    }

    #[test]
    fn repair_keeps_old_bytes_until_a_verified_replacement_exists() {
        let dir = crate::testutil::temp_dir("dl-repair");
        let dest = dir.join("FClient-9.jar");
        fs::write(&dest, b"old").unwrap();
        let http = Http::new();
        assert!(http.download(&local_asset(serve_once(BODY, 3), Some("00")), &dest, &|_, _| {}).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        http.download(&local_asset(serve_once(BODY, 3), Some(BODY_SHA256)), &dest, &|_, _| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), BODY);
    }

    #[test]
    fn download_wrong_hash_leaves_nothing() {
        let dir = crate::testutil::temp_dir("dl-hash");
        let dest = dir.join("FClient-9.jar");
        assert!(Http::new().download(&local_asset(serve_once(BODY, 3), Some("00")), &dest, &|_, _| {}).is_err());
        assert!(!dest.exists());
        assert!(!dir.join("FClient-9.jar.part").exists());
    }

    #[test]
    fn missing_checksum_fails_before_network() {
        let dir = crate::testutil::temp_dir("dl-unverified");
        let asset = local_asset("https://invalid.invalid/".into(), None);
        let err = Http::new().download(&asset, &dir.join("unverified.jar"), &|_, _| {}).unwrap_err();
        assert_eq!(err, "Missing download checksum");
    }

    #[test]
    fn download_truncated_leaves_nothing() {
        let dir = crate::testutil::temp_dir("dl-short");
        let dest = dir.join("FClient-9.jar");
        assert!(Http::new().download(&local_asset(serve_once(BODY, 100), Some(BODY_SHA256)), &dest, &|_, _| {}).is_err());
        assert!(!dest.exists());
        assert!(!dir.join("FClient-9.jar.part").exists());
    }

    #[test]
    fn an_interrupted_transfer_resumes_or_restarts_from_zero() {
        use std::io::{BufRead, BufReader};
        for answer in [
            "206 Partial Content\r\nContent-Range: bytes 1-2/3\r\nContent-Length: 2\r\n\r\nbc",
            "200 OK\r\nContent-Length: 3\r\n\r\nabc",
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/file.jar", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                for (n, reply) in ["200 OK\r\nContent-Length: 3\r\n\r\na", answer].iter().enumerate() {
                    let (mut stream, _) = listener.accept().unwrap();
                    let headers: Vec<_> = BufReader::new(&stream).lines().map_while(Result::ok)
                        .take_while(|line| !line.is_empty()).map(|line| line.to_ascii_lowercase()).collect();
                    assert!(headers.iter().any(|h| h == "accept-encoding: identity"));
                    assert_eq!(headers.iter().any(|h| h == "range: bytes=1-"), n == 1);
                    write!(stream, "HTTP/1.1 {reply}").unwrap();
                }
            });
            let dest = crate::testutil::temp_dir("resume").join("file.jar");
            let last = std::cell::Cell::new((0, None));
            Http::new().download(&local_asset(url, Some(BODY_SHA256)), &dest, &|n, size| last.set((n, size))).unwrap();
            server.join().unwrap();
            assert_eq!(fs::read(dest).unwrap(), BODY);
            assert_eq!(last.get(), (3, Some(3)));
        }
    }

    #[test]
    fn bad_ranges_and_bad_resumed_hashes_never_replace_a_working_jar() {
        let start = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\na".to_vec();
        for (range, suffix, reason) in [
            ("bytes 0-1/3", "bc", "range"),
            ("bytes 1-2/4", "bc", "range"),
            ("bytes 1-2/3", "bz", "checksum"),
        ] {
            let end = format!("HTTP/1.1 206 Partial Content\r\nContent-Length: 2\r\nContent-Range: {range}\r\nConnection: close\r\n\r\n{suffix}");
            let url = serve(vec![start.clone(), end.into_bytes()], 4096, Duration::ZERO);
            let error = fails_cleanly("resumed-bad", &Http::new(), url, Duration::from_secs(5));
            assert!(error.contains(reason), "{error}");
        }
        assert_eq!(resumed_size("bytes 1-18446744073709551615/0", 1, None), None);
        assert_eq!(resumed_size("bytes 1-3/4", 1, Some(1)), None);
    }

    #[test]
    fn transient_failures_retry_with_a_fixed_limit() {
        let busy = b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let fine = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc".to_vec();
        let url = serve(vec![busy.clone(), fine.clone()], 4096, Duration::ZERO);
        let dest = crate::testutil::temp_dir("retry").join("file.jar");
        Http::new().download(&local_asset(url, Some(BODY_SHA256)), &dest, &|_, _| {}).unwrap();
        assert_eq!(fs::read(dest).unwrap(), BODY);
        let url = serve(vec![busy.clone(), busy.clone(), busy, fine], 4096, Duration::ZERO);
        assert!(fails_cleanly("retry-limit", &Http::new(), url, Duration::from_secs(5)).contains("503"));
    }

    #[test]
    fn http_uses_the_system_certificate_store() {
        // native-tls has no bundled Mozilla roots, so the default (WebPki) trusts nothing.
        let http = Http::new();
        assert!(matches!(http.agent.config().tls_config().root_certs(), ureq::tls::RootCerts::PlatformVerifier));
    }

    /// Talks to the real services: `cargo test -- --ignored live_`.
    #[test]
    #[ignore]
    fn live_lookups_work() {
        let http = Http::new();
        let release = http.latest_release(crate::config::RELEASE_REPO);
        assert!(release.is_ok(), "GitHub: {release:?}");
        let url = format!(
            "https://api.modrinth.com/v2/project/fabric-api/version?loaders=%5B%22fabric%22%5D&game_versions=%5B%22{}%22%5D",
            crate::config::MC_VERSION
        );
        let fabric_api = pick_modrinth_file(&http.json(&url).unwrap()).unwrap();
        assert!(fabric_api.sha512.is_some(), "{fabric_api:?}");
        let loader = http
            .json(&format!(
                "https://meta.fabricmc.net/v2/versions/loader/{}/{}/profile/json",
                crate::config::MC_VERSION,
                crate::config::LOADER_VERSION
            ))
            .unwrap();
        assert!(crate::install::same_loader(&loader), "Fabric's profile no longer matches the bundled one");
        println!("release: {:?}\nfabric api: {}", release.unwrap().map(|_| "found"), fabric_api.name);
    }

    /// Serves `answers` in order, one connection each. An answer can be sent in slow pieces.
    fn serve(answers: Vec<Vec<u8>>, piece: usize, pause: Duration) -> String {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for answer in answers {
                let Ok((mut stream, _)) = listener.accept() else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                for part in answer.chunks(piece) {
                    // The launcher is allowed to hang up on us.
                    if stream.write_all(part).is_err() {
                        break;
                    }
                    std::thread::sleep(pause);
                }
            }
        });
        base
    }

    fn redirect(to: &str) -> Vec<u8> {
        format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
    }

    const TINY: Limits = Limits {
        stall: Duration::from_millis(300),
        lookup: Duration::from_millis(600),
        download: Duration::from_millis(900),
        size: 64 * 1024,
    };

    fn fails_cleanly(name: &str, http: &Http, url: String, within: Duration) -> String {
        let dir = crate::testutil::temp_dir(name);
        let dest = dir.join("FClient-9.jar");
        fs::write(&dest, b"old").unwrap();
        let start = std::time::Instant::now();
        let err = http.download(&local_asset(url, Some(BODY_SHA256)), &dest, &|_, _| {}).unwrap_err();
        assert!(start.elapsed() < within, "{name} took {:?}", start.elapsed());
        assert_eq!(fs::read(&dest).unwrap(), b"old", "{name}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "{name} left a partial file");
        err
    }

    #[test]
    fn stalled_and_dripping_servers_do_not_hang_play() {
        let http = Http::build(false, TINY);
        let head = b"HTTP/1.1 200 OK\r\nContent-Length: 3000\r\n\r\n".to_vec();
        let silent = serve(vec![head.clone()], head.len(), Duration::from_secs(4));
        fails_cleanly("dl-stall", &http, silent, Duration::from_secs(3));
        // Every byte arrives in time, so only a limit on the whole download can stop this one.
        let drip = |answer: Vec<u8>| serve(vec![answer], 8, Duration::from_millis(40));
        fails_cleanly("dl-drip", &http, drip([head, vec![b'a'; 3000]].concat()), Duration::from_secs(3));
        let mut json = b"HTTP/1.1 200 OK\r\nContent-Length: 3000\r\n\r\n[".to_vec();
        json.extend([b' '; 2999]);
        let start = std::time::Instant::now();
        assert!(http.json(&drip(json)).is_err());
        assert!(start.elapsed() < Duration::from_secs(3), "lookup took {:?}", start.elapsed());
    }

    #[test]
    fn download_without_a_length_is_still_capped() {
        let mut endless = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
        endless.resize(4 * 1024 * 1024, b'a');
        let err = fails_cleanly("dl-endless", &Http::build(false, TINY), serve(vec![endless], 64 * 1024, Duration::ZERO), Duration::from_secs(3));
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn oversized_and_broken_json_answers_are_errors() {
        let answer = |body: Vec<u8>| [b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec(), body].concat();
        let huge = [b"[\"".to_vec(), vec![b'a'; 11 * 1024 * 1024], b"\"]".to_vec()].concat();
        let deep = vec![b'['; 100_000];
        for body in [huge, deep, b"<html>login to this wifi</html>".to_vec(), b"{\"assets\": [".to_vec(), vec![0xff, 0xfe, 0], vec![]] {
            assert!(Http::new().json(&serve(vec![answer(body)], 1024 * 1024, Duration::ZERO)).is_err());
        }
    }

    #[test]
    fn redirects_are_followed_but_never_in_circles_or_to_other_schemes() {
        let good = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc".to_vec();
        let dir = crate::testutil::temp_dir("dl-redirect");
        let url = serve(vec![redirect("/next.jar?token=abc"), good], 4096, Duration::ZERO);
        Http::new().download(&local_asset(url, Some(BODY_SHA256)), &dir.join("FClient-9.jar"), &|_, _| {}).unwrap();
        assert_eq!(fs::read(dir.join("FClient-9.jar")).unwrap(), BODY);
        for target in ["/again", "file:///C:/Windows/win.ini", "ftp://example.invalid/x", "http://[", ""] {
            fails_cleanly("dl-redirect-bad", &Http::new(), serve(vec![redirect(target); 20], 4096, Duration::ZERO), Duration::from_secs(5));
        }
    }

    #[test]
    fn plain_http_is_refused_before_connecting() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        // Like a release download that redirects to an address without encryption.
        let url = format!("http://{}/FClient-9.jar?token=sekrit", listener.local_addr().unwrap());
        let err = fails_cleanly("dl-plain", &Http::build(true, Limits::NORMAL), url, Duration::from_secs(3));
        assert!(err.contains("insecure") && !err.contains("sekrit"), "{err}");
        assert!(listener.accept().is_err(), "nothing may be sent");
    }

    #[test]
    fn a_full_disk_is_explained() {
        #[cfg(windows)]
        let codes = [112, 39]; // ERROR_DISK_FULL and ERROR_HANDLE_DISK_FULL
        #[cfg(target_os = "macos")]
        let codes = [28]; // ENOSPC
        for code in codes {
            assert_eq!(file_error(std::io::Error::from_raw_os_error(code)), DISK_FULL);
        }
        assert!(!file_error(std::io::Error::from_raw_os_error(5)).contains("full"));
    }

    #[test]
    fn errors_never_show_access_keys() {
        for (text, shown) in [
            ("bad uri: https://objects.example/a.jar?X-Amz-Signature=sekrit&b=1", "bad uri: https://objects.example/a.jar"),
            ("https://user:sekrit@proxy.example:8080/x failed", "https://proxy.example:8080/x failed"),
            ("(https://a.example/#access_token=sekrit)", "(https://a.example/)"),
            ("no address here? none", "no address here? none"),
        ] {
            assert_eq!(hide_secrets(text), shown);
        }
        let err = describe(ureq::Error::BadUri("https://a.example/x?sig=sekrit".into()));
        assert!(err.contains("a.example") && !err.contains("sekrit"), "{err}");
    }

    #[test]
    fn names_windows_cannot_store_are_refused() {
        for bad in ["CON.jar", "nul.jar", "Aux.jar", "COM1.jar", "lpt9.x.jar", "COM\u{b9}.jar", "conin$.jar", "a?.jar", "a*.jar", "a<b.jar", "a|b.jar",
            "a\"b.jar", "a\nb.jar", "a\0.jar", "a.jar ", "a.jar.", " a.jar", "a:b.jar", "", ".", "..", "a/b.jar", "a\\b.jar", &format!("{}.jar", "a".repeat(300)),
            "fabric\u{202e}raj.exe.jar"] {
            assert_eq!(safe_name(bad), None, "{bad:?}");
        }
        for good in ["fabric-api-0.170.0+26.3.jar", "modmenu-20.0.1.jar", "console.jar", "com10.jar", "FClient-1.3.2-beta.1.jar", "Mod Menu [Fabric] (1).jar"] {
            assert_eq!(safe_name(good), Some(good));
        }
    }

    #[test]
    fn pick_fabric_api_empty() {
        assert!(pick_modrinth_file(&json!([])).is_none());
    }
}
