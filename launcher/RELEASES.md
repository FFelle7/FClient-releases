# Verify the launcher and its matching client

The original launcher code is licensed under [GPL-3.0-only](../LICENSE). The owner confirmed this licence for the 1.0 release. Attach the corresponding source ZIP, GPL text and all third-party notices with each distribution. The bundled software, fonts and assets retain their own terms.

Rehearsals use disposable signing keys. Keep rehearsal files private, even if every check succeeds.

| | Stable | Beta |
|---|---|---|
| Full JAR | `FClient-1.0.0.jar` | `FClient-1.0.0-rc.1.jar` |
| Launcher | `FClient Launcher.exe` | `FClient Beta Launcher.exe` |
| Client source | Latest public GitHub release in `FFelle7/FClient-releases` | Extracted signed JAR beside the launcher |
| Signature domain | `FClient-jar-v1` | `FClient-beta-v1` |
| Minecraft Launcher profile | FClient 1.0 | FClient Beta |
| Game folder | `.minecraft\fclient-v1` | `.minecraft\fclient-beta` |
| Launcher state under `%LOCALAPPDATA%` | FClient Launcher 1.0 | FClient Launcher Beta |

A beta first start imports selected settings and the server list. Worlds stay in the original profile. To update the beta, extract a fresh ZIP into its own folder and start that copy of the launcher. The Start menu entry can reopen a previously verified installation. In Minecraft Launcher, select the profile in the table and press Play. In a world, press Right Shift to check the hub opens.

## Offline rehearsal

From the checkout root, use Windows, PowerShell 7, Python 3.12, Node, a Windows MSVC Rust toolchain with the standard library documentation and the Windows SDK. Prepare the dependency cache first with `cargo fetch --locked --manifest-path launcher/Cargo.toml`. Use the full JAR produced by the clean client build for each channel. Give each run a new output directory.

```powershell
python -B launcher/rehearse.py --channel stable --jar .\verified\FClient-1.0.0.jar --out .\stable-local
python -B launcher/rehearse.py --channel beta --jar .\verified\FClient-1.0.0-rc.1.jar --out .\beta-local
```

The command creates a new key in memory, signs and verifies a copy of the JAR, builds the launcher, and runs its read-only `--verify-release` check. The correct pair must pass. A missing signature and a changed JAR must each fail. Both channel checks build and verify a ZIP. `rehearsal.json` records hashes, channel and floor. Only compare results for the same source commit and exact client hash. Running from a dirty input tree or an extracted source package leaves the commit blank.

These checks do not start Minecraft, install anything, access GitHub releases or prove hosted delivery, Windows publisher trust or recovery on another machine.

## Rebuild or inspect launcher source

```powershell
python -B launcher/release_source.py pack .\launcher-source.zip
python -B launcher/release_source.py verify .\launcher-source.zip
```

The ZIP includes launcher sources, Cargo.lock, the licence generator, third-party notices, the signing and packaging checks, launcher artwork and the Crash Doctor sources and rules. `LAUNCHER-SOURCE.json` pins the inputs. Extract the archive to a clean directory to rebuild. Run `python -B discord-bot/crash_doctor/build_jar.py` with the original JDK if rebuilding the embedded checker, and verify the source archive again. A developer build uses `pwsh -File launcher/build-release.ps1 -Test`. It has no release key.

The only log in the source ZIP is `discord-bot/crash_doctor/tests/fixtures/corrupt_jar.log`, a synthetic example with an invented name. The packer checks its SHA-256 and refuses replacement content. To run the optional Crash Doctor integration test from the extracted source, set `JAVA_HOME` to a JDK 17 or newer and run `cargo test --locked explains_a_real_log_and_hides_the_name -- --ignored` from `launcher/`.

## Owner-controlled release

Keep the private signing key offline. Use the owner's approved public key for the relevant channel. The commands below assume a previously reviewed, clean checkout and the matching signed JAR. A signature is made **once** with `node tools/sign-release.mjs PATH_TO_FULL_JAR stable` or `beta` and the private PEM supplied to standard input from the owner's signing system. Set the public key in `FCLIENT_RELEASE_PUBLIC_KEY` first. Never include a private key in arguments, environment variables, logs, archives or source control.

```powershell
$channel = 'stable' # or beta
$version = if ($channel -eq 'stable') { '1.0.0' } else { '1.0.0-rc.1' }
$jar = (Resolve-Path ".\verified\FClient-$version.jar").Path
$env:CARGO_TARGET_DIR = Join-Path (Get-Location) "launcher-target-$channel"
node tools/sign-release.mjs $jar $channel --verify
if ($LASTEXITCODE) { throw 'Signature check failed' }
pwsh -NoProfile -File launcher/build-release.ps1 -Channel $channel -PublicKey $env:FCLIENT_RELEASE_PUBLIC_KEY -MinimumRelease $version
if ($LASTEXITCODE) { throw 'Launcher build failed' }
$exe = Join-Path $env:CARGO_TARGET_DIR 'release\FClient-Launcher.exe'
# If using a Windows publisher certificate, sign the EXE before final verification.
$check = Start-Process -FilePath $exe -ArgumentList ('--verify-release "' + $jar + '"') -Wait -PassThru -WindowStyle Hidden
if ($check.ExitCode -ne 0) { throw 'The launcher rejected this client' }
python -B tools/qualification/omega-opus/launcher_notices.py --check
if ($LASTEXITCODE) { throw 'Stale notices' }
python -B launcher/licenses.py
if ($LASTEXITCODE) { throw 'Missing licences' }
```

Run the executable check only on a trusted local build. Its exit code is 0 for a matching signed client, 1 for a refused file and 2 for a usage error. Attach `tools/qualification/omega-opus/LAUNCHER_THIRD_PARTY_NOTICES.md`, `launcher/RUST-LIBRARY-LICENSES.html`, the matching launcher source ZIP and GPL text with every distribution. Windows publisher signing is separate from the JAR signature.

For stable, the launcher fetches the latest public release from `FFelle7/FClient-releases`. Its tag must be `vX.Y.Z`, with exactly matching `FClient-X.Y.Z.jar` and `FClient-X.Y.Z.jar.sig`. The stable ZIP includes the launcher and notices. Packaging checks the signed JAR locally and leaves it out of that ZIP.

```powershell
python -B launcher/bundle.py build-stable $exe $jar ".\FClient-Launcher-$version.zip"
python -B launcher/bundle.py check-stable ".\FClient-Launcher-$version.zip"
```

Keep beta builds private. For beta, verify the ZIP before and after any approved transfer. Follow the [delivery checklist](../discord-bot/LAUNCHER_CHECKLIST.md) for version and digest verification.

```powershell
python -B launcher/bundle.py build $exe $jar .\tester.zip
python -B launcher/bundle.py check .\tester.zip
python -B launcher/bundle.py installed .\tester.zip "$env:APPDATA\.minecraft\fclient-beta\mods"
```

Use the original verification checkout and generated notices. Have testers compare the whole ZIP's SHA-256 through an independently trusted channel before opening the EXE. The manifest checks consistency and the JAR signature authenticates the JAR. Neither establishes the identity of a downloaded EXE. Test clean install, upgrade, repair, interrupted transfers and normal play on another machine before approval.

## Updates and recovery

Stable versions use `X.Y.Z` and beta versions use `X.Y.Z-rc.N`. Each distributed fix needs a higher number. Stable 1.0.0 starts a fresh signed profile with a new key. The launcher leaves the older 1.3.x previews, their `.minecraft\fclient` folder, settings, worlds and release records in place. In Prism and Modrinth, use the new `FClient 1.0 (26.3)` profile. A custom destination with a newer version is refused even if it has no release record. Never delete or reset a version floor to install an older client.

The launcher retries interrupted transfers up to twice. It can resume at the next byte when a server returns a matching range, or start over when a server returns a full response. Both paths verify the entire file before replacing the current copy. A failed transfer discards the partial file. An offline repair requires the original bytes of the recorded client.

If setup reports a damaged or wrong-channel `release.json`, restore the original record for that profile or choose a separate profile. A failed record write rolls back the JAR changes. If a file is locked during recovery, close the game and check `mods/fclient-backup` before retrying.

Keep new release versions in `launcher/version-vectors.json`. Bump the launcher package version in Cargo.toml and Cargo.lock whenever its executable changes to preserve Windows shortcut update ordering.

## One stable feed for Windows and macOS

Build both platforms from the same revision with the same stable public key and minimum version. The launcher checks GitHub when a player runs setup or Play. A compatible client update needs only one signed release. Rebuild the launchers if the key, Minecraft version, loader or launcher requirements change.

1. Sign the full JAR once as described above. For version `1.0.1`, create a draft `v1.0.1` in `FFelle7/FClient-releases`. Upload `FClient-1.0.1.jar` and its raw 64-byte `FClient-1.0.1.jar.sig`. Wait for both uploads and the JAR SHA-256 digest.
2. Publish as a stable release and explicitly mark it Latest. Confirm the GitHub latest endpoint selects that tag. Always increase the version. Never replace bytes under an existing version.
3. Run **Verify both stable launchers** on the reviewed source revision. Set repository variables `FCLIENT_RELEASE_PUBLIC_KEY` and `FCLIENT_MINIMUM_RELEASE` to the values compiled into both launchers. Enter the published version without the v and the SHA-256 calculated from the original reviewed JAR. Both native runners install into temporary folders twice and compare the selected file and bytes. Blank inputs run offline tests and build a Mac test package only. Nothing is published by this workflow.
4. Before distributing the launchers, check a clean profile and an upgrade in Minecraft on each platform. Keep beta profiles separate. On Mac use the official Minecraft Launcher or choose a mods folder manually. Automatic Prism and Modrinth discovery is Windows-only.

### Universal Mac package

Use a Mac with Xcode command line tools, Rust and Python 3.11 or newer. From the launcher directory, use the same public key and minimum release as the Windows build. Place the detached signature next to the signed JAR. Use an absolute path for the JAR.

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
export FCLIENT_CHANNEL=stable
export FCLIENT_MINIMUM_RELEASE=1.0.0
export FCLIENT_VERIFY_JAR=/absolute/path/FClient-1.0.0.jar
: "${FCLIENT_RELEASE_PUBLIC_KEY:?Set the stable public key}"
bash packaging/macos/package.sh
```

The script verifies the universal binary against the signed JAR and writes the ZIP, DMG and checksums to `dist/`. For a normal Gatekeeper launch, configure `SIGN_IDENTITY` and `NOTARY_PROFILE` before packaging and verify on a clean Mac. Without those credentials the default build is ad hoc signed. Never distribute a TEST build.
