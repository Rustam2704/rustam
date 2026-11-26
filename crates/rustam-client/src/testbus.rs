//! A bus of a test's own: `dbus-daemon` on a socket in a folder of its own, activating nothing; it ends with the value.
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

/// The tests of this crate run as threads of one process, and a child between its fork and its exec holds a copy of
/// every descriptor of the process — the `flock` of a session's directory too (`launch::lock_dir`): a lock a test has
/// let go stays held until that child runs its program. A test that checks that a let-go lock is free holds this for
/// its time, and every spawn of the tests goes under it. `Command::spawn` returns only once the child has exec'd (the
/// descriptors close on exec), so a spawn need not hold it for longer.
static SPAWNS: Mutex<()> = Mutex::new(());

/// No child of this process is started while the guard lives. A test that failed while it held it does not stop the
/// others.
pub(crate) fn no_spawn() -> MutexGuard<'static, ()> {
    SPAWNS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) struct PrivateBus { daemon: std::process::Child, pub address: String, dir: PathBuf }
impl PrivateBus {
    pub fn start(tag: &str) -> Self {
        use std::io::BufRead;
        let dir = std::env::temp_dir().join(format!("rustam-client-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("bus.conf");
        std::fs::write(&config, format!(
            "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
             \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n<busconfig><type>session</type>\
             <listen>unix:path={}</listen><auth>EXTERNAL</auth><policy context=\"default\">\
             <allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy>\
             </busconfig>\n", dir.join("bus").display())).unwrap();
        let spawn = no_spawn();
        let mut daemon = std::process::Command::new("dbus-daemon")
            .args(["--nofork", "--print-address"]).arg(format!("--config-file={}", config.display()))
            .stdout(std::process::Stdio::piped()).spawn().expect("dbus-daemon");
        drop(spawn);
        let mut address = String::new();
        std::io::BufReader::new(daemon.stdout.take().unwrap()).read_line(&mut address).unwrap();
        Self { daemon, address: address.trim().to_owned(), dir }
    }
}
impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_file(self.dir.join("bus"));
        let _ = std::fs::remove_file(self.dir.join("bus.conf"));
        let _ = std::fs::remove_dir(&self.dir);
    }
}
