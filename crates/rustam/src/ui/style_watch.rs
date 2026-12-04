//! The watch over the styles folder: what the window hears when a style appears, goes or is edited.
//!
//! Who owns what:
//! - the kernel's inotify descriptor, its watches and the queue of what they said belong to `Inner` here; the window
//!   (`style_owner.rs`) only drains the queue (`StyleWatch::take`) in its pass and tells the watch which style is in
//!   force (`set_wanted`), so the watch over that style's folder follows the choice and is not a second copy of it;
//! - the folders are watched, never single files: an editor saves by writing a new file and renaming it over the old
//!   one, and a watch on the old file would go with it;
//! - nothing is created: a folder `styles/` that is not there yet is waited for in the settings folder (its creation is
//!   an event), and a settings folder that is not there is not waited for (the watch is made again, `ensure`, when
//!   the window writes a setting);
//! - no timers and no polling: the descriptor is a source of the window's loop and wakes it only when a file changed.
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};

/// What the folders said: the list of styles may differ now, or the style in force must be read again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change { List, Reload }

const FOLDER_MASK: u32 = libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE | libc::IN_MOVED_FROM;
const FILE_MASK: u32 = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_CREATE;

#[derive(Clone, Debug, Eq, PartialEq)]
enum Watched { Config, Styles, Style(String), Pictures(String) }

struct Inner {
    fd: i32,
    config: PathBuf,
    wanted: String,
    by_wd: HashMap<i32, Watched>,
    queue: Vec<Change>,
}

impl Inner {
    fn add(&mut self, path: &Path, watched: Watched, mask: u32) {
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else { return };
        // SAFETY: `fd` is our inotify descriptor and the C string lives through this call.
        let wd = unsafe { libc::inotify_add_watch(self.fd, path.as_ptr(), mask | libc::IN_ONLYDIR) };
        if wd >= 0 { self.by_wd.insert(wd, watched); }
    }
    fn remove(&mut self, wd: i32) {
        self.by_wd.remove(&wd);
        // SAFETY: `fd` is our inotify descriptor; `wd` is a watch of it (or already gone, which the kernel answers with an error).
        unsafe { libc::inotify_rm_watch(self.fd, wd); }
    }
    fn push(&mut self, change: Change) { if !self.queue.contains(&change) { self.queue.push(change); } }
    fn styles_dir(&self) -> PathBuf { self.config.join("styles") }
    /// Every watch there should be now, made again (the kernel keeps one watch per folder: asking twice changes nothing);
    /// the watch over the pictures of a style that is not in force any more is let go.
    fn ensure(&mut self) {
        let config = self.config.clone();
        self.add(&config, Watched::Config, FOLDER_MASK);
        let styles = self.styles_dir();
        if !styles.is_dir() { return; }
        self.add(&styles, Watched::Styles, FOLDER_MASK);
        if let Ok(entries) = std::fs::read_dir(&styles) {
            for entry in entries.flatten() {
                let id = entry.file_name().to_string_lossy().into_owned();
                if entry.path().is_dir() { self.add(&entry.path(), Watched::Style(id), FILE_MASK); }
            }
        }
        let stale: Vec<i32> = self.by_wd.iter().filter(|(_, w)| matches!(w, Watched::Pictures(id) if *id != self.wanted)).map(|(wd, _)| *wd).collect();
        for wd in stale { self.remove(wd); }
        if !self.wanted.is_empty() {
            let pictures = styles.join(&self.wanted).join("pictures");
            if pictures.is_dir() { let id = self.wanted.clone(); self.add(&pictures, Watched::Pictures(id), FILE_MASK); }
        }
    }
    fn event(&mut self, wd: i32, mask: u32, name: &str) {
        if mask & libc::IN_Q_OVERFLOW != 0 {
            self.ensure();
            self.push(Change::List);
            self.push(Change::Reload);
            return;
        }
        let Some(watched) = self.by_wd.get(&wd).cloned() else { return };
        if mask & libc::IN_IGNORED != 0 { self.by_wd.remove(&wd); return; }
        let is_dir = mask & libc::IN_ISDIR != 0;
        match watched {
            Watched::Config => {
                if name != "styles" { return; }
                self.ensure();
                self.push(Change::List);
                self.push(Change::Reload);
            }
            Watched::Styles => {
                if !is_dir { return; }
                self.ensure();
                self.push(Change::List);
                if name == self.wanted { self.push(Change::Reload); }
            }
            Watched::Style(id) => {
                if is_dir && name == "pictures" {
                    self.ensure();
                    if id == self.wanted { self.push(Change::Reload); }
                } else if name == "style.toml" {
                    self.push(Change::List);
                    if id == self.wanted { self.push(Change::Reload); }
                }
            }
            Watched::Pictures(id) => if id == self.wanted && !name.starts_with('.') { self.push(Change::Reload); },
        }
    }
    fn read(&mut self) {
        const HEADER: usize = std::mem::size_of::<libc::inotify_event>();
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
                self.event(event.wd, event.mask, std::str::from_utf8(name).unwrap_or(""));
                at = end;
            }
        }
    }
}

/// The watch registered on the window's loop; dropping it takes it off the loop.
pub struct StyleWatch<'l, D> {
    handle: LoopHandle<'l, D>,
    token: RegistrationToken,
    inner: Rc<RefCell<Inner>>,
}

impl<'l, D: 'l> StyleWatch<'l, D> {
    /// Watch the styles folder of `config` (the settings folder; `styles/` in it may not exist) with `wanted` the style in force.
    pub fn new(handle: &LoopHandle<'l, D>, config: &Path, wanted: &str) -> io::Result<Self> {
        // SAFETY: returns a new owned file descriptor or -1.
        let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw < 0 { return Err(io::Error::last_os_error()); }
        // SAFETY: `raw` is a new descriptor nobody else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let inner = Rc::new(RefCell::new(Inner { fd: raw, config: config.to_path_buf(), wanted: wanted.to_owned(), by_wd: HashMap::new(), queue: Vec::new() }));
        inner.borrow_mut().ensure();
        let reading = inner.clone();
        let token = handle.insert_source(Generic::new(fd, Interest::READ, Mode::Level), move |_, _, _| {
            reading.borrow_mut().read();
            Ok(PostAction::Continue)
        }).map_err(|e| io::Error::other(e.error.to_string()))?;
        Ok(Self { handle: handle.clone(), token, inner })
    }
    /// The style in force is `id` now: its folder and its pictures are the ones watched for a reload.
    pub fn set_wanted(&self, id: &str) {
        let mut inner = self.inner.borrow_mut();
        inner.wanted = id.to_owned();
        inner.ensure();
    }
    /// The watches made again (the settings folder or `styles/` may have come into being since).
    pub fn ensure(&self) { self.inner.borrow_mut().ensure(); }
    /// A test reads what the kernel has queued now, as the loop's pass would (the loop of a test is never run).
    #[cfg(test)]
    pub fn pump(&self) { self.inner.borrow_mut().read(); }
    /// What was heard since the last call, each kind once, in the order it came.
    pub fn take(&self) -> Vec<Change> { std::mem::take(&mut self.inner.borrow_mut().queue) }
}

impl<D> Drop for StyleWatch<'_, D> {
    fn drop(&mut self) { self.handle.remove(self.token); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use calloop::EventLoop;
    use crate::ui::test_dir::TestDir;
    use std::time::Duration;

    fn pass(event_loop: &mut EventLoop<'_, ()>) { event_loop.dispatch(Some(Duration::from_millis(50)), &mut ()).unwrap(); }

    #[test]
    fn the_style_in_force_is_reloaded_by_its_file_its_pictures_and_a_rename_over_it() {
        let dir = TestDir::new("style-watch", "reload");
        let config = dir.path().to_path_buf();
        let style = config.join("styles/mine");
        std::fs::create_dir_all(style.join("pictures")).unwrap();
        std::fs::write(style.join("style.toml"), "name = \"Mine\"\n").unwrap();
        let mut event_loop = EventLoop::<()>::try_new().unwrap();
        let watch = StyleWatch::new(&event_loop.handle(), &config, "mine").unwrap();
        assert!(watch.take().is_empty());
        // an editor saves by writing a new file and renaming it over the old one
        std::fs::write(style.join(".style.toml.swp"), "x").unwrap();
        std::fs::write(style.join("new.tmp"), "name = \"Two\"\n").unwrap();
        std::fs::rename(style.join("new.tmp"), style.join("style.toml")).unwrap();
        pass(&mut event_loop);
        assert_eq!(watch.take(), vec![Change::List, Change::Reload]);
        std::fs::write(style.join("pictures/tray.png"), "x").unwrap();
        pass(&mut event_loop);
        assert_eq!(watch.take(), vec![Change::Reload], "a picture of the style in force");
        // another style's file lists, and does not reload the one in force
        let other = config.join("styles/other");
        std::fs::create_dir_all(&other).unwrap();
        pass(&mut event_loop);
        assert_eq!(watch.take(), vec![Change::List]);
        std::fs::write(other.join("style.toml"), "name = \"Other\"\n").unwrap();
        pass(&mut event_loop);
        assert_eq!(watch.take(), vec![Change::List]);
    }

    #[test]
    fn a_styles_folder_that_is_not_there_is_waited_for_and_never_made() {
        let dir = TestDir::new("style-watch", "wait");
        let config = dir.path().to_path_buf();
        let mut event_loop = EventLoop::<()>::try_new().unwrap();
        let watch = StyleWatch::new(&event_loop.handle(), &config, "mine").unwrap();
        pass(&mut event_loop);
        assert!(watch.take().is_empty());
        assert!(!config.join("styles").exists(), "the watch creates nothing");
        std::fs::create_dir_all(config.join("styles/mine")).unwrap();
        std::fs::write(config.join("styles/mine/style.toml"), "").unwrap();
        pass(&mut event_loop);
        assert_eq!(watch.take(), vec![Change::List, Change::Reload], "the folder came: the list and the style in force");
        std::fs::write(config.join("styles/mine/style.toml"), "name = \"M\"\n").unwrap();
        pass(&mut event_loop);
        assert_eq!(watch.take(), vec![Change::List, Change::Reload], "and its file is watched from then on");
    }

    #[test]
    fn the_watch_over_the_pictures_follows_the_style_in_force() {
        let dir = TestDir::new("style-watch", "follow");
        let config = dir.path().to_path_buf();
        for id in ["a", "b"] {
            std::fs::create_dir_all(config.join("styles").join(id).join("pictures")).unwrap();
            std::fs::write(config.join("styles").join(id).join("style.toml"), "").unwrap();
        }
        let mut event_loop = EventLoop::<()>::try_new().unwrap();
        let watch = StyleWatch::new(&event_loop.handle(), &config, "a").unwrap();
        watch.set_wanted("b");
        std::fs::write(config.join("styles/a/pictures/tray.png"), "x").unwrap();
        pass(&mut event_loop);
        assert!(watch.take().is_empty(), "a picture of the style that is not in force says nothing");
        std::fs::write(config.join("styles/b/pictures/tray.png"), "x").unwrap();
        pass(&mut event_loop);
        assert_eq!(watch.take(), vec![Change::Reload]);
    }
}
