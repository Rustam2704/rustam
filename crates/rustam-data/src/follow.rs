//! The follow of one transcript while the window shows its conversation (the chat panel): one thread reads the file once,
//! then waits on an inotify watch of it and reads what each change added (`transcript::Tail`). An event, never a look
//! on a timer: while the file does not change the thread sleeps in `read` and the window is not woken.
//!
//! The owner of the follow is its `Follow`: dropping it takes the watch away, the kernel says so to the waiting thread
//! (`IN_IGNORED`) and the thread ends. The thread ends too when the file goes or when its news has nobody to go to.
use std::{ffi::CString, io, os::{fd::{AsRawFd, FromRawFd, OwnedFd}, unix::ffi::OsStrExt}, path::PathBuf, sync::Arc, thread::JoinHandle};

use crate::store::transcript::{Block, More, Tail, Transcript};

/// What the thread read.
#[derive(Debug)]
pub enum News {
    /// The newest records of a long file (`transcript::read_end`), sent before its whole read: the panel shows them while
    /// the rest is read. The `Read` that follows replaces them.
    Preview(Transcript),
    /// The file read from its start (the first read, or the file written anew).
    Read(Transcript),
    /// The blocks the file grew by.
    Added(Vec<Block>),
    /// The file could not be read; the follow ends.
    Failed(String),
}

/// A file longer than this is previewed by its last this many bytes (`News::Preview`): a few dozen messages.
const PREVIEW: u64 = 512 * 1024;

const MASK: u32 =libc::IN_MODIFY | libc::IN_CLOSE_WRITE | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;

/// A follow running; dropping it ends it.
pub struct Follow { fd: Arc<OwnedFd>, wd: i32, thread: Option<JoinHandle<()>> }

impl Follow {
    /// Follow `path`: `send` gets each news on the thread; it answers false when nobody takes news any more.
    pub fn start(path: PathBuf, mut send: impl FnMut(News) -> bool + Send + 'static) -> io::Result<Self> {
        // SAFETY: returns a new owned descriptor or -1. Blocking: the thread sleeps in its read.
        let raw = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if raw < 0 { return Err(io::Error::last_os_error()); }
        // SAFETY: `raw` is a new descriptor nobody else owns.
        let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(raw) });
        let name = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: the descriptor is ours and the C string lives through the call.
        let wd = unsafe { libc::inotify_add_watch(raw, name.as_ptr(), MASK) };
        if wd < 0 { return Err(io::Error::last_os_error()); }
        let held = fd.clone();
        // Watched before the first read: a record written in between is read by the change it makes.
        let thread = std::thread::Builder::new().name("rustam-follow".into()).spawn(move || {
            let mut tail = Tail::new(path, usize::MAX);
            let read = |tail: &mut Tail| -> Option<News> {
                match tail.more() {
                    Ok(More::Anew(t)) => Some(News::Read(t)),
                    Ok(More::Added(blocks)) => (!blocks.is_empty()).then_some(News::Added(blocks)),
                    Err(e) => Some(News::Failed(format!("{}: {e}", tail.path().display()))),
                }
            };
            // A long file: its end first, so the newest messages show at once (the whole read of a conversation of
            // thousands of records takes a while).
            if let Ok(Some(end)) = crate::store::transcript::read_end(tail.path(), PREVIEW) {
                if !send(News::Preview(end)) { return; }
            }
            let mut news = read(&mut tail);
            let mut buf = [0u8; 4096];
            loop {
                if let Some(n) = news.take() {
                    let failed = matches!(n, News::Failed(_));
                    if !send(n) || failed { return; }
                }
                // SAFETY: the buffer is ours; the descriptor lives as long as `held`.
                let n = unsafe { libc::read(held.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted { continue; }
                    return;
                }
                let (mut at, n, mut changed) = (0usize, n as usize, false);
                const HEADER: usize = std::mem::size_of::<libc::inotify_event>();
                while at + HEADER <= n {
                    // SAFETY: the kernel wrote a whole event header at `at`; read without assuming alignment.
                    let event: libc::inotify_event = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(at).cast()) };
                    // The watch was taken away (the follow dropped) or the file went: nothing more comes.
                    if event.mask & libc::IN_IGNORED != 0 { return; }
                    changed |= event.mask & (libc::IN_MODIFY | libc::IN_CLOSE_WRITE) != 0;
                    at += HEADER + event.len as usize;
                }
                if changed { news = read(&mut tail); }
            }
        })?;
        Ok(Self { fd, wd, thread: Some(thread) })
    }
    /// The follow ends and its thread is waited for (tests).
    pub fn finish(mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
    fn stop(&mut self) {
        // SAFETY: the descriptor lives while `self.fd` does; removing a watch the kernel already dropped is refused harmlessly.
        unsafe { libc::inotify_rm_watch(self.fd.as_raw_fd(), self.wd); }
    }
}

impl Drop for Follow {
    fn drop(&mut self) { self.stop(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::transcript::Role;
    use std::{io::Write, sync::mpsc, time::Duration};

    fn user(text: &str) -> String { format!("{}\n", serde_json::json!({"type": "user", "message": {"content": text}})) }
    fn answer(text: &str) -> String { format!("{}\n", serde_json::json!({"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": "hmm"}, {"type": "text", "text": text}]}})) }
    fn next(rx: &mpsc::Receiver<News>) -> News { rx.recv_timeout(Duration::from_secs(10)).expect("the follow told nothing") }
    fn texts(blocks: &[Block]) -> Vec<(Role, String)> { blocks.iter().map(|b| (b.role, b.text.clone())).collect() }

    /// The first read gives the file; each append gives only what it added, in order; a record cut in the middle waits
    /// for its end; a file written anew is read again from its start; the end of the follow ends the thread.
    #[test]
    fn the_follow_reads_the_file_then_what_each_change_adds() {
        let dir = crate::test_dir::TestDir::new("follow", "adds");
        let path = dir.join("c.jsonl");
        std::fs::write(&path, user("first")).unwrap();
        let (tx, rx) = mpsc::channel();
        let follow = Follow::start(path.clone(), move |n| tx.send(n).is_ok()).unwrap();
        let News::Read(t) = next(&rx) else { panic!("the first news is the read") };
        assert_eq!(texts(&t.blocks), [(Role::User, "first".to_owned())]);
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        let line = answer("second");
        let (head, rest) = line.split_at(20);
        file.write_all(head.as_bytes()).unwrap();
        file.flush().unwrap();
        file.write_all(rest.as_bytes()).unwrap();
        file.flush().unwrap();
        let mut got = Vec::new();
        while got.len() < 2 { match next(&rx) { News::Added(b) => got.extend(texts(&b)), other => panic!("{other:?}") } }
        assert_eq!(got, [(Role::Thinking, "hmm".to_owned()), (Role::Assistant, "second".to_owned())]);
        std::fs::write(&path, user("anew")).unwrap();
        // The emptied file may be read before the new text is in it: an empty read is a read from the start too.
        let read = loop { match next(&rx) { News::Read(t) if !t.blocks.is_empty() => break t, News::Read(_) => {} other => panic!("{other:?}") } };
        assert_eq!(texts(&read.blocks), [(Role::User, "anew".to_owned())]);
        follow.finish();
    }

    /// A long file: its newest records come first (from a whole line on), then the whole read.
    #[test]
    fn a_long_file_is_previewed_by_its_end_before_its_whole_read() {
        let dir = crate::test_dir::TestDir::new("follow", "preview");
        let path = dir.join("c.jsonl");
        let filler = "x".repeat(4000);
        let text: String = (0..300).map(|i| user(&format!("message {i} {filler}"))).collect();
        assert!(text.len() as u64 > PREVIEW);
        std::fs::write(&path, &text).unwrap();
        let (tx, rx) = mpsc::channel();
        let follow = Follow::start(path.clone(), move |n| tx.send(n).is_ok()).unwrap();
        let News::Preview(end) = next(&rx) else { panic!("a long file is previewed first") };
        assert!(!end.blocks.is_empty() && end.blocks.len() < 300);
        assert!(end.blocks.iter().all(|b| b.text.starts_with("message ")), "only whole records");
        assert!(end.blocks.last().unwrap().text.starts_with("message 299 "));
        let News::Read(whole) = next(&rx) else { panic!("then the whole read") };
        assert_eq!(whole.blocks.len(), 300);
        // A short file has no preview.
        assert!(crate::store::transcript::read_end(&path, text.len() as u64).unwrap().is_none());
        follow.finish();
    }

    #[test]
    fn a_missing_file_is_refused_at_the_start() {
        let dir = crate::test_dir::TestDir::new("follow", "missing");
        assert!(Follow::start(dir.join("none.jsonl"), |_| true).is_err());
    }
}
