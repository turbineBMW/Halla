#!/usr/bin/env bash
# User-local install: binary, .desktop and icons. Root only to install missing system packages.
set -euo pipefail
cd "$(dirname "$0")"
# gst-plugins-good provides autoaudiosink; without it WebKit's web process aborts as soon as the
# Google sign-in page sets up audio.
deps=(gtk4 libadwaita webkitgtk-6.0 gtksourceview5 libspelling gst-plugins-base gst-plugins-good)
if command -v pacman >/dev/null; then
  missing=$(pacman -T "${deps[@]}" || true)
  if [ -n "$missing" ]; then
    echo "installing missing packages: $missing"
    if [ ! -t 0 ] && [ -n "${SUDO_ASKPASS:-}" ]; then
      ASKPASS_REASON="Install missing packages required to build Halla" sudo -A pacman -S --needed $missing
    else
      sudo pacman -S --needed $missing
    fi
  fi
else
  echo "not Arch: make sure these (or your distro's equivalents) are installed: ${deps[*]}"
fi
cargo build --release
APP_ID=dev.turbinebmw.Halla
SHARE=~/.local/share
install -Dm755 target/release/halla ~/.local/bin/halla
# Launchers often lack ~/.local/bin on PATH, and .desktop files don't expand ~,
# so bake the absolute binary path into the installed copy.
mkdir -p "$SHARE/applications"
sed "s#^Exec=.*#Exec=$HOME/.local/bin/halla#" "data/$APP_ID.desktop" > "$SHARE/applications/$APP_ID.desktop"
chmod 644 "$SHARE/applications/$APP_ID.desktop"
for n in 16 32 48 64 128 256 512; do
  install -Dm644 "data/icons/halla-$n.png" "$SHARE/icons/hicolor/${n}x${n}/apps/$APP_ID.png"
done
# The scalable icon wraps the full-size art, for launchers that take an SVG over PNGs.
install -Dm644 data/icons/halla.svg "$SHARE/icons/hicolor/scalable/apps/$APP_ID.svg"
gtk4-update-icon-cache -q -t -f "$SHARE/icons/hicolor" 2>/dev/null || true
update-desktop-database "$SHARE/applications" 2>/dev/null || true
echo "installed: ~/.local/bin/halla"
