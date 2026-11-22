#!/bin/bash
# Install rustam for this user: three binaries into ~/.local/bin, the launcher entry and the icons.
# The window finds rustam-session and rustam-ctl beside its own binary, so the three always go together.
set -eu
R=$(dirname "$(dirname "$(realpath "$0")")"); BIN=$HOME/.local/bin; DATA=${XDG_DATA_HOME:-$HOME/.local/share}
for crate in rustam-session rustam-ctl rustam; do
    CARGO_TARGET_DIR=$R/target/install cargo install --quiet --locked --path "$R/crates/$crate" --root "$HOME/.local"
done
for s in 16 24 32 48 64 128 256 512; do install -Dm644 "$R/dist/icons/rustam-$s.png" "$DATA/icons/hicolor/${s}x${s}/apps/rustam.png"; done
sed "s|@BIN@|$BIN|" "$R/dist/rustam.desktop" | install -Dm644 /dev/stdin "$DATA/applications/rustam.desktop"
"$BIN/rustam" --version
