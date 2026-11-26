//! The trust of a folder for Claude Code (its own setting in `~/.claude.json`), written before each Claude start.
//! The write reads and rewrites that file, so it is made off the window's loop and its answer comes back to the loop;
//! the start waits for it (`launch.rs`: `Link::trusting`, `Ui::take_trusts`), as Claude Code reads the file when it
//! starts. One path: every answer lands in the inbox and is taken by its number; `work` is the one thing a test replaces.
use std::{cell::RefCell, collections::VecDeque, io, path::{Path, PathBuf}, rc::Rc, sync::Arc};
use calloop::{channel, LoopHandle};

/// What is done with a folder: `rustam_data::store::trust::ensure_trusted` (a test gives its own).
pub type Work = Arc<dyn Fn(&Path) -> io::Result<bool> + Send + Sync>;
/// The answer of one trust: the number it was asked under, its folder, what the write said, and the folder of the
/// input-redo plugin when it is there (checked and written by the same worker: `launch::plugin_hook`).
pub struct Answer { pub number: u64, pub dir: PathBuf, pub result: io::Result<bool>, pub plugin: Option<PathBuf> }
/// The owner of the trust writes on their way: the channel their answers come back by, and those not taken yet.
/// The same worker answers the input-redo plugin's own check (`ask_plugin`: the node of a Claude tab shown before any
/// start), on a channel of its own; `plugin_asked`: a check is on its way (it is asked once until it answers).
pub struct Trusts { inbox: Rc<RefCell<VecDeque<Answer>>>, tx: Option<channel::Sender<Answer>>, pub work: Work,
    plugin_inbox: Rc<RefCell<VecDeque<Option<PathBuf>>>>, plugin_tx: Option<channel::Sender<Option<PathBuf>>>, plugin_asked: bool }
impl Default for Trusts {
    fn default() -> Self { Self { inbox: Rc::default(), tx: None, work: Arc::new(|_| Err(io::Error::other("the window has no folders for the trust"))),
        plugin_inbox: Rc::default(), plugin_tx: None, plugin_asked: false } }
}
/// The window's work: the trust is written in the `claude_json` of its folders.
#[cfg(not(test))]
pub fn work_for(places: Arc<rustam_data::load::Places>) -> Work { Arc::new(move |path| rustam_data::store::trust::ensure_trusted(&places.claude_json, path)) }
/// Tests never write the owner's `~/.claude.json`: a test that starts Claude gives its own `work`.
#[cfg(test)]
pub fn work_for(_: Arc<rustam_data::load::Places>) -> Work { Arc::new(|_| Err(io::Error::other("this test gives no trust work"))) }
impl Trusts {
    /// Join the window's loop: an answer lands in the inbox and wakes the loop.
    pub fn attach<D: 'static>(&mut self, handle: &LoopHandle<'static, D>) {
        let (tx, rx) = channel::channel();
        let inbox = self.inbox.clone();
        match handle.insert_source(rx, move |event, _, _| { if let channel::Event::Msg(answer) = event { inbox.borrow_mut().push_back(answer); } }) {
            Ok(_) => self.tx = Some(tx),
            Err(error) => eprintln!("rustam: trust channel: {error}"),
        }
        let (tx, rx) = channel::channel();
        let inbox = self.plugin_inbox.clone();
        match handle.insert_source(rx, move |event, _, _| { if let channel::Event::Msg(answer) = event { inbox.borrow_mut().push_back(answer); } }) {
            Ok(_) => self.plugin_tx = Some(tx),
            Err(error) => eprintln!("rustam: plugin channel: {error}"),
        }
    }
    /// Check (and, for a window that may write, write) the input-redo plugin's files on a worker; the answer comes as
    /// `take_plugin`. Asked once until it answers. Before the window joins its loop (tests) it is checked now and its
    /// answer waits in the inbox all the same.
    pub fn ask_plugin(&mut self, plugin: super::launch::PluginFn) {
        if self.plugin_asked { return; }
        self.plugin_asked = true;
        let check = move || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| plugin())).unwrap_or(None);
        match self.plugin_tx.clone() {
            Some(tx) => { std::thread::spawn(move || { let _ = tx.send(check()); }); }
            None => self.plugin_inbox.borrow_mut().push_back(check()),
        }
    }
    /// The answer of the plugin's check that came: its folder when it is there.
    pub fn take_plugin(&mut self) -> Option<Option<PathBuf>> {
        let answer = self.plugin_inbox.borrow_mut().pop_front()?;
        self.plugin_asked = false;
        Some(answer)
    }
    /// Write the trust of `dir`; its answer comes as `take`. With the loop the write is on a worker thread; before the
    /// window joins its loop (tests) it is written now and its answer waits in the inbox all the same, for the loop's
    /// pass (`take_trusts`) to take.
    /// `plugin`: the input-redo plugin's check and write, made by the same worker after the trust.
    pub fn ask(&self, number: u64, dir: &Path, plugin: super::launch::PluginFn) {
        let (work, dir) = (self.work.clone(), dir.to_path_buf());
        let write = move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&dir)))
                .unwrap_or_else(|_| Err(io::Error::other("the worker thread panicked")));
            let plugin = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| plugin())).unwrap_or(None);
            Answer { number, dir, result, plugin }
        };
        match self.tx.clone() {
            Some(tx) => { std::thread::spawn(move || { let _ = tx.send(write()); }); }
            None => self.inbox.borrow_mut().push_back(write()),
        }
    }
    /// The next answer that came, in order.
    pub fn take(&self) -> Option<Answer> { self.inbox.borrow_mut().pop_front() }
    /// An answer as the loop would hand it in (a test's late or stray answer).
    #[cfg(test)]
    pub fn hand_in(&self, answer: Answer) { self.inbox.borrow_mut().push_back(answer); }
}
