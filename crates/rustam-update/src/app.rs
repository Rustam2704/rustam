//! The program this crate installs and updates, as a value: every name the code would otherwise spell out.

/// A program that is installed and updated by this crate.
#[derive(Debug, PartialEq, Eq)]
pub struct App {
    /// "rustam": the install lives in `<data>/<name>/`.
    pub name: &'static str,
    /// The programs of a package, at the top of its directory (mode 0755, linked into the bin folder), sorted.
    pub binaries: &'static [&'static str],
    /// The program that has the window: the one a hand-over starts (`<versions>/<id>/<window>`).
    pub window: &'static str,
    /// The program run as `<dir>/<answers> --version` to prove a downloaded build starts.
    pub answers: &'static str,
    /// The address of the signed update list when the environment names nothing else.
    pub feed: &'static str,
    /// The environment variable that may name another signed update list.
    pub feed_variable: &'static str,
    /// The trusted public keys, one per line, with empty and `#` lines ignored.
    pub keys: &'static str,
    /// A package may hold the launcher entry `share/applications/<name>.desktop`.
    pub desktop: bool,
    /// A package may hold icons `share/icons/hicolor/<N>x<N>/apps/<name>.png`.
    pub icons: bool,
    /// Other files under `share/` a package may hold, exact paths (a service's unit: `share/systemd/user/x.service`).
    pub files: &'static [&'static str],
    /// The words of the errors that say what a package may hold: (when sealing, when opening).
    pub may_hold: (&'static str, &'static str),
}

/// rustam itself.
pub const RUSTAM: App = App {
    name: "rustam",
    binaries: &["rustam", "rustam-ctl", "rustam-session", "rustam-work"],
    window: "rustam",
    answers: "rustam-ctl",
    feed: crate::feed::ADDRESS,
    feed_variable: "RUSTAM_UPDATE_FEED",
    keys: include_str!("keys.txt"),
    desktop: true,
    icons: true,
    files: &[],
    may_hold: (
        "expected one of the four programs or a file under share/",
        "expected one of the four programs, share/applications/rustam.desktop or share/icons/hicolor/<N>x<N>/apps/rustam.png",
    ),
};

impl App {
    /// The compiled-in keys, one base64 minisign public key each; empty lines and `#` lines are skipped.
    pub fn keys(&self) -> Vec<&'static str> {
        self.keys.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).collect()
    }

    /// Whether a relative path belongs in this program's package.
    pub fn path_ok(&self, path: &str) -> bool {
        if self.binaries.contains(&path) || self.files.iter().any(|file| file.starts_with("share/") && *file == path) {
            return true;
        }
        if self.desktop && path == format!("share/applications/{}.desktop", self.name) {
            return true;
        }
        if !self.icons { return false; }
        let Some(size) = path.strip_prefix("share/icons/hicolor/").and_then(|rest| rest.strip_suffix(&format!("/apps/{}.png", self.name))) else { return false };
        let number = |text: &str| !text.is_empty() && text.len() <= 4 && text.bytes().all(|b| b.is_ascii_digit());
        size.split_once('x').is_some_and(|(w, h)| number(w) && w == h)
    }

    /// The installed mode of a package file.
    pub fn mode_of(&self, path: &str) -> u32 { if self.binaries.contains(&path) { 0o755 } else { 0o644 } }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAEMON: App = App {
        name: "daemon", binaries: &["daemon"], window: "daemon", desktop: false, icons: false,
        answers: "daemon", feed: "https://example.test/update.json", feed_variable: "DAEMON_UPDATE_FEED", keys: "",
        files: &["share/systemd/user/daemon.service"], may_hold: ("package file", "package file"),
    };

    #[test]
    fn rustam_paths_and_modes() {
        for path in ["rustam", "rustam-ctl", "rustam-session", "rustam-work"] {
            assert!(RUSTAM.path_ok(path), "{path}");
            assert_eq!(RUSTAM.mode_of(path), 0o755);
        }
        for path in ["share/applications/rustam.desktop", "share/icons/hicolor/48x48/apps/rustam.png", "share/icons/hicolor/0001x0001/apps/rustam.png"] {
            assert!(RUSTAM.path_ok(path), "{path}");
            assert_eq!(RUSTAM.mode_of(path), 0o644);
        }
        for path in ["", "surprise", "/etc/passwd", "share/../rustam", "share/rustam/current", "share/dbus-1/services/x.service", "share/systemd/user/x.service", "share/applications/other.desktop", "share/icons/hicolor/48x48/apps/other.png", "share/icons/hicolor/48x32/apps/rustam.png", "share/icons/hicolor/x48/apps/rustam.png", "share/icons/hicolor/12345x12345/apps/rustam.png"] {
            assert!(!RUSTAM.path_ok(path), "{path}");
        }
    }

    #[test]
    fn a_service_package_has_only_its_program_and_unit() {
        for path in ["daemon", "share/systemd/user/daemon.service"] { assert!(DAEMON.path_ok(path), "{path}"); }
        assert_eq!(DAEMON.mode_of("daemon"), 0o755);
        assert_eq!(DAEMON.mode_of("share/systemd/user/daemon.service"), 0o644);
        for path in ["share/applications/daemon.desktop", "share/icons/hicolor/48x48/apps/daemon.png", "share/systemd/user/other.service", "other"] {
            assert!(!DAEMON.path_ok(path), "{path}");
        }
    }

    #[test]
    fn keys_skip_comments_and_empty_lines() {
        let app = App { keys: "# one\n\n  KEYA  \n#KEYB\nKEYC\n", ..DAEMON };
        assert_eq!(app.keys(), ["KEYA", "KEYC"]);
        assert!(DAEMON.keys().is_empty());
    }
}
