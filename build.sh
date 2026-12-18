#!/usr/bin/env bash
# Builds a release binary and installs it to ~/.local/bin.
# Usage: ./build.sh [--no-install]
set -euo pipefail
cd "$(dirname "$0")"

missing=()
for pc in gstreamer-1.0 gstreamer-app-1.0 gstreamer-video-1.0; do
    pkg-config --exists "$pc" || missing+=("$pc")
done
if ((${#missing[@]})); then
    echo "Missing dev packages for: ${missing[*]}" >&2
    echo "Install them with: sudo apt install libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev" >&2
    exit 1
fi

cargo build --release

if [[ "${1:-}" != "--no-install" ]]; then
    mkdir -p "$HOME/.local/bin"
    install -m 755 target/release/just-click-it "$HOME/.local/bin/just-click-it"
    echo "Installed to $HOME/.local/bin/just-click-it"
fi
