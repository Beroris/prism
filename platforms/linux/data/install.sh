#!/bin/sh
# Puts Prism in your own account, with no root needed: the program in ~/.local/bin, and its
# launcher entry and icons where the desktop looks for them. Run it from the unpacked folder.
#   ./install.sh               install, or update
#   ./install.sh --uninstall   take it out again (your settings and captures stay)
set -eu

id=io.github.beroris.Prism
here=$(cd "$(dirname "$0")" && pwd)
bin=${XDG_BIN_HOME:-$HOME/.local/bin}
data=${XDG_DATA_HOME:-$HOME/.local/share}
config=${XDG_CONFIG_HOME:-$HOME/.config}

refresh() {
    # Both are optional: the desktop notices new entries by itself, only later.
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$data/applications" || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$data/icons/hicolor" 2>/dev/null || true
}

if [ "${1:-}" = "--uninstall" ]; then
    [ -x "$bin/prism" ] && "$bin/prism" --quit >/dev/null 2>&1 || true
    rm -f "$bin/prism" "$data/applications/$id.desktop" "$config/autostart/$id.desktop"
    rm -f "$data/icons/hicolor/scalable/apps/$id.svg" "$data/icons/hicolor/256x256/apps/$id.png"
    refresh
    echo "Prism is removed. Your settings are still in $config/prism."
    exit 0
fi

mkdir -p "$bin" "$data/applications" "$data/icons/hicolor/scalable/apps" "$data/icons/hicolor/256x256/apps"
# A running copy is stopped first, so the next start is the new one.
[ -x "$bin/prism" ] && "$bin/prism" --quit >/dev/null 2>&1 || true
install -m 755 "$here/prism" "$bin/prism"
install -m 644 "$here/$id.svg" "$data/icons/hicolor/scalable/apps/$id.svg"
install -m 644 "$here/$id.png" "$data/icons/hicolor/256x256/apps/$id.png"
# The entry names the program by its full path, since ~/.local/bin isn't on every PATH.
sed "s|^Exec=prism|Exec=\"$bin/prism\"|" "$here/$id.desktop" > "$data/applications/$id.desktop"
refresh
echo "Prism is installed. Start it from your app launcher, or run: $bin/prism"
