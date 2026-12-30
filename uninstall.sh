#!/usr/bin/env bash
# Remove what install.sh put in place.
#   ./uninstall.sh            -> the app; the sign-in and stored notes stay for a reinstall
#   ./uninstall.sh --purge    -> and sign out, then remove stored notes, settings and caches
set -euo pipefail
APP_ID=dev.turbinebmw.Halla
BIN=~/.local/bin/halla
SHARE=~/.local/share

purge=false
for arg in "$@"; do
  case $arg in
    --purge) purge=true ;;
    -h|--help) sed -n '2,4p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option: $arg (try --help)" >&2; exit 2 ;;
  esac
done

# A running Halla quits the way Ctrl+Q does, so what was just typed is still saved.
gapplication action "$APP_ID" quit 2>/dev/null || true
if $purge && [ -x "$BIN" ]; then "$BIN" logout || echo "Could not remove the sign-in from the keyring."; fi

rm -f "$BIN" "$SHARE/applications/$APP_ID.desktop" "$SHARE/icons/hicolor/scalable/apps/$APP_ID.svg"
for n in 16 32 48 64 128 256 512; do rm -f "$SHARE/icons/hicolor/${n}x${n}/apps/$APP_ID.png"; done
gtk4-update-icon-cache -q -t -f "$SHARE/icons/hicolor" 2>/dev/null || true
update-desktop-database "$SHARE/applications" 2>/dev/null || true

if $purge; then
  rm -rf "${XDG_CONFIG_HOME:-$HOME/.config}/halla" "${XDG_DATA_HOME:-$HOME/.local/share}/halla" "${XDG_CACHE_HOME:-$HOME/.cache}/halla"
  echo "Removed the sign-in, stored notes, settings and caches. Notes in Google Keep are untouched."
else
  echo "Your sign-in and notes are kept; --purge removes them."
fi
echo "uninstalled: $BIN"
