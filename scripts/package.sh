#!/usr/bin/env bash
# Build the printer binary and bundle the matching installer, docs and checksums.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
name=q2screen-$version-aarch64
dest=target/release-v$version
./scripts/build-device.sh "$@"
mkdir -p "$dest"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
pkg="$work/$name"
mkdir -p "$pkg/scripts" "$pkg/assets/fonts"
cp target/aarch64-unknown-linux-gnu/release/q2screen "$pkg/q2screen"
cp q2screen.sh README.md LICENSE "$pkg/"
cp scripts/device.sh scripts/*.service "$pkg/scripts/"
cp assets/fonts/OFL.txt "$pkg/assets/fonts/"
cp -r docs "$pkg/"
(cd "$pkg" && sha256sum q2screen q2screen.sh scripts/* > SHA256SUMS)
tar -C "$work" -czf "$dest/$name.tar.gz" "$name"
cp "$pkg/q2screen" "$dest/$name"
(cd "$dest" && sha256sum "$name" > "$name.sha256" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
echo "Release files: $dest"
