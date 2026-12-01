use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rustam_proto::names;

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

/// Whether the process whose `/proc/<pid>/cgroup` text is `text` sits in the unit's own cgroup and not in its `main/`.
/// That is a unit of a systemd older than 254, which does not know `DelegateSubgroup=main`: the cgroup then holds the
/// process itself, so no controller can be enabled below it and `job/` would be a sibling of a busy cgroup. The process
/// first goes into a `main/` of its own making (`enter_main`); where systemd made `main/` it is already in it.
pub fn must_enter_main(text: &str) -> bool {
    text.lines().find_map(|line| line.strip_prefix("0::"))
        .and_then(|line| line.rsplit('/').next())
        .is_some_and(|last| last.ends_with(".service"))
}

/// Makes `<unit>/main` and moves this whole process into it. A `main/` that is there already is used.
fn enter_main(unit: &Path) -> io::Result<()> {
    let main = unit.join("main");
    match fs::create_dir(&main) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    fs::write(main.join("cgroup.procs"), std::process::id().to_string())
}

/// Whether `name` is `user@<digits>.service`, the user manager's unit.
fn user_manager_unit(name: &str) -> bool {
    name.strip_prefix("user@")
        .and_then(|rest| rest.strip_suffix(".service"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// The cgroup directory of the slice unit `slice_name` of this user's manager, found from the text of
/// `/proc/self/cgroup`. systemd nests a slice by the dashes of its name: `a-b-c.slice` is `a.slice/a-b.slice/a-b-c.slice`
/// under the manager's root (`…/user@<uid>.service`). `None` when the text has no user manager or the name is no slice.
pub fn slice_dir(proc_cgroup_text: &str, slice_name: &str) -> Option<PathBuf> {
    let line = proc_cgroup_text.lines().find_map(|line| line.strip_prefix("0::"))?;
    let mut root = PathBuf::from("/sys/fs/cgroup");
    let mut found = false;
    for part in line.split('/').filter(|part| !part.is_empty()) {
        root.push(part);
        if user_manager_unit(part) {
            found = true;
            break;
        }
    }
    if !found {
        return None;
    }
    let stem = slice_name.strip_suffix(".slice")?;
    let mut name = String::new();
    for part in stem.split('-') {
        if part.is_empty() || part.contains('/') {
            return None;
        }
        if !name.is_empty() {
            name.push('-');
        }
        name.push_str(part);
        root.push(format!("{name}.slice"));
    }
    Some(root)
}

/// Whether `name` is a scope of session `id`: `rustam-w-<id>-<digits>.scope`, the id exactly.
pub fn own_scope(name: &str, id: &str) -> bool {
    if id.is_empty() {
        return false;
    }
    let Some(pid) = name
        .strip_prefix(names::WORK_SCOPE_PREFIX)
        .and_then(|rest| rest.strip_prefix(id))
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.strip_suffix(".scope"))
    else {
        return false;
    };
    !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())
}

const JOB_MASK: u32 = libc::IN_MODIFY;
const SCOPE_MASK: u32 = libc::IN_MODIFY;
const SLICE_MASK: u32 = libc::IN_CREATE | libc::IN_DELETE | libc::IN_DELETE_SELF | libc::IN_ONLYDIR;
const PARENT_MASK: u32 = libc::IN_CREATE | libc::IN_ONLYDIR;
/// Events that change which scopes exist (or whether the slice does).
const SHAPE_EVENTS: u32 = libc::IN_CREATE | libc::IN_DELETE | libc::IN_DELETE_SELF | libc::IN_IGNORED;

fn add_watch(fd: i32, path: &Path, mask: u32) -> io::Result<i32> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: name is a valid nul-terminated path; fd is a live inotify descriptor.
    let wd = unsafe { libc::inotify_add_watch(fd, name.as_ptr(), mask) };
    if wd < 0 { Err(io::Error::last_os_error()) } else { Ok(wd) }
}

fn remove_watch(fd: i32, wd: i32) {
    // SAFETY: fd is a live inotify descriptor; a watch the kernel already dropped answers EINVAL, which is fine.
    unsafe { libc::inotify_rm_watch(fd, wd) };
}

/// A cgroup that is gone answers ENOENT, or ENODEV on a file opened before it was removed.
fn gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENODEV)
}

fn invalid(text: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

fn read_populated(dir: &Path) -> io::Result<bool> {
    for line in fs::read_to_string(dir.join("cgroup.events"))?.lines() {
        if let Some(value) = line.strip_prefix("populated ") {
            return match value {
                "0" => Ok(false),
                "1" => Ok(true),
                _ => Err(invalid("invalid populated value")),
            };
        }
    }
    Err(invalid("missing populated value"))
}

fn read_procs(dir: &Path) -> io::Result<Vec<u32>> {
    fs::read_to_string(dir.join("cgroup.procs"))?
        .lines()
        .map(|s| s.parse().map_err(|_| invalid("invalid pid")))
        .collect()
}

/// What the inotify descriptor watches besides `job/cgroup.events`.
#[derive(Default)]
struct Followed {
    /// The watch of the slice directory, when it exists.
    slice_wd: Option<i32>,
    /// The watch of the slice's parent, while the slice does not exist (to see it appear).
    parent_wd: Option<i32>,
    /// The scopes of this session found in the slice, by name, with the watch of their `cgroup.events`.
    scopes: BTreeMap<String, i32>,
}

/// Everything alive in the session: its `job/` cgroup and the work scopes of the same session
/// (`rustam-w-<id>-<pid>.scope` of the work slice, where `rustam-work` moves each heavy command).
pub struct Job {
    pub path: Option<PathBuf>,
    watch: Option<File>,
    slice: Option<PathBuf>,
    id: String,
    followed: Mutex<Followed>,
}

impl Job {
    pub fn create(no_cgroup: bool, id: &str) -> io::Result<Self> {
        if no_cgroup {
            eprintln!("warning: --no-cgroup disables job tracking; smoke test only");
            return Ok(Self {
                path: None,
                watch: None,
                slice: None,
                id: id.to_owned(),
                followed: Mutex::new(Followed::default()),
            });
        }
        let text = fs::read_to_string("/proc/self/cgroup")?;
        let unit = unit_path(&text)?;
        if must_enter_main(&text) {
            enter_main(&unit)?;
        }
        let path = unit.join("job");
        fs::create_dir(&path)?;
        // The memory controller for `main/` and `job/`: systemd delegates the unit's cgroup but enables nothing below it, so
        // without this `job/` has no `memory.high` and the window's brake cannot hold a whole Codex or shell session at its
        // program (its `rustam-session` in `main/` stays free). A unit without memory accounting says so once and runs on.
        if let Err(e) = fs::write(unit.join("cgroup.subtree_control"), "+memory") {
            eprintln!("warning: no memory controller below {}: {e}; the program cannot be held on its own", unit.display());
        }
        // The launch says where this session's heavy work goes; one that says nothing is of a build from before the slice
        // moved (`names::WORK_SLICE_UNNAMED`).
        let slice_name = names::work_slice_of(std::env::var(names::WORK_SLICE_ENV).ok());
        let slice = slice_dir(&text, &slice_name);
        if slice.is_none() {
            eprintln!("warning: no work slice {slice_name} found; only job/ is followed");
        }
        Self::with_paths(path, slice, id.to_owned())
    }

    /// A job over an existing `job` directory and, when given, the slice directory (which may not exist yet) whose
    /// scopes of session `id` are part of the job. A slice that cannot be followed is reported, not an error.
    fn with_paths(job: PathBuf, slice: Option<PathBuf>, id: String) -> io::Result<Self> {
        // SAFETY: inotify_init1 creates a new descriptor and reads no caller memory.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: inotify_init1 returned a uniquely owned descriptor.
        let watch = unsafe { File::from_raw_fd(fd) };
        add_watch(fd, &job.join("cgroup.events"), JOB_MASK)?;
        let this = Self {
            path: Some(job),
            watch: Some(watch),
            slice,
            id,
            followed: Mutex::new(Followed::default()),
        };
        this.reconcile(&mut this.lock());
        Ok(this)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Followed> {
        self.followed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Brings the watches in line with the file system: the slice watch (or its parent's while the slice is missing),
    /// and one watch per own scope found now. Scanned, not derived from event names, so a scope created before its
    /// watch is still seen.
    fn reconcile(&self, f: &mut Followed) {
        let (Some(slice), Some(watch)) = (&self.slice, &self.watch) else { return };
        let fd = watch.as_raw_fd();
        if f.slice_wd.is_none() {
            match add_watch(fd, slice, SLICE_MASK) {
                Ok(wd) => f.slice_wd = Some(wd),
                Err(_) => {
                    // Not there (yet): watch the parent so its creation is seen, then look once more in case it
                    // appeared between the two.
                    if f.parent_wd.is_none()
                        && let Some(parent) = slice.parent()
                    {
                        match add_watch(fd, parent, PARENT_MASK) {
                            Ok(wd) => f.parent_wd = Some(wd),
                            Err(e) => eprintln!("warning: cannot watch {}: {e}; work scopes are not followed", parent.display()),
                        }
                    }
                    if let Ok(wd) = add_watch(fd, slice, SLICE_MASK) {
                        f.slice_wd = Some(wd);
                    }
                }
            }
        }
        let mut present = Vec::new();
        if f.slice_wd.is_some() {
            if let Some(wd) = f.parent_wd.take() {
                remove_watch(fd, wd);
            }
            if let Ok(entries) = fs::read_dir(slice) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(name) = name.to_str() else { continue };
                    if own_scope(name, &self.id) && entry.file_type().is_ok_and(|t| t.is_dir()) {
                        present.push(name.to_owned());
                    }
                }
            }
        }
        for name in &present {
            if !f.scopes.contains_key(name)
                && let Ok(wd) = add_watch(fd, &slice.join(name).join("cgroup.events"), SCOPE_MASK)
            {
                f.scopes.insert(name.clone(), wd);
            }
        }
        f.scopes.retain(|name, wd| {
            let keep = present.contains(name);
            if !keep {
                remove_watch(fd, *wd);
            }
            keep
        });
    }

    /// The directories of the scopes followed now.
    fn scope_dirs(&self) -> Vec<PathBuf> {
        let Some(slice) = &self.slice else { return Vec::new() };
        self.lock().scopes.keys().map(|name| slice.join(name)).collect()
    }

    pub fn watch(&self) -> Option<&File> {
        self.watch.as_ref()
    }

    /// Reads every pending event; when any of them changes which scopes exist, reconciles with the file system.
    pub fn drain_events(&self) -> io::Result<()> {
        let Some(watch) = &self.watch else {
            return Ok(());
        };
        let mut seen: Vec<(i32, u32)> = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = match (&*watch).read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            let mut at = 0;
            while at + 16 <= n {
                let field = |i: usize| -> [u8; 4] { buf[at + i..at + i + 4].try_into().unwrap_or([0; 4]) };
                let wd = i32::from_ne_bytes(field(0));
                let mask = u32::from_ne_bytes(field(4));
                let len = u32::from_ne_bytes(field(12)) as usize;
                seen.push((wd, mask));
                at += 16 + len;
            }
        }
        if !seen.iter().any(|&(_, mask)| mask & SHAPE_EVENTS != 0) {
            return Ok(());
        }
        let mut f = self.lock();
        for &(wd, mask) in &seen {
            if mask & libc::IN_IGNORED != 0 || mask & libc::IN_DELETE_SELF != 0 {
                // The kernel dropped that watch with its directory: forget it so the scan sets it up again.
                if f.slice_wd == Some(wd) {
                    f.slice_wd = None;
                }
                if f.parent_wd == Some(wd) {
                    f.parent_wd = None;
                }
                f.scopes.retain(|_, own| *own != wd);
            }
        }
        if f.slice_wd.is_none()
            && let Some(watch) = &self.watch
        {
            let fd = watch.as_raw_fd();
            for (_, wd) in std::mem::take(&mut f.scopes) {
                remove_watch(fd, wd);
            }
        }
        self.reconcile(&mut f);
        Ok(())
    }

    /// Whether anything is alive: `job/` or any own scope is populated (a scope already gone counts as empty).
    pub fn populated(&self) -> io::Result<bool> {
        let Some(path) = &self.path else {
            return Ok(false);
        };
        // `job/` first, then the scopes as they are now (not as the last drained event left them): a command that moves from
        // `job/` into its scope is either still in `job/` when it is read, or its scope was made before the move and the
        // scan after sees it (critic 3 C5).
        if read_populated(path)? {
            return Ok(true);
        }
        self.reconcile(&mut self.lock());
        for dir in self.scope_dirs() {
            match read_populated(&dir) {
                Ok(true) => return Ok(true),
                Ok(false) => (),
                Err(e) if gone(&e) => (),
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    }

    /// The pids of `job/` and of every own scope (a scope that vanishes while read is skipped).
    pub fn procs(&self) -> io::Result<Vec<u32>> {
        let Some(path) = &self.path else {
            return Ok(Vec::new());
        };
        // `job/` first, then the scopes as they are now: a command moving into its scope is seen in one or the other.
        let mut all = read_procs(path)?;
        self.reconcile(&mut self.lock());
        for dir in self.scope_dirs() {
            match read_procs(&dir) {
                Ok(pids) => all.extend(pids),
                Err(e) if gone(&e) => (),
                Err(e) => return Err(e),
            }
        }
        Ok(all)
    }

    /// Every cgroup directory of the job: `job/` first, then the own scopes.
    fn all_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self.path.iter().cloned().collect();
        dirs.extend(self.scope_dirs());
        dirs
    }

    /// SIGTERM to every process of the job. First every frozen cgroup is thawed (a frozen process never sees the
    /// signal). Each process is addressed through a pidfd opened now, so a signal never reaches another process that
    /// later got the same number; a process already gone is skipped. The session process is not in the job
    /// (`job/cgroup.procs` holds only the program's side), so it never signals itself.
    pub fn term_all(&self) -> io::Result<()> {
        for dir in self.all_dirs() {
            let _ = fs::write(dir.join("cgroup.freeze"), "0");
        }
        for pid in self.procs()? {
            let Ok(pid) = i32::try_from(pid) else { continue };
            let Some(pid) = rustix::process::Pid::from_raw(pid) else { continue };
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

    // Explicit end of every process in the delegated job and in the own scopes (a scope already gone is fine).
    pub fn kill_all(&self) -> io::Result<()> {
        let mut first = None;
        for dir in self.all_dirs() {
            if let Err(e) = fs::write(dir.join("cgroup.kill"), "1")
                && !gone(&e)
                && first.is_none()
            {
                first = Some(e);
            }
        }
        first.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustam_testdir::TestDir;

    const REAL: &str = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-rustam.slice/rustam-s-abc.service/main\n";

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

    #[test]
    fn a_session_in_the_root_of_its_unit_moves_to_main() {
        // systemd before 254: the process is in the unit's cgroup itself.
        assert!(must_enter_main("0::/user.slice/user@1000.service/app.slice/rustam-s-abc.service\n"));
        // systemd 254 and later made `main/` (`DelegateSubgroup=main`): nothing to do.
        assert!(!must_enter_main(REAL));
        assert!(!must_enter_main("0::/user.slice/u.service/main\n"));
        assert!(!must_enter_main("0::/user.slice/u.service/job\n"));
        assert!(!must_enter_main("1:name=x:/a.service\n"));
        // The directory it works in is the unit's, in both cases.
        assert_eq!(unit_path("0::/user.slice/u.service\n").unwrap(), unit_path("0::/user.slice/u.service/main\n").unwrap());
    }

    #[test]
    fn entering_main_makes_it_once() {
        let tmp = TestDir::new("cgroup", "enter-main");
        let unit = tmp.root().to_path_buf();
        enter_main(&unit).unwrap();
        assert_eq!(fs::read_to_string(unit.join("main/cgroup.procs")).unwrap(), std::process::id().to_string());
        enter_main(&unit).unwrap();
    }

    #[test]
    fn slice_dir_cases() {
        assert_eq!(
            slice_dir(REAL, "app-rustam-work.slice").unwrap(),
            PathBuf::from(
                "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/app-rustam.slice/app-rustam-work.slice"
            )
        );
        assert_eq!(
            slice_dir(REAL, "a-b-c.slice").unwrap(),
            PathBuf::from("/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/a.slice/a-b.slice/a-b-c.slice")
        );
        assert_eq!(
            slice_dir(REAL, names::WORK_SLICE).unwrap(),
            PathBuf::from("/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/rustamwork.slice")
        );
        // A whole Codex or shell session lives in the work slice itself.
        assert_eq!(
            slice_dir("0::/user.slice/user-1000.slice/user@1000.service/rustamwork.slice/rustam-s-abc.service/main\n", names::WORK_SLICE).unwrap(),
            PathBuf::from("/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/rustamwork.slice")
        );
        assert_eq!(
            slice_dir(REAL, "work.slice").unwrap(),
            PathBuf::from("/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/work.slice")
        );
        assert!(slice_dir("0::/system.slice/rustam-s-abc.service/main\n", "app-rustam-work.slice").is_none());
        assert!(slice_dir("0::/user.slice/user@x.service/a\n", "a.slice").is_none());
        assert!(slice_dir(REAL, "app-rustam-work.service").is_none());
        assert!(slice_dir(REAL, "a--b.slice").is_none());
        assert!(slice_dir("1:name=x:/a\n", "a.slice").is_none());
    }

    #[test]
    fn own_scope_cases() {
        assert!(own_scope("rustam-w-abc-1234.scope", "abc"));
        assert!(!own_scope("rustam-w-abc-1234.scope", "ab"));
        assert!(!own_scope("rustam-w-ab-1.scope", "a"));
        assert!(!own_scope("rustam-w-abc-.scope", "abc"));
        assert!(!own_scope("rustam-w-abc-12x.scope", "abc"));
        assert!(!own_scope("rustam-w-abc-1.service", "abc"));
        assert!(!own_scope("rustam-s-abc-1.scope", "abc"));
        assert!(!own_scope("rustam-w--1.scope", ""));
    }

    fn put(dir: &Path, populated: u8, procs: &[u32]) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("cgroup.events"), format!("populated {populated}\nfrozen 0\n")).unwrap();
        let list: String = procs.iter().map(|p| format!("{p}\n")).collect();
        fs::write(dir.join("cgroup.procs"), list).unwrap();
    }

    fn poll_readable(file: &File) -> bool {
        let mut p = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: p is one valid pollfd.
        unsafe { libc::poll(&mut p, 1, 2000) > 0 && p.revents & libc::POLLIN != 0 }
    }

    #[test]
    fn union_of_job_and_own_scopes() {
        let tmp = TestDir::new("cgroup", "union");
        let job = tmp.root().join("job");
        let slice = tmp.root().join("work.slice");
        put(&job, 0, &[4294967294]);
        put(&slice.join("rustam-w-abc-1.scope"), 0, &[4294967293]);
        put(&slice.join("rustam-w-abc-2.scope"), 1, &[4294967292, 4294967291]);
        put(&slice.join("rustam-w-zzzz-1.scope"), 1, &[4294967290]);
        let j = Job::with_paths(job, Some(slice.clone()), "abc".into()).unwrap();
        assert!(j.populated().unwrap());
        let mut procs = j.procs().unwrap();
        procs.sort_unstable();
        assert_eq!(procs, vec![4294967291, 4294967292, 4294967293, 4294967294]);
        // A scope whose files are gone counts as empty and is skipped.
        fs::remove_file(slice.join("rustam-w-abc-2.scope/cgroup.events")).unwrap();
        fs::remove_file(slice.join("rustam-w-abc-2.scope/cgroup.procs")).unwrap();
        assert!(!j.populated().unwrap());
        assert_eq!(j.procs().unwrap().len(), 2);
        // The foreign scope alone never counts.
        let k = Job::with_paths(tmp.root().join("job"), Some(slice), "other".into()).unwrap();
        assert!(!k.populated().unwrap());
    }

    #[test]
    fn follows_a_scope_through_the_slice_appearing() {
        let tmp = TestDir::new("cgroup", "events");
        let job = tmp.root().join("job");
        let parent = tmp.root().join("app.slice");
        let slice = parent.join("work.slice");
        fs::create_dir_all(&parent).unwrap();
        put(&job, 0, &[]);
        let j = Job::with_paths(job, Some(slice.clone()), "abc".into()).unwrap();
        assert!(!j.populated().unwrap());
        assert!(j.lock().scopes.is_empty());
        // The slice appears: its parent's watch fires.
        fs::create_dir(&slice).unwrap();
        assert!(poll_readable(j.watch().unwrap()));
        j.drain_events().unwrap();
        assert!(j.lock().parent_wd.is_none());
        assert!(j.lock().slice_wd.is_some());
        // A scope of the session appears with its files (a foreign one beside it).
        let scope = slice.join("rustam-w-abc-7.scope");
        put(&slice.join("rustam-w-other-7.scope"), 1, &[]);
        put(&scope, 1, &[]);
        assert!(poll_readable(j.watch().unwrap()));
        j.drain_events().unwrap();
        assert_eq!(j.lock().scopes.len(), 1);
        assert!(j.populated().unwrap());
        // Its `cgroup.events` changing wakes the descriptor.
        fs::write(scope.join("cgroup.events"), "populated 0\n").unwrap();
        assert!(poll_readable(j.watch().unwrap()));
        j.drain_events().unwrap();
        assert!(!j.populated().unwrap());
        // The scope goes away: forgotten.
        fs::remove_dir_all(&scope).unwrap();
        assert!(poll_readable(j.watch().unwrap()));
        j.drain_events().unwrap();
        assert!(j.lock().scopes.is_empty());
        // The whole slice goes away and comes back: the parent watch is used again, then the slice.
        fs::remove_dir_all(&slice).unwrap();
        assert!(poll_readable(j.watch().unwrap()));
        j.drain_events().unwrap();
        assert!(j.lock().slice_wd.is_none());
        assert!(j.lock().parent_wd.is_some());
        put(&slice.join("rustam-w-abc-9.scope"), 1, &[]);
        assert!(poll_readable(j.watch().unwrap()));
        j.drain_events().unwrap();
        assert_eq!(j.lock().scopes.len(), 1);
        assert!(j.populated().unwrap());
    }

    #[test]
    fn scope_made_before_the_watch_is_seen() {
        let tmp = TestDir::new("cgroup", "before");
        let job = tmp.root().join("job");
        let slice = tmp.root().join("work.slice");
        put(&job, 0, &[]);
        put(&slice.join("rustam-w-abc-5.scope"), 1, &[]);
        let j = Job::with_paths(job, Some(slice), "abc".into()).unwrap();
        assert_eq!(j.lock().scopes.len(), 1);
        assert!(j.populated().unwrap());
    }

    #[test]
    fn unfollowable_slice_leaves_only_the_job() {
        let tmp = TestDir::new("cgroup", "nodir");
        let job = tmp.root().join("job");
        put(&job, 1, &[]);
        let j = Job::with_paths(job, Some(tmp.root().join("missing/parent/work.slice")), "abc".into()).unwrap();
        assert!(j.populated().unwrap());
        assert!(j.lock().scopes.is_empty());
    }

    #[test]
    fn term_all_thaws_and_kill_all_reaches_scopes() {
        let tmp = TestDir::new("cgroup", "thaw");
        let job = tmp.root().join("job");
        let slice = tmp.root().join("work.slice");
        // Pids that point at no live process (they do not even fit a pid_t), so nothing real is signalled.
        put(&job, 0, &[4294967294]);
        put(&slice.join("rustam-w-abc-1.scope"), 1, &[4294967293]);
        fs::write(job.join("cgroup.freeze"), "1").unwrap();
        fs::write(slice.join("rustam-w-abc-1.scope/cgroup.freeze"), "1").unwrap();
        let j = Job::with_paths(job.clone(), Some(slice.clone()), "abc".into()).unwrap();
        j.term_all().unwrap();
        assert_eq!(fs::read_to_string(job.join("cgroup.freeze")).unwrap(), "0");
        assert_eq!(fs::read_to_string(slice.join("rustam-w-abc-1.scope/cgroup.freeze")).unwrap(), "0");
        j.kill_all().unwrap();
        assert_eq!(fs::read_to_string(job.join("cgroup.kill")).unwrap(), "1");
        assert_eq!(fs::read_to_string(slice.join("rustam-w-abc-1.scope/cgroup.kill")).unwrap(), "1");
    }
}
