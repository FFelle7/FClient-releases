"""python test_bundle.py: signing and packing with keys made for this run. Needs Node, changes nothing outside a temporary folder."""
import io
import json
import os
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import bundle
import release_source as source

VECTORS = json.loads((bundle.HERE / "version-vectors.json").read_text("utf-8"))
KEYS = """const {generateKeyPairSync: make} = require('node:crypto');
console.log(JSON.stringify([0, 1].map(() => { const k = make('ed25519');
return [k.privateKey.export({type: 'pkcs8', format: 'pem'}), Buffer.from(k.publicKey.export({format: 'jwk'}).x, 'base64url').toString('hex')]; })))"""


class Source(unittest.TestCase):
    def test_java_smoke_test_has_only_its_reviewed_synthetic_fixture(self):
        fixture = "discord-bot/crash_doctor/tests/fixtures/corrupt_jar.log"
        output = io.BytesIO()
        source.pack(output)
        with tempfile.TemporaryDirectory() as folder, zipfile.ZipFile(output) as archive:
            self.assertEqual([name for name in archive.namelist() if name.endswith(".log")], [fixture])
            root = Path(folder).resolve()
            archive.extractall(root)
            with patch.object(source, "ROOT", root):
                (root / fixture).with_name("latest.log").write_bytes(b"unrelated file")
                copy = io.BytesIO()
                source.pack(copy)
                self.assertEqual(output.getvalue(), copy.getvalue())
                (root / fixture).write_bytes(b"unreviewed replacement")
                with self.assertRaisesRegex(ValueError, "synthetic fixture"):
                    source.inputs()


class Bundle(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        out = subprocess.run(["node", "-e", KEYS], capture_output=True, text=True, check=True).stdout
        (cls.private, cls.public), (cls.other_private, cls.other_public) = json.loads(out)

    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="fclient bÃ¼ndel ")
        self.addCleanup(folder.cleanup)
        self.dir = Path(folder.name)
        before = os.environ.get("FCLIENT_RELEASE_PUBLIC_KEY")
        self.addCleanup(lambda: os.environ.pop("FCLIENT_RELEASE_PUBLIC_KEY", None) if before is None else os.environ.update(FCLIENT_RELEASE_PUBLIC_KEY=before))
        os.environ["FCLIENT_RELEASE_PUBLIC_KEY"] = self.public
        rust = self.dir / bundle.RUST.name      # licenses.py writes the real one, which isn't in the repository
        rust.write_text("licences")
        self.addCleanup(setattr, bundle, "RUST", bundle.RUST)
        bundle.RUST = rust

    def jar(self, version="1.0.0-rc.1", inside=None, mod="fclient", method=zipfile.ZIP_DEFLATED):
        path = self.dir / f"FClient-{version}.jar"
        with zipfile.ZipFile(path, "w", method) as archive:
            archive.writestr("first.txt", "x" * 1000)
            archive.writestr("fabric.mod.json", json.dumps({"id": mod, "version": inside or version}))
        return path

    def exe(self, key=None, product=bundle.PRODUCT, floor="1.0.0-rc.1"):
        path = self.dir / "launcher.exe"
        key = key or self.public
        stamp = f"FClient-pair-v1|{product}|{floor}|{key}|".encode("utf-16-le")
        path.write_bytes(b"MZ" + product.encode("utf-16-le") + key.encode() + stamp)
        return path

    def sign(self, jar, *channel, key=None, public=None):
        return subprocess.run(["node", str(bundle.SIGNER), str(jar), *channel], input=key or self.private, capture_output=True, text=True,
                              env={**os.environ, "FCLIENT_RELEASE_PUBLIC_KEY": public or self.public})

    def signed(self, *args, channel="beta", **kwargs):
        jar = self.jar(*args, **kwargs)
        done = self.sign(jar, channel)
        self.assertEqual(done.returncode, 0, done.stderr)
        return jar

    def refused(self, text, call, *args):
        with self.assertRaises(bundle.Problem) as caught:
            call(*args)
        self.assertIn(text, str(caught.exception))

    def test_signer_accepts_each_channels_versions_only(self):
        for channel in ("stable", "beta"):
            for version in VECTORS[channel]["accept"][:2]:
                self.assertEqual(self.sign(self.jar(version), channel).returncode, 0, version)
            for version in VECTORS[channel]["reject"]:
                jar = self.jar(version)
                Path(f"{jar}.sig").unlink(missing_ok=True)
                done = self.sign(jar, channel)
                self.assertNotEqual(done.returncode, 0, version)
                self.assertFalse(Path(f"{jar}.sig").exists(), version)

    def test_signer_refuses_wrong_contents_keys_and_second_signatures(self):
        for jar, text in ((self.jar("1.4.0", inside="1.3.0"), "must match"), (self.jar("1.5.0", mod="sodium"), "must match")):
            done = self.sign(jar)
            self.assertIn(text, done.stderr)
        self.assertIn("does not match the launcher", self.sign(self.jar("1.4.0"), key=self.other_private).stderr)
        self.assertIn("Usage", self.sign(self.jar("1.4.0"), "nightly").stderr)
        jar = self.jar("1.4.0", method=zipfile.ZIP_STORED)
        self.assertEqual(self.sign(jar).returncode, 0, "stable is the default")
        before = Path(f"{jar}.sig").read_bytes()
        self.assertNotEqual(self.sign(jar).returncode, 0)
        self.assertEqual(Path(f"{jar}.sig").read_bytes(), before)
        (self.dir / "FClient-1.6.0.jar").write_bytes(b"no archive")
        self.assertIn("Not a JAR", self.sign(self.dir / "FClient-1.6.0.jar").stderr)

    def test_bundle_is_complete_and_repeatable(self):
        jar, exe = self.signed(), self.exe()
        first, second = (bundle.build(exe, jar, self.dir / name) for name in ("a.zip", "b.zip"))
        self.assertEqual(first.read_bytes(), second.read_bytes())
        self.assertEqual(bundle.check(first)["version"], "1.0.0-rc.1")
        readme = zipfile.ZipFile(first).read("README.txt").decode()
        self.assertIn(bundle.sha256(jar.read_bytes())[:12], readme)
        self.assertIn('Click "Install & open launcher" or "Update & open launcher"', readme)
        self.assertIn('Select "FClient Beta" and click Play there.', readme)
        self.assertEqual(readme.lower().count("play"), 1)
        self.assertIn("Right Shift (Open FClient)", readme)
        self.assertIn("The hub opening confirms FClient loaded.", readme)
        self.assertIn("independently confirmed", readme)
        self.assertIn("raw logs", readme)
        self.assertNotIn("{", readme)
        self.refused("already exists", bundle.build, exe, jar, first)

    def test_stable_zip_has_no_client_or_beta_signature(self):
        jar = self.signed("1.0.0", channel="stable")
        exe = self.exe(product="FClient Launcher", floor="1.0.0")
        path = bundle.build_stable(exe, jar, self.dir / "stable.zip")
        self.assertEqual(bundle.check_stable(path)["channel"], "stable")
        self.refused("unexpected", bundle.check, path)
        with zipfile.ZipFile(path) as archive:
            self.assertEqual(set(archive.namelist()), {bundle.STABLE_EXE, bundle.MANIFEST, *bundle.TEXTS})
            self.assertIn(b"FClient 1.0", archive.read("README.txt"))
        jar.write_bytes(jar.read_bytes() + b"x")
        self.refused("not signed for stable", bundle.build_stable, exe, jar, self.dir / "bad.zip")

    def test_wrong_parts_are_never_packed(self):
        out = self.dir / "out.zip"
        jar = self.signed()
        self.refused("not a beta build", bundle.build, self.exe(product="FClient Launcher"), jar, out)
        self.refused("another public key", bundle.build, self.exe(key="0" * 64), jar, out)
        for floor in ("1.0.0-rc.2", "1.0.0", "1.2.0-rc.1"):
            self.refused("-MinimumRelease", bundle.build, self.exe(floor=floor), jar, out)
        stable = self.dir / "FClient-1.0.0.jar"
        self.jar("1.0.0")
        self.sign(stable, "stable")
        self.refused("not a beta version", bundle.build, self.exe(), stable, out)
        jar.write_bytes(jar.read_bytes() + b"\0")
        self.refused("not signed for beta", bundle.build, self.exe(), jar, out)
        self.assertEqual([p.name for p in self.dir.glob("out*")], [])

    def test_changed_zips_are_refused(self):
        good = bundle.build(self.exe(), self.signed(), self.dir / "good.zip")
        with zipfile.ZipFile(good) as archive:
            files = {name: archive.read(name) for name in archive.namelist()}
        def pack(changes):
            path = self.dir / "bad.zip"
            with zipfile.ZipFile(path, "w") as archive:
                for name, data in {**files, **changes}.items():
                    if data is not None:
                        archive.writestr(name, data)
            return path
        jar = "FClient-1.0.0-rc.1.jar"
        for changes, text in (({jar: files[jar] + b"x"}, "doesn't match"), ({f"{jar}.sig": None}, "unexpected"), ({"extra.dll": b"x"}, "unexpected"),
                              ({"../x": b"x"}, "unexpected"), ({"candidate.json": b"{}"}, "no usable"), ({"candidate.json": None}, "no usable")):
            self.refused(text, bundle.check, pack(changes))
        # Changed file and manifest together still fail on the signature.
        data = files[jar] + b"x"
        manifest = json.loads(files["candidate.json"])
        manifest["files"][jar] = {"sha256": bundle.sha256(data), "size": len(data)}
        self.refused("not signed for beta", bundle.check, pack({jar: data, "candidate.json": json.dumps(manifest)}))
        for name in bundle.TEXTS:
            data = files[name] + b"edited"
            self.refused("doesn't match", bundle.check, pack({name: data}))
            manifest = json.loads(files["candidate.json"])
            manifest["files"][name] = {"sha256": bundle.sha256(data), "size": len(data)}
            self.refused("do not match", bundle.check, pack({name: data, "candidate.json": json.dumps(manifest)}))
        manifest = json.loads(files["candidate.json"])
        manifest["minimum_release"] = "1.0.0-rc.2"
        self.refused("unexpected", bundle.check, pack({"candidate.json": json.dumps(manifest)}))
        os.environ["FCLIENT_RELEASE_PUBLIC_KEY"] = self.other_public
        self.refused("another public key", bundle.check, good)

    def test_installed_build_must_be_the_one_from_the_zip(self):
        jar = self.signed()
        good = bundle.build(self.exe(), jar, self.dir / "good.zip")
        mods = self.dir / "mods"
        mods.mkdir()
        self.refused("0 FClient jars", bundle.installed, good, mods)
        (mods / jar.name).write_bytes(jar.read_bytes())
        self.assertEqual(bundle.installed(good, mods)["version"], "1.0.0-rc.1")
        (mods / jar.name).write_bytes(jar.read_bytes() + b"\0")
        self.refused("not the file", bundle.installed, good, mods)
        (mods / "copy.jar").write_bytes(jar.read_bytes())
        self.refused("2 FClient jars", bundle.installed, good, mods)


if __name__ == "__main__":
    unittest.main()
