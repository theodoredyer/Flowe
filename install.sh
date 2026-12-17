#!/usr/bin/env bash
# Installs Flowe for the current user: ~/.local/bin/flowe, an app menu entry and an icon.
#   ./install.sh              install (build first: cargo build --release --bin flowe-linux)
#   ./install.sh --startup    also start it, hidden, with the desktop
#   ./install.sh --uninstall  remove all of that (recordings, settings and the model stay)
set -euo pipefail
cd "$(dirname "$0")"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
bin="$HOME/.local/bin/flowe"
menu="$data/applications/flowe.desktop"
icon="$data/icons/hicolor/scalable/apps/flowe.svg"
startup="${XDG_CONFIG_HOME:-$HOME/.config}/autostart/flowe.desktop"

case "${1:-}" in
"" | --startup) ;;
--uninstall)
    pkill -x flowe || true
    rm -f "$bin" "$menu" "$icon" "$startup"
    echo "uninstalled; your data is still in $data/flowe"
    exit ;;
*) sed -n '2,6s/^# \{0,1\}//p' "$0"; exit 2 ;;
esac

built="${CARGO_TARGET_DIR:-target}/release/flowe-linux"
[[ -x "$built" ]] || { echo "not built yet: cargo build --release --bin flowe-linux" >&2; exit 1; }

entry() { # $1: command line
    printf '[Desktop Entry]\nType=Application\nName=Flowe\nComment=Push-to-talk dictation\nExec=%s\nIcon=flowe\nCategories=Utility;\nStartupWMClass=Flowe\nStartupNotify=false\n' "$1"
}
mkdir -p "$(dirname "$bin")" "$(dirname "$menu")" "$(dirname "$icon")"
install -m755 "$built" "$bin.new"
mv -f "$bin.new" "$bin" # a rename, so this works while Flowe is running
cat > "$icon" <<'SVG'
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="15" fill="#18181b"/><path d="M22 14h23v8H31v8h12v8H31v13h-9z" fill="#fff"/></svg>
SVG
entry "\"$bin\"" > "$menu"
if [[ "${1:-}" == --startup ]]; then
    mkdir -p "$(dirname "$startup")"
    entry "\"$bin\" --tray" > "$startup"
fi
[[ -e "$data/flowe/model/encoder-model.int8.onnx" ]] || echo "next: ./download-model.sh"
echo "installed -> $bin"
