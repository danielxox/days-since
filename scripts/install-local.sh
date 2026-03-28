#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

source "$HOME/.cargo/env"

cargo build --release --manifest-path "$repo_root/Cargo.toml"

install -Dm755 "$repo_root/target/release/sober-tray" "$HOME/.local/bin/sober-tray"
install -Dm644 "$repo_root/assets/sober-tray.desktop" "$HOME/.local/share/applications/sober-tray.desktop"
install -Dm644 "$repo_root/assets/sober-tray.png" "$HOME/.local/share/icons/hicolor/64x64/apps/sober-tray.png"

if [[ "${1:-}" == "--autostart" ]]; then
  install -Dm644 "$repo_root/assets/sober-tray.desktop" "$HOME/.config/autostart/sober-tray.desktop"
fi

echo "Installed sober-tray to $HOME/.local/bin/sober-tray"
