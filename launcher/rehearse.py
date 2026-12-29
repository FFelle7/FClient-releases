"""Local Windows release rehearsal. Sign one full client with a new in-memory key and exercise a real launcher.

python -B launcher/rehearse.py --channel stable --jar PATH_TO_JAR --out NEW_DIR [--target CARGO_CACHE]
This command cannot sign a distribution build. Every output is for isolated testing only.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import bundle
import release_source as source

KEYPAIR = """const { generateKeyPairSync } = require('node:crypto');
const {privateKey, publicKey} = generateKeyPairSync('ed25519');
console.log(JSON.stringify([privateKey.export({format:'pem', type:'pkcs8'}),
    Buffer.from(publicKey.export({format:'jwk'}).x, 'base64url').toString('hex')]));"""


def sign_jar(jar, channel):
    # No key files or secret arguments. Discard the private half immediately after this one signature.
    pem, key = json.loads(subprocess.check_output(["node", "-e", KEYPAIR], timeout=30))
    subprocess.run(["node", str(bundle.SIGNER), str(jar), channel], check=True, input=pem.encode(),
                   env={**os.environ, "FCLIENT_RELEASE_PUBLIC_KEY": key}, timeout=60)
    bundle.verify_signature(jar, key, channel)
    return key


def verify_program(exe, jar, key, version, channel):
    # Only called for the binary just built by this script. Never run executables extracted from a ZIP.
    bundle.check_launcher(exe.read_bytes(), key, version, channel)
    def run(file):
        return subprocess.run([str(exe), "--verify-release", str(file)], timeout=45).returncode
    if run(jar) != 0:
        raise bundle.Problem("The compiled launcher refused the signed build")
    with tempfile.TemporaryDirectory() as test:
        bad = Path(test) / jar.name
        shutil.copyfile(jar, bad)
        if run(bad) != 1:
            raise bundle.Problem("The compiled launcher did not reject a missing signature")
        shutil.copyfile(f"{jar}.sig", f"{bad}.sig")
        with bad.open("ab") as stream:
            stream.write(b"\x00")
        if run(bad) != 1:
            raise bundle.Problem("The compiled launcher did not reject a changed JAR")


def rehearse(channel, original, out, target):
    if os.name != "nt":
        raise bundle.Problem("The launcher needs a Windows build machine")
    if target.is_relative_to(out):
        raise bundle.Problem("Keep the Cargo cache outside the output directory")
    version = bundle.mod_version(original)
    if not version or original.name != f"FClient-{version}.jar":
        raise bundle.Problem("Use the full FClient JAR with its exact release name")
    source.inputs()
    out.mkdir(parents=True, exist_ok=False)
    (out / "TEST-ONLY.txt").write_text(
        "HOLD. The temporary signing key has been discarded. Do not distribute these files.\n"
        "No live install, download or publisher signing was tested.\n",
        encoding="utf-8")
    jar = out / original.name
    shutil.copyfile(original, jar)
    key = sign_jar(jar, channel)
    env = {**os.environ, "CARGO_NET_OFFLINE": "true", "CARGO_TARGET_DIR": str(target),
           "FCLIENT_RELEASE_PUBLIC_KEY": key}
    env.setdefault("CARGO_BUILD_JOBS", "4")
    def run(*cmd, timeout=180):
        subprocess.run(cmd, check=True, env=env, cwd=HERE, timeout=timeout)

    src = out / f"FClient-Launcher-{source.version()}-source.zip"
    revision = source.committed_source()
    source.pack(src)
    run(sys.executable, "-B", str(bundle.NOTICES.with_name("launcher_notices.py")), "--check")
    run(sys.executable, "-B", "licenses.py")
    run("pwsh", "-NoProfile", "-File", str(HERE / "build-release.ps1"), "-Channel", channel,
        "-PublicKey", key, "-MinimumRelease", version, timeout=2400)
    exe = out / (bundle.EXE if channel == "beta" else "FClient Launcher.exe")
    shutil.copyfile(target / "release" / "FClient-Launcher.exe", exe)
    verify_program(exe, jar, key, version, channel)
    for path in (bundle.NOTICES, bundle.RUST, HERE / "THIRD-PARTY-LICENSES.txt"):
        shutil.copyfile(path, out / path.name)
    archive = out / "TEST-ONLY.zip"
    suffix = "-stable" if channel == "stable" else ""
    run(sys.executable, "-B", "bundle.py", "build" + suffix, exe, jar, archive)
    run(sys.executable, "-B", "bundle.py", "check" + suffix, archive)
    source.verify(src)
    if source.committed_source() != revision:
        raise bundle.Problem("Launcher revision changed during verification")
    if bundle.sha256(jar.read_bytes()) != bundle.sha256(original.read_bytes()):
        raise bundle.Problem("The client changed during verification")
    result = {
        "rehearsal": True, "distribution": "HOLD", "channel": channel, "version": version,
        "source_commit": revision, "source_archive_sha256": bundle.sha256(src.read_bytes()),
        "launcher_version": source.version(), "minimum_release": version,
        "jar_sha256": bundle.sha256(jar.read_bytes()), "public_key": key,
        "verified": ["signed full JAR", "compiled channel and floor", "missing signature rejected",
                     "modified JAR rejected", "source archive matched", "notices checked"],
        "files": {p.name: source.metadata(p.read_bytes()) for p in sorted(out.iterdir()) if p.is_file()},
    }
    (out / "rehearsal.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print("HOLD. Local rehearsal complete.", out / "rehearsal.json")
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--channel", choices=("stable", "beta"), required=True)
    parser.add_argument("--jar", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--target", type=Path)
    args = parser.parse_args()
    target = args.target or HERE / "target" / ("rehearsal-" + args.channel)
    try:
        rehearse(args.channel, args.jar.resolve(strict=True), args.out.resolve(), target.resolve())
    except (OSError, bundle.Problem, subprocess.SubprocessError, ValueError) as error:
        raise SystemExit(f"Rehearsal failed. Do not distribute. {error}") from None
