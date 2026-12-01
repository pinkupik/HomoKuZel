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
icon_theme_dir=$data_dir/icons/hicolor
icon_dir=$icon_theme_dir/$ICON_SIZE/apps
launcher_dir=$data_dir/applications

install -Dm755 "$source_dir/$APP" "$bin_dir/$APP"
install -Dm644 "$source_dir/$APP.png" "$icon_dir/$APP.png"
mkdir -p "$launcher_dir"
# An absolute path, because ~/.local/bin need not be on the session's PATH.
sed "s|^Exec=$APP|Exec=\"$bin_dir/$APP\"|" "$source_dir/$APP.desktop" > "$launcher_dir/$APP.desktop"

# A running desktop rescans a theme only when its top folder changes, so
# without this the icon would not show until the next login.
touch "$icon_theme_dir"

# Optional caches; desktops that don't use them find the files anyway.
update-desktop-database "$launcher_dir" 2>/dev/null || true
# Never create an icon cache: a stale one would hide icons installed later.
if [ -f "$icon_theme_dir/icon-theme.cache" ]; then
    gtk-update-icon-cache -qt "$icon_theme_dir" 2>/dev/null || true
fi

echo "Installed. Start HomoKuŽel from the application menu or run $bin_dir/$APP"
