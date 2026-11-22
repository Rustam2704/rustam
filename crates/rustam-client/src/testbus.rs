//! A bus of a test's own: `dbus-daemon` on a socket in a folder of its own, activating nothing; it ends with the value.
use std::path::PathBuf;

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
        let mut daemon = std::process::Command::new("dbus-daemon")
            .args(["--nofork", "--print-address"]).arg(format!("--config-file={}", config.display()))
            .stdout(std::process::Stdio::piped()).spawn().expect("dbus-daemon");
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
