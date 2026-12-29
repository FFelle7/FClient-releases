"""Collects the licence texts of everything inside the launcher into THIRD-PARTY-LICENSES.txt, and copies the ones of Rust's own
library to RUST-LIBRARY-LICENSES.html.

    python licenses.py          run it in this folder after Cargo.lock changes, then attach both files to the release
    python licenses.py aarch64-apple-darwin x86_64-apple-darwin     for the Mac app; packaging/macos/package.sh does this

Reads only the crates Cargo already downloaded.
"""
import json
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
INTER = "Inter font, version 4.001 (https://github.com/rsms/inter)"
NAMES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "COPYRIGHT")


def shipped(platforms=("x86_64-pc-windows-msvc",)):
    """The crates that end up in the program for any of these platforms: no build tools and no test helpers."""
    found = {}
    for platform in platforms:
        found.update({p["id"]: p for p in shipped_for(platform)})
    return sorted(found.values(), key=lambda p: (p["name"], p["version"]))


def shipped_for(platform):
    raw = subprocess.run(["cargo", "metadata", "--locked", "--offline", "--format-version", "1", "--filter-platform",
                          platform], cwd=HERE, capture_output=True, check=True).stdout
    data = json.loads(raw)
    packages = {p["id"]: p for p in data["packages"]}
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    seen, todo = set(), [data["resolve"]["root"]]
    while todo:
        node = nodes[todo.pop()]
        for dep in node["deps"]:
            macro = any("proc-macro" in t["kind"] for t in packages[dep["pkg"]]["targets"])
            if dep["pkg"] not in seen and not macro and any(k["kind"] is None for k in dep["dep_kinds"]):
                seen.add(dep["pkg"])
                todo.append(dep["pkg"])
    return [packages[i] for i in seen]


def main():
    crates = shipped(sys.argv[1:] or ["x86_64-pc-windows-msvc"])
    texts, missing = defaultdict(list), []
    for package in crates:
        title = f"{package['name']} {package['version']} ({package['license']})"
        folder = Path(package["manifest_path"]).parent
        files = sorted(f for f in folder.iterdir() if f.is_file() and f.name.upper().startswith(NAMES))
        files += sorted((folder / "fonts").glob("*.txt"))
        if not files:
            people = ", ".join(author.split(" <")[0] for author in package["authors"])
            missing.append(f"{title}  {package['repository'] or ''}  {people}".rstrip())
        for file in files:
            texts[file.read_text("utf-8", "replace").strip().replace("\r\n", "\n")].append(title)
    texts[(HERE / "assets/Inter-OFL.txt").read_text("utf-8").strip().replace("\r\n", "\n")].append(INTER)
    out = ["FClient Launcher contains the software and the font below. Each part keeps its own licence."]
    if missing:
        out.append("These parts name their licence but come without a text of their own:\n" + "\n".join(missing))
    for text, titles in sorted(texts.items(), key=lambda e: e[1][0].lower()):
        out.append("=" * 100 + "\n" + "\n".join(dict.fromkeys(titles)) + "\n" + "=" * 100 + "\n\n" + text)
    (HERE / "THIRD-PARTY-LICENSES.txt").write_text("\n\n".join(out) + "\n", "utf-8", newline="\n")
    rust = subprocess.run(["rustc", "--print", "sysroot"], capture_output=True, check=True, text=True).stdout.strip()
    (HERE / "RUST-LIBRARY-LICENSES.html").write_bytes((Path(rust) / "share/doc/rust/COPYRIGHT-library.html").read_bytes())
    print(f"{len(crates)} crates, {len(texts)} different texts, {len(missing)} without a text")
    for line in missing:
        print("  ", line)


if __name__ == "__main__":
    main()
