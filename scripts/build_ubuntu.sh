#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/build_unix.sh
case "${1:-}" in
  --help|-h) echo "Usage: $0 [--build-only]"; exit 0 ;;
  --build-only|'') ;;
  *) fail "Unknown option: $1" ;;
esac
[[ -f /etc/os-release ]] && grep -Eq '^ID="?ubuntu"?$' /etc/os-release || fail "Ubuntu required"
packages=(build-essential pkg-config curl ca-certificates file git libssl-dev
  libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev
  librsvg2-dev libxdo-dev patchelf python3 python3-venv)
missing=()
for pkg in "${packages[@]}"; do
  [[ "$(dpkg-query -W -f='${Status}' "$pkg" 2>/dev/null || true)" == "install ok installed" ]] || missing+=("$pkg")
done
if (( ${#missing[@]} )); then
  as_root() { if (( EUID == 0 )); then "$@"; else sudo "$@"; fi; }
  as_root apt-get update
  as_root apt-get install -y "${missing[@]}"
fi
prepare_toolchain
node scripts/build_desktop.mjs
target="${CARGO_TARGET_DIR:-target}/release"
echo "Packages: $target/bundle/deb/"
if [[ "${1:-}" != --build-only ]]; then
  if [[ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
    echo "No graphical session. Start $target/jcowork-desktop from the project root."
    exit 0
  fi
  exec "$target/jcowork-desktop"
fi
