"""Package a launcher locally. Nothing is uploaded.

    python bundle.py build-stable LAUNCHER.exe FClient-1.0.0.jar OUTPUT.zip
    python bundle.py check-stable OUTPUT.zip
    python bundle.py build LAUNCHER.exe FClient-1.0.0-rc.1.jar OUTPUT.zip
    python bundle.py check OUTPUT.zip
    python bundle.py installed OUTPUT.zip PATH_TO_MODS_FOLDER

Set FCLIENT_RELEASE_PUBLIC_KEY (64 hex digits). Both builds verify the JAR
and signature with Node. Only a private beta includes them inside the ZIP.
"""
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
SIGNER = HERE.parent / "tools" / "sign-release.mjs"
NOTICES = HERE.parent / "tools/qualification/omega-opus/LAUNCHER_THIRD_PARTY_NOTICES.md"
LICENSE = HERE.parent / "LICENSE"
RUST = HERE / "RUST-LIBRARY-LICENSES.html"
EXE = "FClient Beta Launcher.exe"
PRODUCT = "FClient Beta Launcher"
STABLE_EXE = "FClient Launcher.exe"
RIGHTS = """
The original FClient launcher code is licensed under GNU GPL version 3 only.
See LICENSE.txt and the corresponding launcher source supplied with this release.
Third-party software, fonts and other assets retain their own terms. See THIRD-PARTY-NOTICES.md
and RUST-LIBRARY-LICENSES.html. This program comes without warranty.
"""
STABLE_README = """FClient {version}

1. Compare this ZIP's SHA-256 with the independently confirmed release value before opening the launcher.
2. Extract the whole ZIP and start "FClient Launcher.exe".
3. Keep Minecraft Launcher selected. Click "Install & open launcher" or "Update & open launcher".
4. Select "FClient 1.0" in Minecraft Launcher and click Play there.

The first setup needs a connection to download and verify the signed release and dependencies.
This profile uses .minecraft\\fclient-v1 and leaves earlier preview profiles and their worlds alone.
Use "Check setup" to inspect the destination before installing.
"""
MANIFEST = "candidate.json"
TEXTS = ("README.txt", "LICENSE.txt", "THIRD-PARTY-NOTICES.md", RUST.name)
LIMIT = 256 * 1024 * 1024
README = """FClient {version} (beta)

1. Extract this whole ZIP into a folder. Don't open the launcher from inside the ZIP.
2. Before opening "{exe}", compare the whole ZIP's SHA-256 with the organizer's independently confirmed value.
   If it differs, is unavailable or you get an unexpected Windows publisher warning, stop and ask the organizer.
3. Keep Minecraft Launcher selected. Click "Install & open launcher" or "Update & open launcher".
4. Open Minecraft Launcher yourself if needed. Select "FClient Beta" and click Play there.
5. Enter a world and press Right Shift (Open FClient) or use /fclient. The hub opening confirms FClient loaded.

The beta has its own profile and folder (.minecraft\\fclient-beta). Your normal FClient, its settings and its worlds stay as they are.
The first start copies your settings into the beta. Worlds aren't copied, so copy one yourself if you want to test with it, and
never open your only copy.

For an update, extract the new ZIP and repeat steps 2 to 5 from that folder. After that, "FClient Beta" in the Start menu works too.

Something broken? Use "Check last crash" locally. Report the steps, the version and the 12 characters shown
in the launcher window ({short}). Keep private details, raw logs and account information out of reports.
"""


class Problem(Exception):
    pass


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def public_key():
    key = os.environ.get("FCLIENT_RELEASE_PUBLIC_KEY", "").strip().lower()
    if not re.fullmatch(r"[0-9a-f]{64}", key):
        raise Problem("Set FCLIENT_RELEASE_PUBLIC_KEY to the 64 hex characters of the public key")
    return key


def mod_version(jar):
    """The version Fabric will show in the game."""
    try:
        with zipfile.ZipFile(jar) as archive:
            mod = json.loads(archive.read("fabric.mod.json"))
    except (OSError, KeyError, ValueError, zipfile.BadZipFile):
        return None
    return mod.get("version") if isinstance(mod, dict) and mod.get("id") == "fclient" else None


def verify_signature(jar, key, channel="beta"):
    """Checks <jar>.sig with the signer, which also checks the name, the version inside and the channel."""
    done = subprocess.run(["node", str(SIGNER), str(jar), channel, "--verify"], capture_output=True, text=True, encoding="utf-8",
                          env={**os.environ, "FCLIENT_RELEASE_PUBLIC_KEY": key})
    if done.returncode:
        reason = re.search(r"^Error: (.*)$|^\w*Error.*?: (.*)$", done.stderr, re.M)
        raise Problem(f"{jar.name} was refused: {next(filter(None, reason.groups()), '') if reason else 'the signature check failed'}")


def check_launcher(data, key, version, channel="beta"):
    """Check packaging metadata only. Never run an EXE supplied in an archive."""
    product = {"beta": PRODUCT, "stable": "FClient Launcher"}[channel]
    if data[:2] != b"MZ" or product.encode("utf-16-le") not in data:
        raise Problem(f"The launcher is not a {channel} build (build-release.ps1 -Channel {channel})")
    if key.encode() not in data:
        raise Problem("The launcher was built with another public key")
    stamp = f"FClient-pair-v1|{product}|{version}|{key}|".encode("utf-16-le")
    if stamp not in data:
        raise Problem(f"The launcher must be built with -Channel {channel} -MinimumRelease {version} and its matching key")


def instructions(version, digest):
    return (README.format(version=version, exe=EXE, short=digest[:12]) + RIGHTS).replace("\n", "\r\n").encode()


def build_stable(exe, jar, out):
    return build(exe, jar, out, "stable")


def stable_instructions(version):
    return (STABLE_README.format(version=version) + RIGHTS).replace("\n", "\r\n").encode()


def build(exe, jar, out, channel="beta"):
    exe, jar, out = Path(exe), Path(jar), Path(out)
    key = public_key()
    if out.exists():
        raise Problem(f"{out.name} already exists")
    verify_signature(jar, key, channel)
    program, mod, signature = exe.read_bytes(), jar.read_bytes(), Path(f"{jar}.sig").read_bytes()
    version = mod_version(jar)
    check_launcher(program, key, version, channel)
    if not RUST.is_file():
        raise Problem("Run licenses.py first, the ZIP needs the licences of Rust's own library")
    files = {"LICENSE.txt": LICENSE.read_bytes(), "THIRD-PARTY-NOTICES.md": NOTICES.read_bytes(), RUST.name: RUST.read_bytes()}
    if channel == "beta":
        files.update({EXE: program, jar.name: mod, f"{jar.name}.sig": signature,
                      "README.txt": instructions(version, sha256(mod))})
    else:
        files.update({STABLE_EXE: program, "README.txt": stable_instructions(version)})
    manifest = {
        "format": 2, "channel": channel, "version": version, "minimum_release": version, "public_key": key,
        "files": {name: {"sha256": sha256(data), "size": len(data)} for name, data in files.items()},
    }
    files[MANIFEST] = json.dumps(manifest, indent=2).encode() + b"\n"
    with tempfile.NamedTemporaryFile(dir=out.parent, suffix=".part", delete=False) as staging:
        part = Path(staging.name)
    try:
        with zipfile.ZipFile(part, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
            for name, data in files.items():
                info = zipfile.ZipInfo(name, (2026, 1, 1, 0, 0, 0))  # The same input gives the same ZIP and the same checksum.
                info.compress_type = zipfile.ZIP_DEFLATED
                archive.writestr(info, data)
        check(part, channel)
        # Neither operation can overwrite an output created during packaging.
        if os.name == "nt":
            part.rename(out)
        else:
            os.link(part, out)
    finally:
        part.unlink(missing_ok=True)
    return out


def read(path, channel="beta"):
    """The files of the ZIP and its manifest, after checking that nothing is missing, extra, changed or oversized."""
    with zipfile.ZipFile(path) as archive:
        entries = archive.infolist()
        names = [entry.filename for entry in entries]
        if len(set(names)) != len(names) or any(re.search(r"[/\\:]|\.\.", name) for name in names) or sum(e.file_size for e in entries) > LIMIT:
            raise Problem("The ZIP has unexpected contents")
        files = {entry.filename: archive.read(entry) for entry in entries}
    try:
        manifest = json.loads(files[MANIFEST])
        listed, version = manifest["files"], manifest["version"]
        right = (manifest["format"] == 2 and manifest["channel"] == channel and isinstance(listed, dict)
                 and isinstance(version, str) and manifest["minimum_release"] == version
                 and isinstance(manifest["public_key"], str))
    except (KeyError, TypeError, ValueError):
        raise Problem(f"The ZIP has no usable {MANIFEST}") from None
    jar = f"FClient-{version}.jar"
    wanted = {EXE, jar, f"{jar}.sig", *TEXTS} if channel == "beta" else {STABLE_EXE, *TEXTS}
    pattern = r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}" + (r"-rc\.[1-9][0-9]*" if channel == "beta" else "")
    if not right or not re.fullmatch(pattern, version) or set(listed) != wanted or set(files) != {*listed, MANIFEST}:
        raise Problem("The ZIP has unexpected contents")
    for name, want in listed.items():
        if want != {"sha256": sha256(files[name]), "size": len(files[name])}:
            raise Problem(f"{name} doesn't match {MANIFEST}")
    return files, manifest, jar


def check_stable(path):
    return check(path, "stable")


def check(path, channel="beta"):
    key = public_key()
    files, manifest, jar = read(path, channel)
    if manifest["public_key"] != key:
        raise Problem("The ZIP was made for another public key")
    program = EXE if channel == "beta" else STABLE_EXE
    check_launcher(files[program], key, manifest["version"], channel)
    if channel == "beta":
        with tempfile.TemporaryDirectory() as folder:
            for name in (jar, f"{jar}.sig"):
                Path(folder, name).write_bytes(files[name])
            verify_signature(Path(folder, jar), key)
        expected = instructions(manifest["version"], manifest["files"][jar]["sha256"])
    else:
        expected = stable_instructions(manifest["version"])
    if files["README.txt"] != expected:
        raise Problem("The setup instructions do not match this build")
    if files["LICENSE.txt"] != LICENSE.read_bytes() or files["THIRD-PARTY-NOTICES.md"] != NOTICES.read_bytes() or files[RUST.name] != RUST.read_bytes():
        raise Problem("The notices do not match this launcher build")
    return manifest


def installed(path, mods):
    """Every FClient jar in the folder has to be the one from the ZIP, and there has to be exactly one."""
    manifest = check(path)
    jar = f"FClient-{manifest['version']}.jar"
    found = [file for file in Path(mods).glob("*.jar") if mod_version(file)]
    if len(found) != 1:
        raise Problem(f"Found {len(found)} FClient jars instead of one")
    if found[0].name != jar or mod_version(found[0]) != manifest["version"]:
        raise Problem(f"Installed is {found[0].name}, expected {jar}")
    if sha256(found[0].read_bytes()) != manifest["files"][jar]["sha256"]:
        raise Problem(f"{jar} is not the file from the ZIP")
    return manifest


def main(args):
    commands = {"build-stable": (build_stable, 3), "check-stable": (check_stable, 1),
                "build": (build, 3), "check": (check, 1), "installed": (installed, 2)}
    if not args or args[0] not in commands or len(args) - 1 != commands[args[0]][1]:
        raise SystemExit(__doc__)
    try:
        commands[args[0]][0](*args[1:])
    except (Problem, OSError, zipfile.BadZipFile) as problem:
        raise SystemExit(f"Not OK: {problem}") from None
    path = Path(args[3] if args[0].startswith("build") else args[1])
    manifest = read(path, "stable" if args[0].endswith("-stable") else "beta")[1]
    data = path.read_bytes()
    print(f"OK: FClient {manifest['version']}, {path.name}, {len(data):,} bytes")
    if args[0] != "installed":
        print(f"FCLIENT_LAUNCHER_VERSION={manifest['version']}")
        print(f"FCLIENT_LAUNCHER_SHA256={sha256(data)}")


if __name__ == "__main__":
    main(sys.argv[1:])
