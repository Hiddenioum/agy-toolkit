#!/bin/sh
set -eu

REPO="Hiddenioum/agy-toolkit"
BASE_URL="https://github.com/$REPO/releases/latest/download"

os=$(uname -s)
if [ "$os" != "Linux" ]; then
  echo "This installer is only for Linux." >&2
  exit 1
fi

machine=$(uname -m)
case "$machine" in
  x86_64|amd64) arch="x64" ;;
  aarch64|arm64) arch="arm64" ;;
  *)
    echo "Unsupported architecture: $machine" >&2
    exit 1
    ;;
esac

if command -v curl >/dev/null 2>&1; then
  fetch() { curl -fsSL "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
  fetch() { wget -qO "$2" "$1"; }
else
  echo "Neither curl nor wget is installed." >&2
  exit 1
fi

asset="agy-toolkit-linux-$arch.tar.gz"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "Downloading AGY Toolkit ($arch)..."
fetch "$BASE_URL/$asset" "$tmp/$asset"
fetch "$BASE_URL/SHA256SUMS" "$tmp/SHA256SUMS"

expected=$(awk -v f="$asset" '$2 == f { print $1; exit }' "$tmp/SHA256SUMS")
if [ -z "$expected" ]; then
  echo "Checksum for $asset was not found in SHA256SUMS." >&2
  exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$tmp/$asset" | awk '{ print $1 }')
elif command -v shasum >/dev/null 2>&1; then
  actual=$(shasum -a 256 "$tmp/$asset" | awk '{ print $1 }')
else
  echo "Neither sha256sum nor shasum is installed." >&2
  exit 1
fi

if [ "$actual" != "$expected" ]; then
  echo "SHA-256 checksum mismatch for $asset." >&2
  exit 1
fi

install_dir="$HOME/.local/opt/agy-toolkit"
bin_dir="$HOME/.local/bin"
apps_dir="$HOME/.local/share/applications"
icon_dir="$HOME/.local/share/icons/hicolor/128x128/apps"

mkdir -p "$install_dir" "$bin_dir" "$apps_dir" "$icon_dir"
tar -xzf "$tmp/$asset" -C "$tmp"

if [ ! -f "$tmp/agy-toolkit/agy-toolkit" ]; then
  echo "Downloaded archive is missing agy-toolkit binary." >&2
  exit 1
fi

install -m 0755 "$tmp/agy-toolkit/agy-toolkit" "$install_dir/.agy-toolkit.new"
mv -f "$install_dir/.agy-toolkit.new" "$install_dir/agy-toolkit"

if [ -f "$tmp/agy-toolkit/icon.png" ]; then
  install -m 0644 "$tmp/agy-toolkit/icon.png" "$install_dir/icon.png"
  install -m 0644 "$tmp/agy-toolkit/icon.png" "$icon_dir/agy-toolkit.png"
fi

ln -sf "$install_dir/agy-toolkit" "$bin_dir/agy-toolkit"

cat > "$apps_dir/AGY Toolkit.desktop" <<EOF
[Desktop Entry]
Categories=Development;
Comment=Desktop manager for Antigravity installations, patches, and accounts
Exec=$install_dir/agy-toolkit
StartupWMClass=agy-toolkit
Icon=$install_dir/icon.png
Name=AGY Toolkit
Terminal=false
Type=Application
EOF

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$apps_dir" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" >/dev/null 2>&1 || true
fi

echo "AGY Toolkit installed to $install_dir/agy-toolkit"
case ":$PATH:" in
  *":$bin_dir:"*) ;;
  *) echo "Note: add $bin_dir to your PATH to launch 'agy-toolkit' from a terminal." ;;
esac
