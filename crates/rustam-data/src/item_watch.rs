//! The inotify watch shared by the stores that keep one folder per session under a root: it watches the root for
//! session folders and each session folder for its item files, and says which session changed. Which file names are
//! items is the store's word (`is_item`); every other file (temp dotfiles, drafts, marks) is not a change.
use std::{collections::HashMap, ffi::CString, io, os::{fd::{FromRawFd, OwnedFd}, unix::ffi::OsStrExt}, path::{Path, PathBuf}};

use calloop::{generic::Generic, Interest, LoopHandle, Mode, PostAction, RegistrationToken};

use crate::files::{sessions, valid_session};

/// What changed under the root: the items of one session, or anything (the event queue overflowed, the root went).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change { Session(String), All }

const ROOT_MASK: u32 = libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE | libc::IN_MOVED_FROM;
const SESSION_MASK: u32 = libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_DELETE | libc::IN_MOVED_FROM;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Watched { Root, Session(String) }

struct Watches { fd: i32, root: PathBuf, is_item: fn(&str) -> bool, by_wd: HashMap<i32, Watched> }

impl Watches {
    fn add(&mut self, path: &Path, watched: Watched, mask: u32) -> io::Result<()> {
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: `fd` is our inotify descriptor and the C string lives through this call.
        let wd = unsafe { libc::inotify_add_watch(self.fd, path.as_ptr(), mask | libc::IN_ONLYDIR) };
        if wd < 0 { return Err(io::Error::last_os_error()); }
        self.by_wd.insert(wd, watched);
        Ok(())
    }

    /// Every session folder there is now; watching one again keeps its watch.
    fn add_sessions(&mut self) {
        for session in sessions(&self.root) {
            let path = self.root.join(&session);
            let _ = self.add(&path, Watched::Session(session), SESSION_MASK);
        }
    }

    /// A session folder moved away keeps its watch in the kernel: it is let go so its events are not read as this name.
    fn forget(&mut self, session: &str) {
        let gone: Vec<i32> = self.by_wd.iter().filter(|(_, w)| matches!(w, Watched::Session(s) if s == session)).map(|(wd, _)| *wd).collect();
        for wd in gone {
            self.by_wd.remove(&wd);
            // SAFETY: `fd` is our inotify descriptor; `wd` is a watch of it.
            unsafe { libc::inotify_rm_watch(self.fd, wd); }
        }
    }

    fn event(&mut self, wd: i32, mask: u32, name: &str, changes: &mut Vec<Change>) {
        let mut push = |change: Change| if !changes.contains(&change) { changes.push(change) };
        if mask & libc::IN_Q_OVERFLOW != 0 {
            self.add_sessions();
            push(Change::All);
            return;
        }
        let Some(watched) = self.by_wd.get(&wd).cloned() else { return };
        if mask & libc::IN_IGNORED != 0 {
            self.by_wd.remove(&wd);
            if watched == Watched::Root { push(Change::All); }
            return;
        }
        match watched {
            Watched::Root => {
                if mask & libc::IN_ISDIR == 0 || !valid_session(name) { return; }
                if mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0 {
                    // Watched before it is announced: an item written in between is found when the session is read.
                    let path = self.root.join(name);
                    let _ = self.add(&path, Watched::Session(name.into()), SESSION_MASK);
                } else if mask & libc::IN_MOVED_FROM != 0 {
                    self.forget(name);
                }
                push(Change::Session(name.into()));
            }
            Watched::Session(session) => if (self.is_item)(name) { push(Change::Session(session)) },
        }
    }

    /// Every event waiting on the descriptor, as changes in their first order, each once.
    fn read(&mut self) -> Vec<Change> {
        const HEADER: usize = std::mem::size_of::<libc::inotify_event>();
        let mut changes = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            // SAFETY: the buffer is ours and `len` is its size.
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted { continue; }
            let Ok(n) = usize::try_from(n) else { break };
            if n == 0 { break; }
            let mut at = 0;
            while at + HEADER <= n {
                // SAFETY: the kernel wrote a whole event header at `at`; it is read without assuming alignment.
                let event: libc::inotify_event = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(at).cast()) };
                let start = at + HEADER;
                let end = start + event.len as usize;
                let Some(name) = buf.get(start..end) else { break };
                let name = name.split(|b| *b == 0).next().unwrap_or_default();
                self.event(event.wd, event.mask, std::str::from_utf8(name).unwrap_or(""), &mut changes);
                at = end;
            }
        }
        if changes.contains(&Change::All) { changes = vec![Change::All]; }
        changes
    }
}

/// The watch registered on a calloop loop; dropping it removes it from the loop.
pub(crate) struct FolderWatch<'l, D> {
    handle: LoopHandle<'l, D>,
    token: RegistrationToken,
}

impl<'l, D: 'l> FolderWatch<'l, D> {
    /// `root` must exist; it is not created here.
    pub(crate) fn new(handle: &LoopHandle<'l, D>, root: &Path, is_item: fn(&str) -> bool, mut on_change: impl FnMut(Change) + 'l) -> io::Result<Self> {
        // SAFETY: returns a new owned file descriptor or -1.
        let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw < 0 { return Err(io::Error::last_os_error()); }
        // SAFETY: `raw` is a new descriptor nobody else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut watches = Watches { fd: raw, root: root.to_path_buf(), is_item, by_wd: HashMap::new() };
        watches.add(root, Watched::Root, ROOT_MASK)?;
        watches.add_sessions();
        let token = handle.insert_source(Generic::new(fd, Interest::READ, Mode::Level), move |_, _, _| {
            for change in watches.read() { on_change(change); }
            Ok(PostAction::Continue)
        }).map_err(|e| io::Error::other(e.error.to_string()))?;
        Ok(Self { handle: handle.clone(), token })
    }
}

impl<D> Drop for FolderWatch<'_, D> {
    fn drop(&mut self) { self.handle.remove(self.token); }
}
