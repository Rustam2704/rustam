//! A one-shot KWin script: KWin lets only its own scripts see and move windows, so raising the window of the program a
//! file went to means writing a `.js` file, having KWin load it and run it once, and removing the file. The calls
//! (`org.kde.KWin`): `/Scripting` `org.kde.kwin.Scripting.unloadScript(s name)` and `loadScript(s file, s name) -> i`,
//! then `/Scripting/Script<i>` `org.kde.kwin.Script.run()`. The order of the calls is the user's ([`crate::act`]
//! unloads, loads and runs and stops at the first error); [`Scripting`] is the seam the tests drive with a fake.
//! (translated from the panel's `dbus/kwin_oneshot.rs`, the part open-path used)

use std::collections::hash_map::RandomState;
use std::fs::{self, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use zbus::blocking::Connection;

pub const KWIN: &str = "org.kde.KWin";
pub const SCRIPTING_PATH: &str = "/Scripting";
pub const SCRIPTING_IFACE: &str = "org.kde.kwin.Scripting";
pub const SCRIPT_IFACE: &str = "org.kde.kwin.Script";

/// The three calls of a one-shot script. An error is its text (the user decides whether it matters).
pub trait Scripting {
    /// `unloadScript(name)`; KWin's boolean answer is not read.
    fn unload(&self, name: &str) -> Result<(), String>;
    /// `loadScript(file, name) -> i`: the script's number.
    fn load(&self, file: &Path, name: &str) -> Result<i32, String>;
    /// `/Scripting/Script<number>` `run()`.
    fn run(&self, number: i32) -> Result<(), String>;
}

/// The object of a loaded script.
pub fn script_path(number: i32) -> String {
    format!("{SCRIPTING_PATH}/Script{number}")
}

/// [`Scripting`] over a blocking session connection of its own. Every call waits at most the given time (the
/// connection's method timeout).
pub struct ZbusScripting {
    conn: Connection,
}

impl ZbusScripting {
    /// A new session connection whose calls wait at most `timeout`.
    pub fn session(timeout: Duration) -> zbus::Result<ZbusScripting> {
        let conn = zbus::blocking::connection::Builder::session()?.method_timeout(timeout).build()?;
        Ok(ZbusScripting { conn })
    }
}

impl Scripting for ZbusScripting {
    fn unload(&self, name: &str) -> Result<(), String> {
        self.conn.call_method(Some(KWIN), SCRIPTING_PATH, Some(SCRIPTING_IFACE), "unloadScript", &(name,)).map(|_| ()).map_err(|e| e.to_string())
    }

    fn load(&self, file: &Path, name: &str) -> Result<i32, String> {
        let file = file.to_string_lossy();
        let reply = self
            .conn
            .call_method(Some(KWIN), SCRIPTING_PATH, Some(SCRIPTING_IFACE), "loadScript", &(file.as_ref(), name))
            .map_err(|e| e.to_string())?;
        reply.body().deserialize::<i32>().map_err(|e| e.to_string())
    }

    fn run(&self, number: i32) -> Result<(), String> {
        self.conn.call_method(Some(KWIN), script_path(number).as_str(), Some(SCRIPT_IFACE), "run", &()).map(|_| ()).map_err(|e| e.to_string())
    }
}

/// The directory of the script file: `XDG_RUNTIME_DIR`, else the temporary directory.
pub fn runtime_dir(env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    env("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map_or_else(std::env::temp_dir, PathBuf::from)
}

/// The script's text in `<dir>/tmp<random>.js` (mode 0600, made new); the file is removed when this is dropped.
pub struct ScriptFile {
    path: PathBuf,
}

impl ScriptFile {
    pub fn write(dir: &Path, text: &str) -> std::io::Result<ScriptFile> {
        let mut last = None;
        for _ in 0..16 {
            let random = RandomState::new().build_hasher().finish();
            let path = dir.join(format!("tmp{random:016x}.js"));
            match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
                Ok(mut f) => {
                    let file = ScriptFile { path };
                    f.write_all(text.as_bytes())?;
                    return Ok(file);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| std::io::Error::other("no free name")))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScriptFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_file_is_new_private_and_removed_when_dropped() {
        use std::os::unix::fs::PermissionsExt;
        let dir = rustam_testdir::TestDir::new("openpath", "script-file");
        let file = ScriptFile::write(dir.path(), "x").unwrap();
        let path = file.path().to_path_buf();
        assert_eq!(fs::read_to_string(&path).unwrap(), "x");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        drop(file);
        assert!(!path.exists());
        assert!(ScriptFile::write(&dir.path().join("missing"), "x").is_err());
    }

    #[test]
    fn runtime_dir_is_xdg_else_the_temp_dir() {
        assert_eq!(runtime_dir(&|_| Some("/run/user/7".into())), PathBuf::from("/run/user/7"));
        assert_eq!(runtime_dir(&|_| Some(String::new())), std::env::temp_dir());
        assert_eq!(runtime_dir(&|_| None), std::env::temp_dir());
        assert_eq!(script_path(3), "/Scripting/Script3");
    }
}
