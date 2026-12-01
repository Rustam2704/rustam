//! Project tasks. `cargo run --release -p xtask -- install [--prefix <dir>]` builds rustam, stages the build as a package
//! (the four programs, the desktop entry and the icons) and has the package's own `rustam-ctl` seal and install it: what
//! an install does to the user's folders is owned by `rustam-update` (`rustam-ctl package` and `rustam-ctl install`).
//!
//! `cargo run --release -p xtask -- dist [--out DIR]` makes the release archive of this machine's platform: it builds the
//! clean, committed tree with `RUSTAM_BUILD_RELEASE=1` into `target/dist-build`, stages and seals the package like
//! `install` does, and writes `rustam-<version>-<platform>.tar.gz` (the package's files at the top level, sorted, owner
//! 0, the commit's time, no gzip name or time: the same commit gives the same bytes) and the `.json` beside it with the
//! size, the SHA-256 and the unpacked size that the release tool puts into the signed manifest. Nothing is signed,
//! uploaded or installed.
//!
//! `xtask keygen --out FILE` makes a release key pair (the secret key encrypted with a password of 16 or more
//! characters, the public key printed as one line for `crates/rustam-update/src/keys.txt`). `xtask manifest --version V
//! --dir DIR --key FILE` checks every archive that `dist` described in DIR, signs the manifest with that key and writes
//! `DIR/update.json`, the file the program updates itself from; it proves the signature with the keys of `keys.txt`
//! before it writes anything.
//!
//! `xtask publish --version V --key FILE [--gate PROGRAM] [--attaches-from A.B.C] [--repo OWNER/NAME] [--dir DIR]` takes
//! the DRAFT release `v<V>` that the release workflow left on GitHub to a published one, in this order: sign (download
//! the archives and their side files into DIR, write the signed `DIR/update.json`) -> gate (`PROGRAM DIR`, when given:
//! the bytes are final by then, and a refusal stops everything with nothing uploaded) -> upload (`update.json` only,
//! never over an existing asset) -> publish (the draft becomes the latest release). A published release is never
//! changed. Every call of `gh` goes through one function, `gh`, that tests replace.

use std::fs;
use std::path::Path;
use std::process::ExitCode;
use rustam_release::{Product, Tree};

const RUSTAM: Product<'static> = Product {
    name: "rustam",
    binaries: &["rustam-session", "rustam-ctl", "rustam-work", "rustam"],
    packages: &["rustam", "rustam-ctl", "rustam-session"],
    ctl: "rustam-ctl",
    window: "rustam",
    desktop: true,
    icon_sizes: &[16, 24, 32, 48, 64, 128, 256, 512],
    files: &[],
    addresses: rustam_release::Addresses::Download,
    sources: &["crates", "vendor", "Cargo.toml", "Cargo.lock", ".cargo", "dist"],
    keys_file: "crates/rustam-update/src/keys.txt",
};

const FEED_SOURCE: &str = "crates/rustam-update/src/feed.rs";

/// The repository's address (`https://github.com/<owner>/<repository>`) read from `feed::ADDRESS` in the source text, so
/// the manifest's defaults and the feed's address cannot drift apart.
fn repository_of(feed_source: &str) -> Option<String> {
    let after = feed_source.split_once("pub const ADDRESS: &str = \"")?.1;
    let address = after.split_once('"')?.0;
    Some(address.split_once("/releases/latest/")?.0.to_string())
}
/// The repository's address as `feed.rs` of the tree at `root` has it.
fn repository(root: &Path) -> Result<String, String> {
    let source = fs::read_to_string(root.join(FEED_SOURCE)).map_err(|e| format!("{FEED_SOURCE}: {e}"))?;
    repository_of(&source).ok_or_else(|| format!("{FEED_SOURCE}: no ADDRESS with /releases/latest/ in it"))
}
fn main() -> ExitCode {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tree = Tree { root: &root, repository: &|| repository(&root) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    rustam_release::run(&RUSTAM, &tree, &args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_address_comes_from_the_feed_source() {
        let source = "/// Where\npub const ADDRESS: &str = \"https://github.com/O/R/releases/latest/download/update.json\";\n";
        assert_eq!(repository_of(source).as_deref(), Some("https://github.com/O/R"));
        assert_eq!(repository_of("nothing"), None);
        let real = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(FEED_SOURCE)).unwrap();
        assert_eq!(repository_of(&real).as_deref(), Some("https://github.com/Rustam2704/rustam"));
    }
}
