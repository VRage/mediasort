#!/usr/bin/env bash
# Installiert oder aktualisiert mediasort auf einem Raspberry Pi (Raspberry Pi OS, 64 Bit).
#   bash install.sh             installieren / aktualisieren
#   bash install.sh entfernen   Dienst und Programm entfernen (Einstellungen bleiben)
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
program=/usr/local/bin/mediasort
unit=/etc/systemd/system/mediasort.service
port="${MEDIASORT_PORT:-8080}"

if [ "$(id -u)" -eq 0 ]; then
  echo "Bitte ohne sudo starten: bash install.sh (das Skript fragt selbst nach dem Passwort)." >&2
  exit 1
fi

if [ "${1:-}" = "entfernen" ]; then
  sudo systemctl disable --now mediasort 2>/dev/null || true
  sudo rm -f "$unit" "$program"
  sudo systemctl daemon-reload
  echo "mediasort ist entfernt. Die Einstellungen liegen noch in ~/.config/mediasort."
  exit 0
fi

echo "== Pakete installieren (ffmpeg liefert ffprobe)"
sudo apt-get update
sudo apt-get install -y ffmpeg curl ca-certificates

built=""
if [ -f "$here/mediasort" ]; then
  # Fertiges Programm: nur nehmen, wenn es auf diesem Pi läuft.
  built="$(mktemp)"
  cp "$here/mediasort" "$built"
  chmod +x "$built"
  if ! "$built" --version >/dev/null 2>&1; then
    echo "Das fertige Programm passt nicht zu diesem Pi, es wird aus dem Quellcode gebaut."
    built=""
  fi
fi

if [ -z "$built" ]; then
  echo "== Aus dem Quellcode bauen (das dauert auf einem Pi eine ganze Weile)"
  sudo apt-get install -y build-essential
  [ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
  if ! command -v rustup >/dev/null; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    . "$HOME/.cargo/env"
  fi
  rustup toolchain install stable --profile minimal
  # Etwa 1,5 GB Speicher je Bauprozess, sonst bricht der Bau auf kleinen Pis ab.
  jobs=$(($(awk '/MemTotal/ {print $2}' /proc/meminfo) / 1500000))
  [ "$jobs" -lt 1 ] && jobs=1
  [ "$jobs" -gt "$(nproc)" ] && jobs=$(nproc)
  target="$HOME/.cache/mediasort-build"
  (cd "$here/../quellcode" &&
    CARGO_TARGET_DIR="$target" cargo +stable build --release --locked -j "$jobs" -p mediasort-cli)
  built="$target/release/mediasort"
fi

echo "== Programm und Dienst einrichten"
sudo systemctl stop mediasort 2>/dev/null || true
sudo install -m 755 "$built" "$program"

config="$HOME/.config/mediasort/config.toml"
if [ ! -f "$config" ]; then
  "$program" --config "$config" config init
  # Die Oberfläche ist im ganzen Heimnetz erreichbar, darum nur mit Passwort.
  password=""
  while [ -z "$password" ]; do
    read -r -s -p "Neues Passwort für die Weboberfläche: " password </dev/tty
    echo
  done
  "$program" --config "$config" config set web.password "$password"
  chmod 600 "$config"
fi

sudo tee "$unit" >/dev/null <<UNIT
[Unit]
Description=mediasort
After=network-online.target remote-fs.target
Wants=network-online.target

[Service]
User=$(id -un)
Environment=MEDIASORT_CONFIG=$config
ExecStart=$program serve --listen 0.0.0.0:$port --watch
Restart=on-failure
RestartSec=5

[Install]
WantedBy=multi-user.target
UNIT
sudo systemctl daemon-reload
sudo systemctl enable --now mediasort
sleep 2
if systemctl is-active --quiet mediasort; then
  echo
  echo "Fertig. Im Browser öffnen: http://$(hostname -I | awk '{print $1}'):$port"
  echo "Benutzername beliebig, dazu das Passwort von eben."
else
  echo "Der Dienst startet nicht. Meldungen: journalctl -u mediasort -n 50" >&2
  exit 1
fi
