#!/bin/sh
# Builds Prism.app and Prism-<version>.dmg into dist/.
#
#   sh scripts/package-macos.sh
#
# Needs Rust and the Xcode command line tools (for lipo, iconutil, codesign and hdiutil). The
# app is one binary for Apple silicon and Intel if both Rust targets are installed
# (`rustup target add aarch64-apple-darwin x86_64-apple-darwin`), and for this Mac's own
# processor if not.
#
# macOS remembers the Screen Recording permission by how the app is signed. To keep it across
# updates, every release has to be signed with the same certificate:
#   PRISM_SIGN_IDENTITY   the certificate, by its name or SHA-1 (as `security find-identity` has it)
#   PRISM_SIGN_KEYCHAIN   the keychain it's in, unlocked, if it isn't one macOS searches
# With neither, the app is signed ad hoc. That's enough to run, but macOS takes each build for a
# different app, and the permission has to be given again. See docs/SIGNING.md.
# Nothing is published from here.
set -eu

cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
BUNDLE_ID=com.beroris.prism
# The oldest macOS Prism runs on: the one that brought ScreenCaptureKit's screenshot call.
export MACOSX_DEPLOYMENT_TARGET=14.0

DIST=dist
APP="$DIST/Prism.app"
WORK="$DIST/macos-build"
rm -rf "$APP" "$WORK" "$DIST/Prism-$VERSION.dmg"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$WORK"

# One build for each processor that has a target installed.
BUILT=""
for TARGET in aarch64-apple-darwin x86_64-apple-darwin; do
    if rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
        echo "Building for $TARGET"
        cargo build --release --locked -p prism-macos --target "$TARGET"
        BUILT="$BUILT target/$TARGET/release/prism-macos"
    fi
done
if [ -z "$BUILT" ]; then
    # No rustup, or neither target listed: whatever this toolchain builds for.
    echo "Building for this Mac only"
    cargo build --release --locked -p prism-macos
    BUILT="target/release/prism-macos"
fi
# One binary out of however many there are.
# shellcheck disable=SC2086
lipo -create $BUILT -output "$APP/Contents/MacOS/Prism"
echo "Prism runs on: $(lipo -archs "$APP/Contents/MacOS/Prism")"

# The icon is drawn by Prism itself, from the same numbers as assets/icon.svg, so every size
# is sharp. The slice for this Mac's processor does the drawing.
"$APP/Contents/MacOS/Prism" --write-iconset "$WORK/Prism.iconset"
iconutil --convert icns "$WORK/Prism.iconset" --output "$APP/Contents/Resources/Prism.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>Prism</string>
    <key>CFBundleExecutable</key>
    <string>Prism</string>
    <key>CFBundleIconFile</key>
    <string>Prism</string>
    <key>CFBundleIdentifier</key>
    <string>$BUNDLE_ID</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>Prism</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$VERSION</string>
    <key>CFBundleVersion</key>
    <string>$VERSION</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.utilities</string>
    <key>LSMinimumSystemVersion</key>
    <string>$MACOSX_DEPLOYMENT_TARGET</string>
    <!-- A menu-bar app: no Dock icon, and no menu bar of its own. -->
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSHumanReadableCopyright</key>
    <string>Free software, under the GNU General Public License, version 3.</string>
    <key>NSPrincipalClass</key>
    <string>NSApplication</string>
</dict>
</plist>
PLIST

# "-" in place of an identity is ad hoc.
IDENTITY=${PRISM_SIGN_IDENTITY:--}
if [ -n "${PRISM_SIGN_KEYCHAIN:-}" ]; then
    codesign --force --sign "$IDENTITY" --keychain "$PRISM_SIGN_KEYCHAIN" --timestamp=none --identifier "$BUNDLE_ID" "$APP"
else
    codesign --force --sign "$IDENTITY" --timestamp=none --identifier "$BUNDLE_ID" "$APP"
fi
codesign --verify --strict "$APP"
if [ "$IDENTITY" = "-" ]; then
    echo "Signed ad hoc: macOS will ask for Screen Recording again after every update to this build."
else
    # An "Apple Development" certificate has its owner's email address in its name, for anyone
    # who downloads the app to read.
    if codesign -dvv "$APP" 2>&1 | grep '^Authority=' | grep -qE '@|Apple Development'; then
        echo "That certificate is a personal one, not for releases. Nothing was packaged." >&2
        rm -rf "$APP" "$WORK"
        exit 1
    fi
    # What macOS will remember the permission by. It has to name the certificate, not this build.
    REQUIREMENT=$(codesign -d -r- "$APP" 2>/dev/null)
    case "$REQUIREMENT" in
        *certificate*) echo "Signed. macOS knows it by: $REQUIREMENT" ;;
        *) echo "The signature doesn't name the certificate: $REQUIREMENT" >&2; exit 1 ;;
    esac
fi

# The disk image: the app beside a shortcut to Applications, to drag it onto.
mkdir -p "$WORK/image"
cp -R "$APP" "$WORK/image/"
ln -s /Applications "$WORK/image/Applications"
hdiutil create -quiet -volname "Prism $VERSION" -srcfolder "$WORK/image" -format UDZO -ov "$DIST/Prism-$VERSION.dmg"
rm -rf "$WORK"

echo "Made $APP and $DIST/Prism-$VERSION.dmg"
