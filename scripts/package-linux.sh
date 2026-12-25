#!/bin/sh
# Builds Prism for Linux and packages it into dist/, as at most two files:
#   prism_<version>_<arch>.deb             where dpkg is the package manager
#   prism-<version>-linux-<machine>.tar.gz the program, its launcher entry, its icons and a
#                                          small install.sh, for everywhere else
# Nothing is published or installed. Run it from anywhere inside the repository.
#
# Needs the Rust toolchain and the development packages of GTK 4, libadwaita, Pango, Cairo
# and xkbcommon. On Debian and Ubuntu:
#   sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev libxkbcommon-dev
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
id=io.github.beroris.Prism
data=platforms/linux/data
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
machine=$(uname -m)

cargo build --release -p prism-linux
# The build is named after its package, so a build of the whole workspace can't mistake it for
# another system's. It is installed as plain "prism".
program=target/release/prism-linux

stage=target/package-linux
rm -rf "$stage"
mkdir -p "$stage" dist
# Only this script's own earlier files are cleared: dist/ is shared with the other systems.
rm -f dist/prism_*.deb dist/prism-*-linux-*.tar.gz

# --- The archive that runs anywhere ---------------------------------------------------------
name=prism-$version-linux-$machine
mkdir -p "$stage/$name"
install -m 755 "$program" "$stage/$name/prism"
install -m 755 "$data/install.sh" "$stage/$name/install.sh"
install -m 644 "$data/$id.desktop" "$stage/$name/$id.desktop"
install -m 644 assets/icon.svg "$stage/$name/$id.svg"
install -m 644 assets/icon.png "$stage/$name/$id.png"
install -m 644 LICENSE "$stage/$name/LICENSE"
chmod 755 "$stage/$name"
tar -C "$stage" --owner=0 --group=0 -czf "dist/$name.tar.gz" "$name"
echo "dist/$name.tar.gz"

# --- The package for this distribution ------------------------------------------------------
if ! command -v dpkg-deb >/dev/null 2>&1; then
    echo "No dpkg here, so only the archive was made. An .rpm isn't built yet." >&2
    exit 0
fi
arch=$(dpkg --print-architecture)
deb=$stage/deb
mkdir -p "$deb/DEBIAN" "$deb/usr/bin" "$deb/usr/share/applications" "$deb/usr/share/doc/prism" \
    "$deb/usr/share/icons/hicolor/scalable/apps"
install -m 755 "$program" "$deb/usr/bin/prism"
install -m 644 "$data/$id.desktop" "$deb/usr/share/applications/$id.desktop"
install -m 644 assets/icon.svg "$deb/usr/share/icons/hicolor/scalable/apps/$id.svg"
install -m 644 LICENSE "$deb/usr/share/doc/prism/copyright"
# The sizes panels and launchers ask for, drawn by Prism itself so no image tool is needed.
for size in 16 24 32 48 64 128 256 512; do
    mkdir -p "$deb/usr/share/icons/hicolor/${size}x$size/apps"
    "$program" --render-icon "$size" "$deb/usr/share/icons/hicolor/${size}x$size/apps/$id.png"
done

# What the program links against, worked out from the program where the tool is at hand.
depends="libc6, libgtk-4-1 (>= 4.12), libadwaita-1-0 (>= 1.5), libpango-1.0-0, libpangocairo-1.0-0, libcairo2, libfontconfig1, libxkbcommon0"
if command -v dpkg-shlibdeps >/dev/null 2>&1; then
    mkdir -p "$stage/shlibs/debian"
    printf 'Source: prism\n\nPackage: prism\nArchitecture: any\n' > "$stage/shlibs/debian/control"
    found=$(cd "$stage/shlibs" && dpkg-shlibdeps -O "$root/$program" 2>/dev/null | sed -n 's/^shlibs:Depends=//p') || found=
    [ -n "$found" ] && depends=$found
fi
# Whatever this account's umask is, the package's files are everyone's to read.
chmod -R u=rwX,go=rX "$deb"
size=$(du -sk "$deb/usr" | cut -f1)
cat > "$deb/DEBIAN/control" <<CONTROL
Package: prism
Version: $version
Architecture: $arch
Maintainer: Beroris <118312675+Beroris@users.noreply.github.com>
Installed-Size: $size
Depends: $depends
Recommends: xdg-desktop-portal, tesseract-ocr
Section: graphics
Priority: optional
Homepage: https://github.com/Beroris/prism
Description: Small, fast screenshot and annotation tool
 Capture a region, a window or the whole screen, mark it up right where you
 took it, and copy or save it with one key. Prism waits in the tray and
 keeps everything on this computer.
CONTROL
dpkg-deb --root-owner-group --build "$deb" "dist/prism_${version}_$arch.deb" >/dev/null
echo "dist/prism_${version}_$arch.deb"
