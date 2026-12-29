"""Builds launcher/assets/crash-doctor.jar. Needs a JDK (17 or newer) and nothing else."""
import shutil, subprocess, sys, tempfile, zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
PACKAGE = "dev/felle/crashdoctor"


def build(jar=ROOT.parents[1] / "launcher/assets/crash-doctor.jar"):
    javac = shutil.which("javac") or sys.exit("No JDK found. Install one and put javac on PATH.")
    with tempfile.TemporaryDirectory() as folder:
        subprocess.run([javac, "--release", "17", "-Xlint:all", "-Werror", "-encoding", "UTF-8", "-d", folder,
                        *map(str, sorted((ROOT / "java").rglob("*.java")))], check=True)
        jar.parent.mkdir(exist_ok=True)
        with zipfile.ZipFile(jar, "w", zipfile.ZIP_DEFLATED) as z:
            def add(name, data):    # a fixed date makes the same source give the same file
                z.writestr(zipfile.ZipInfo(name, (2026, 1, 1, 0, 0, 0)), data, zipfile.ZIP_DEFLATED)
            add("META-INF/MANIFEST.MF", "Manifest-Version: 1.0\nMain-Class: dev.felle.crashdoctor.CrashDoctor\n")
            for f in sorted(Path(folder).rglob("*.class")):
                add(f.relative_to(folder).as_posix(), f.read_bytes())
            for f in sorted((ROOT / "rules").glob("*.json")):
                add(f"{PACKAGE}/{f.name}", f.read_bytes())
    return jar


if __name__ == "__main__":
    print(build())
