"""Assemble the launcher sources and notices from an explicit list. Never publish or copy a local key."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tomllib
import zipfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent

# The optional Java integration test uses one invented example. Never package a replacement log.
SYNTHETIC_FIXTURE = "discord-bot/crash_doctor/tests/fixtures/corrupt_jar.log"
FIXTURE_SHA256 = "e94dd25f2343939fb92be07f71262c1456f620f621f66a80d7e5e9037107c2dd"

# Include the original launcher code licence. Keep the third-party notices and artwork terms separate.
INPUTS = """
LICENSE
launcher/.cargo/config.toml launcher/Cargo.toml launcher/Cargo.lock launcher/build.rs
launcher/build-release.ps1 launcher/licenses.py launcher/bundle.py launcher/test_bundle.py
launcher/version-vectors.json launcher/RELEASES.md launcher/rehearse.py launcher/release_source.py
launcher/assets/Inter-OFL.txt launcher/assets/Inter.ttf launcher/assets/icon.ico launcher/assets/icon.png
launcher/assets/background.png launcher/assets/glow.png launcher/assets/logo.png launcher/assets/wordmark.png
launcher/assets/crash-doctor.jar launcher/assets/fabric-loader-0.20.1-26.3.json
launcher/src/config.rs launcher/src/crash_doctor.rs launcher/src/install.rs
launcher/src/install/candidate.rs launcher/src/install/sodium.rs launcher/src/main.rs
launcher/src/net.rs launcher/src/profiles.rs launcher/src/release.rs launcher/src/shortcut.rs
launcher/src/system/windows.rs launcher/src/system/macos.rs launcher/src/system/mac_rules.rs
launcher/packaging/macos/package.sh launcher/packaging/macos/Info.plist launcher/packaging/macos/OPEN-ME-FIRST.txt
launcher/src/system.rs launcher/src/targets.rs launcher/src/ui.rs launcher/src/ui/gallery.rs
launcher/src/install/inventory.rs launcher/src/install/setup.rs
launcher/assets/azure.png launcher/assets/emerald.png launcher/assets/firestorm.png
tools/sign-release.mjs
tools/qualification/omega-opus/LAUNCHER_THIRD_PARTY_NOTICES.md
tools/qualification/omega-opus/launcher_notices.py
discord-bot/crash_doctor/build_jar.py
discord-bot/crash_doctor/java/dev/felle/crashdoctor/CrashDoctor.java
discord-bot/crash_doctor/java/dev/felle/crashdoctor/Json.java
discord-bot/crash_doctor/java/dev/felle/crashdoctor/Redactor.java
discord-bot/crash_doctor/rules/redaction.json discord-bot/crash_doctor/rules/signatures.json
""".split() + [SYNTHETIC_FIXTURE]


def metadata(data):
    return {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}


def version():
    return tomllib.loads((HERE / "Cargo.toml").read_text("utf-8"))["package"]["version"]


def committed_source():
    """A local rebuild from an export or a modified working copy cannot claim a Git release ID."""
    def git(*args):
        return subprocess.check_output(["git", "-C", str(ROOT), *args], stderr=subprocess.DEVNULL).decode().strip()
    try:
        if Path(git("rev-parse", "--show-toplevel")).resolve() != ROOT:
            return None
        head = git("rev-parse", "HEAD")
        git("ls-files", "--error-unmatch", "--", *INPUTS)
        git("diff", "--quiet", head, "--", *INPUTS)
        return head
    except (OSError, subprocess.SubprocessError):
        return None


def inputs():
    required = set(INPUTS)
    for folder, pattern in [("launcher/src", "*.rs"), ("discord-bot/crash_doctor/java", "*.java"),
                            ("discord-bot/crash_doctor/rules", "*.json"), ("launcher/assets", "*")]:
        for path in (ROOT / folder).rglob(pattern):
            if path.is_file() and path.relative_to(ROOT).as_posix() not in required:
                raise ValueError(f"Unreviewed source dependency in {folder}: {path.name}")
    result = {}
    for name in sorted(required):
        path = ROOT / name
        if path.resolve(strict=True) != path:
            raise ValueError(f"Source input must be a regular repository file: {name}")
        result[name] = path.read_bytes()
        if name == SYNTHETIC_FIXTURE and hashlib.sha256(result[name]).hexdigest() != FIXTURE_SHA256:
            raise ValueError("The Crash Doctor synthetic fixture differs from the reviewed example")
    return result


def pack(out):
    files = inputs()
    manifest = {"format": 1, "launcher_version": version(),
                "license": "GPL-3.0-only",
                "files": {name: metadata(data) for name, data in files.items()}}
    files["LAUNCHER-SOURCE.json"] = (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode()
    with zipfile.ZipFile(out, "x") as archive:
        for name, data in files.items():
            entry = zipfile.ZipInfo(name, (2026, 1, 1, 0, 0, 0))
            entry.create_system = 0
            archive.writestr(entry, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    verify(out)
    return manifest


def verify(archive):
    files = inputs()
    with zipfile.ZipFile(archive) as source:
        recorded = json.loads(source.read("LAUNCHER-SOURCE.json"))
        if recorded != {"format": 1, "launcher_version": version(),
                        "license": "GPL-3.0-only",
                        "files": {name: metadata(data) for name, data in files.items()}}:
            raise ValueError("Source manifest differs from the current launcher")
        if sorted(source.namelist()) != sorted([*files, "LAUNCHER-SOURCE.json"]):
            raise ValueError("Unexpected source contents")
        for name, data in files.items():
            if source.getinfo(name).file_size != len(data) or source.read(name) != data:
                raise ValueError(f"{name} differs from the current launcher")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("pack", "verify", "check-inputs"))
    parser.add_argument("path", type=Path, nargs="?")
    args = parser.parse_args()
    if args.action == "check-inputs":
        print("Verified launcher inputs", len(inputs()))
        sys.exit(0)
    if not args.path:
        parser.error("Choose a path for the launcher source ZIP")
    (pack if args.action == "pack" else verify)(args.path)
    print("Verified local source", args.path, metadata(args.path.read_bytes())["sha256"])
    print("Original launcher code licensed under GPL-3.0-only. See LICENSE and third-party notices.")
