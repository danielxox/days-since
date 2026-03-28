#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

source "$HOME/.cargo/env"

cargo build --release --manifest-path "$repo_root/Cargo.toml"

rm -f \
  "$HOME/.local/bin/sober-tray" \
  "$HOME/.local/share/applications/sober-tray.desktop" \
  "$HOME/.config/autostart/sober-tray.desktop" \
  "$HOME/.local/share/icons/hicolor/64x64/apps/sober-tray.png" \
  "$HOME/.local/share/icons/hicolor/scalable/apps/sober-tray.svg"

install -Dm755 "$repo_root/target/release/days-since" "$HOME/.local/bin/days-since"
install -Dm644 "$repo_root/assets/days-since.desktop" "$HOME/.local/share/applications/days-since.desktop"
install -Dm644 "$repo_root/assets/days-since.png" "$HOME/.local/share/icons/hicolor/64x64/apps/days-since.png"
install -Dm644 "$repo_root/assets/days-since.svg" "$HOME/.local/share/icons/hicolor/scalable/apps/days-since.svg"

desktop_file="$HOME/.local/share/applications/days-since.desktop"
binary_path="$HOME/.local/bin/days-since"
tmp_desktop_file="$(mktemp)"
sed \
  -e "s|^Exec=.*|Exec=$binary_path|" \
  -e "s|^TryExec=.*|TryExec=$binary_path|" \
  "$desktop_file" > "$tmp_desktop_file"
mv "$tmp_desktop_file" "$desktop_file"

if [[ "${1:-}" == "--autostart" ]]; then
  install -Dm644 "$desktop_file" "$HOME/.config/autostart/days-since.desktop"
fi

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$HOME/.local/share/applications" >/dev/null 2>&1 || true
fi

if command -v kbuildsycoca6 >/dev/null 2>&1; then
  kbuildsycoca6 --noincremental >/dev/null 2>&1 || true
fi

echo "Installed days-since to $HOME/.local/bin/days-since"
