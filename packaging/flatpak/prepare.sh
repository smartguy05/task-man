#!/usr/bin/env bash
# Vendor the Rust dependencies so flatpak-builder can compile offline (no third-party
# generator script needed: `cargo vendor` ships with cargo). Run before flatpak-builder:
#   packaging/flatpak/prepare.sh
#   flatpak-builder --user --install --force-clean packaging/flatpak/build-dir packaging/flatpak/io.github.smartguy05.TaskMan.yml
set -euo pipefail
cd "$(dirname "$0")/../.."
cargo vendor --locked packaging/flatpak/vendor > packaging/flatpak/cargo-config.toml
echo "vendored $(find packaging/flatpak/vendor -maxdepth 1 -mindepth 1 -type d | wc -l) crates"
