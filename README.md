# rustam

A hub of terminal sessions for Linux: projects on the left, their Claude Code, Codex and other terminal sessions as
tabs, in one window. Pure Rust. Every session runs in its own systemd user unit, so sessions outlive the window:
closing, restarting or updating the window never ends them.

## Install

```sh
curl -fsSL https://github.com/Rustam2704/rustam/releases/latest/download/install.sh | sh
```

Needs: Linux with Wayland and a systemd user manager, glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and
later), an x86-64 CPU with AVX2 or an ARM64 CPU. Nothing is installed system-wide: the build goes to
`~/.local/share/rustam/versions/`, the commands are linked into `~/.local/bin`.

## Update

The account menu (bottom left) has the row **Update to …** when a newer release exists: one click downloads it,
installs it beside the running one and restarts the window; sessions keep running. From a terminal:
`rustam-ctl update`, and `rustam-ctl update --back` returns to the build before.

Releases are signed. A running rustam installs only what verifies against the keys compiled into it
(`crates/rustam-update/src/keys.txt`).

## Build from source

```sh
# Debian/Ubuntu names; FreeType 2.12 or newer is needed to build
sudo apt install build-essential pkg-config libxkbcommon-dev libasound2-dev libsystemd-dev libfontconfig1-dev libfreetype-dev
cargo run --release -p xtask -- install
```

`xtask install` builds the four programs (`rustam`, `rustam-session`, `rustam-ctl`, `rustam-work`), installs them as
a build of their own next to the one before, and hands the running window over to it. On x86-64 the build targets
`x86-64-v3` (`.cargo/config.toml`).

`cargo test --workspace` starts nothing on your systemd. The tests that start real transient units and slices in your
user session (named `qf7-live-*`, `pmem*`; each stops its own units when it ends) are ignored by default; run them on
purpose after `cargo build --workspace` with `cargo test -p rustam-client live -- --ignored` and
`cargo test -p rustam-ctl --test work_live -- --ignored`.
