#!/bin/bash
# Builds "FClient Launcher.app" for Apple silicon and Intel in one, and packs it as .dmg and .zip into dist/.
#
#   packaging/macos/package.sh
#
# Needs a Mac with Xcode's command line tools, Python 3 and:
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin
#
# Settings, all optional:
#   FCLIENT_RELEASE_PUBLIC_KEY, FCLIENT_MINIMUM_RELEASE   as for the Windows launcher. Without the key this is a test
#                                                         build that can't install FClient, and its name says so.
# OWNER-GATED, needs the owner's paid Apple Developer account:
#   SIGN_IDENTITY    "Developer ID Application: Name (TEAMID)"; without it the app is only signed ad hoc
#   NOTARY_PROFILE   a profile saved with `xcrun notarytool store-credentials`
set -euo pipefail

[ "$(uname -s)" = Darwin ] || { echo "This needs a Mac: codesign, iconutil and hdiutil exist nowhere else." >&2; exit 1; }
if [ -n "${NOTARY_PROFILE:-}" ] && [ -z "${SIGN_IDENTITY:-}" ]; then
    echo "Apple only notarizes apps signed with SIGN_IDENTITY." >&2; exit 1
fi

here="$(cd "$(dirname "$0")" && pwd)"
cd "$here/../.."
[ "${FCLIENT_CHANNEL:-stable}" = stable ] || { echo "Only stable builds use this package." >&2; exit 1; }
export FCLIENT_CHANNEL=stable
if [ -n "${FCLIENT_RELEASE_PUBLIC_KEY:-}" ]; then
    : "${FCLIENT_VERIFY_JAR:?Set the absolute path to the signed stable JAR}"
    python3 -I -B release_source.py check-inputs
fi
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
[ -n "$version" ] || { echo "No version in Cargo.toml" >&2; exit 1; }
name="FClient-Launcher-$version-macOS"
[ -n "${FCLIENT_RELEASE_PUBLIC_KEY:-}" ] || name="$name-TEST"
targets="aarch64-apple-darwin x86_64-apple-darwin"
built="${CARGO_TARGET_DIR:-target}"

export MACOSX_DEPLOYMENT_TARGET=11.0   # the same as LSMinimumSystemVersion
programs=()
for target in $targets; do
    cargo build --release --locked --target "$target"
    programs+=("$built/$target/release/FClient-Launcher")
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
app="$work/disk/FClient Launcher.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" dist

lipo -create "${programs[@]}" -output "$app/Contents/MacOS/FClient-Launcher"
chmod 755 "$app/Contents/MacOS/FClient-Launcher"
lipo "$app/Contents/MacOS/FClient-Launcher" -verify_arch arm64 x86_64
sed "s/@VERSION@/$version/g" "$here/Info.plist" > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

# assets/icon.png is 256 pixels. Finder's largest view (512, 1024 on Retina) stretches it until there is bigger artwork.
icons="$work/FClient.iconset"
mkdir "$icons"
for size in 16 32 128 256; do
    sips -z "$size" "$size" assets/icon.png --out "$icons/icon_${size}x${size}.png" >/dev/null
done
for size in 16 32 128; do
    sips -z "$((size * 2))" "$((size * 2))" assets/icon.png --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/FClient.icns"

cargo fetch --locked   # the licence list reads every crate from disk
# shellcheck disable=SC2086
python3 licenses.py $targets
cp ../LICENSE assets/Inter-OFL.txt THIRD-PARTY-LICENSES.txt RUST-LIBRARY-LICENSES.html "$app/Contents/Resources/"

if [ -n "${SIGN_IDENTITY:-}" ]; then   # OWNER-GATED
    codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$app"
else
    codesign --force --sign - "$app"   # Apple silicon refuses to run a program without any signature
fi
codesign --verify --strict --verbose=2 "$app"

if [ -n "${FCLIENT_RELEASE_PUBLIC_KEY:-}" ]; then
    "$app/Contents/MacOS/FClient-Launcher" --verify-release "$FCLIENT_VERIFY_JAR"
fi

notarize() {   # OWNER-GATED
    xcrun notarytool submit "$1" --keychain-profile "$NOTARY_PROFILE" --wait --timeout 30m
}
pack() { ditto -c -k --sequesterRsrc --keepParent "$app" "$1"; }

if [ -n "${NOTARY_PROFILE:-}" ]; then
    pack "$work/submit.zip"
    notarize "$work/submit.zip"
    xcrun stapler staple "$app"
    spctl --assess --type execute --verbose=2 "$app"
fi

rm -f "dist/$name.zip" "dist/$name.dmg"
pack "dist/$name.zip"
ln -s /Applications "$work/disk/Applications"
[ -n "${NOTARY_PROFILE:-}" ] || cp "$here/OPEN-ME-FIRST.txt" "$work/disk/"
hdiutil create -volname "FClient Launcher" -srcfolder "$work/disk" -fs HFS+ -format UDZO -ov "dist/$name.dmg"
if [ -n "${SIGN_IDENTITY:-}" ]; then codesign --force --timestamp --sign "$SIGN_IDENTITY" "dist/$name.dmg"; fi
if [ -n "${NOTARY_PROFILE:-}" ]; then notarize "dist/$name.dmg"; xcrun stapler staple "dist/$name.dmg"; fi

(cd dist && shasum -a 256 "$name.zip" "$name.dmg" | tee "$name.sha256")
[ -n "${FCLIENT_RELEASE_PUBLIC_KEY:-}" ] || echo "TEST BUILD: no release key, so it can't install FClient. Don't publish it."
[ -n "${NOTARY_PROFILE:-}" ] || echo "NOT NOTARIZED: players have to allow it in System Settings > Privacy & Security."
