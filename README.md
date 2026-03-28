# Sober Tray

Small Rust tray app for KDE Plasma that shows how long you've been sober.

## What It Does

- Adds a tray icon to the Plasma system tray
- Opens the tray menu on left click
- Shows elapsed sober time in days, hours, minutes, and seconds
- Lets you edit the sober start time with a small `zenity` prompt
- Saves the start time under your XDG config directory

## Config File

The app stores its config at:

`~/.config/sober-tray/config.json`

## Run It

```bash
source "$HOME/.cargo/env"
cargo run --release
```

## Install It Locally

```bash
./scripts/install-local.sh
```

To also add it to your session autostart:

```bash
./scripts/install-local.sh --autostart
```
