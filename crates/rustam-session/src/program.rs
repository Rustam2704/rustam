use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
use std::ffi::{CString, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};

/// The default handling of `signal`, by the kernel's own call. glibc's `signal` refuses its two internal signals (32 and
/// 33) and leaves them as they were; and `posix_spawn` of glibc (what `cargo`, or any launcher written in Rust that spawns
/// without a hook, uses) leaves signal 32 ignored in the process it starts, and an ignored signal survives exec. Only the
/// kernel's call takes every signal back, so the program starts as a fresh process does. Async-signal-safe: one syscall.
///
/// # Safety
/// For the forked child before exec, as every use of libc in `pre_exec`.
unsafe fn default_signal(signal: libc::c_int) {
    // The kernel's `struct sigaction` is four words or fewer on every architecture; all zero is the handler SIG_DFL, no
    // flags, an empty mask. 8 is the size of the kernel's signal set.
    let action = [0u64; 4];
    // SAFETY: `action` is valid for the call; the old action is not asked for.
    unsafe { libc::syscall(libc::SYS_rt_sigaction, signal, action.as_ptr(), std::ptr::null::<u8>(), 8usize) };
}

pub struct Program {
    pub child: Child,
    pub pidfd: OwnedFd,
}
impl Program {
    pub fn start(
        command: &[String],
        env: &[(OsString, OsString)],
        slave: &File,
        master: &File,
        job: Option<&Path>,
    ) -> io::Result<Self> {
        let mut cmd = Command::new(&command[0]);
        cmd.args(&command[1..]);
        // What systemd told this unit about itself is not the program's (`names::UNIT_ONLY_ENV`): taken out first, so
        // a variable of that name the launch asked for by its own means (`env`) still reaches the program.
        for own in rustam_proto::names::UNIT_ONLY_ENV { cmd.env_remove(own); }
        // Only the program's environment: the session's own stays as it is.
        cmd.envs(env.iter().map(|(name, value)| (name, value)));
        cmd.stdin(Stdio::from(slave.try_clone()?));
        cmd.stdout(Stdio::from(slave.try_clone()?));
        cmd.stderr(Stdio::from(slave.try_clone()?));
        let slave_fd = slave.as_raw_fd();
        let master_fd = master.as_raw_fd();
        let procs = job
            .map(|path| CString::new(path.join("cgroup.procs").as_os_str().as_bytes()))
            .transpose()?;
        // SAFETY: pre_exec runs in the forked child. The closure uses only libc syscalls and prebuilt data.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(slave_fd, libc::TIOCSCTTY, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                if let Some(path) = &procs {
                    let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                    if fd < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    let data = b"0\n";
                    let written = libc::write(fd, data.as_ptr().cast(), data.len());
                    let result = if written == data.len() as isize {
                        Ok(())
                    } else {
                        Err(io::Error::last_os_error())
                    };
                    libc::close(fd);
                    result?;
                }
                libc::close(master_fd);
                // The program gets the signals as a fresh process does, not as its launcher left them (an ignored
                // SIGHUP under nohup survives fork and exec and would make the hangup of "End" do nothing).
                for signal in 1..=libc::SIGRTMAX() {
                    if signal != libc::SIGKILL && signal != libc::SIGSTOP {
                        default_signal(signal);
                    }
                }
                let mut set = std::mem::zeroed::<libc::sigset_t>();
                libc::sigemptyset(&mut set);
                let rc = libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
                if rc != 0 {
                    return Err(io::Error::from_raw_os_error(rc));
                }
                Ok(())
            });
        }
        let child = cmd.spawn()?;
        let pid = Pid::from_raw(child.id() as i32)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid child pid"))?;
        let pidfd = pidfd_open(pid, PidfdFlags::empty()).map_err(io::Error::from)?;
        Ok(Self { child, pidfd })
    }
    pub fn reap(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }
    // A graceful hangup, always addressed through the pidfd.
    pub fn hangup(&self) -> io::Result<()> {
        pidfd_send_signal(&self.pidfd, Signal::HUP).map_err(io::Error::from)
    }
    /// SIGTERM to the program alone (the job has no cgroup to name the rest), through the pidfd.
    pub fn terminate(&self) -> io::Result<()> {
        pidfd_send_signal(&self.pidfd, Signal::TERM).map_err(io::Error::from)
    }
    /// SIGKILL to the program alone, through the pidfd.
    pub fn kill(&self) -> io::Result<()> {
        pidfd_send_signal(&self.pidfd, Signal::KILL).map_err(io::Error::from)
    }
    pub fn winch(&self) -> io::Result<()> {
        pidfd_send_signal(&self.pidfd, Signal::WINCH).map_err(io::Error::from)
    }
}
