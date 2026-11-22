use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub fn unit_path(text: &str) -> io::Result<PathBuf> {
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing unified cgroup"))?;
    if line.is_empty() || line.contains(' ') || !line.starts_with('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid cgroup path",
        ));
    }
    let path = Path::new(line);
    let unit = if path.file_name().is_some_and(|name| name == "main") {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    Ok(Path::new("/sys/fs/cgroup").join(unit.strip_prefix("/").unwrap_or(unit)))
}

pub struct Job {
    pub path: Option<PathBuf>,
    watch: Option<File>,
}

impl Job {
    pub fn create(no_cgroup: bool) -> io::Result<Self> {
        if no_cgroup {
            eprintln!("warning: --no-cgroup disables job tracking; smoke test only");
            return Ok(Self {
                path: None,
                watch: None,
            });
        }
        let path = unit_path(&fs::read_to_string("/proc/self/cgroup")?)?.join("job");
        fs::create_dir(&path)?;
        // SAFETY: inotify_init1 creates a new descriptor and reads no caller memory.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: inotify_init1 returned a uniquely owned descriptor.
        let watch = unsafe { File::from_raw_fd(fd) };
        let name = std::ffi::CString::new(path.join("cgroup.events").as_os_str().as_bytes())?;
        // SAFETY: name is a valid nul-terminated path; watch is a live inotify descriptor.
        if unsafe { libc::inotify_add_watch(watch.as_raw_fd(), name.as_ptr(), libc::IN_MODIFY) } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            path: Some(path),
            watch: Some(watch),
        })
    }
    pub fn watch(&self) -> Option<&File> {
        self.watch.as_ref()
    }
    pub fn drain_events(&self) -> io::Result<()> {
        let Some(watch) = &self.watch else {
            return Ok(());
        };
        let mut buf = [0u8; 4096];
        loop {
            match (&*watch).read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }
    pub fn populated(&self) -> io::Result<bool> {
        let Some(path) = &self.path else {
            return Ok(false);
        };
        for line in fs::read_to_string(path.join("cgroup.events"))?.lines() {
            if let Some(value) = line.strip_prefix("populated ") {
                return match value {
                    "0" => Ok(false),
                    "1" => Ok(true),
                    _ => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid populated value",
                    )),
                };
            }
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing populated value",
        ))
    }
    pub fn procs(&self) -> io::Result<Vec<u32>> {
        let Some(path) = &self.path else {
            return Ok(Vec::new());
        };
        fs::read_to_string(path.join("cgroup.procs"))?
            .lines()
            .map(|s| {
                s.parse()
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid pid"))
            })
            .collect()
    }
    /// SIGTERM to every process of the job. Each is addressed through a pidfd opened now, so a signal never reaches
    /// another process that later got the same number; a process already gone is skipped. The session process is not
    /// in the job (`job/cgroup.procs` holds only the program's side), so it never signals itself.
    pub fn term_all(&self) -> io::Result<()> {
        for pid in self.procs()? {
            let Some(pid) = rustix::process::Pid::from_raw(pid as i32) else { continue };
            let Ok(fd) = rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()) else {
                continue;
            };
            match rustix::process::pidfd_send_signal(&fd, rustix::process::Signal::TERM) {
                Ok(()) | Err(rustix::io::Errno::SRCH) => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
    // Explicit end of every process in the delegated job.
    pub fn kill_all(&self) -> io::Result<()> {
        if let Some(path) = &self.path {
            fs::write(path.join("cgroup.kill"), "1")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unit_paths() {
        assert_eq!(
            unit_path("0::/user.slice/u.service/main\n").unwrap(),
            PathBuf::from("/sys/fs/cgroup/user.slice/u.service")
        );
        assert_eq!(
            unit_path("0::/user.slice/u.service\n").unwrap(),
            PathBuf::from("/sys/fs/cgroup/user.slice/u.service")
        );
        assert!(unit_path("0::/user.slice/bad name.service/main\n").is_err());
    }
}
