#!/bin/sh
# Installs HomoKuŽel for the current user: the binary, its icon and a launcher
# entry (file managers cannot show an icon for a bare Linux binary).
# Run it from the unpacked release archive.
set -eu

APP=homokuzel
ICON_SIZE=256x256

source_dir=$(cd "$(dirname "$0")" && pwd)
data_dir=${XDG_DATA_HOME:-$HOME/.local/share}
bin_dir=$HOME/.local/bin
icon_dir=$data_dir/icons/hicolor/$ICON_SIZE/apps
launcher_dir=$data_dir/applications

install -Dm755 "$source_dir/$APP" "$bin_dir/$APP"
install -Dm644 "$source_dir/$APP.png" "$icon_dir/$APP.png"
mkdir -p "$launcher_dir"
# An absolute path, because ~/.local/bin need not be on the session's PATH.
sed "s|^Exec=$APP|Exec=\"$bin_dir/$APP\"|" "$source_dir/$APP.desktop" > "$launcher_dir/$APP.desktop"

# Optional caches; desktops that don't use them find the files anyway.
update-desktop-database "$launcher_dir" 2>/dev/null || true
# Never create an icon cache: a stale one would hide icons installed later.
if [ -f "$data_dir/icons/hicolor/icon-theme.cache" ]; then
    gtk-update-icon-cache -qt "$data_dir/icons/hicolor" 2>/dev/null || true
fi

echo "Installed. Start HomoKuŽel from the application menu or run $bin_dir/$APP"
