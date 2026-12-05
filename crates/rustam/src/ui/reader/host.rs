//! The reader of the window (`Host`): the open reader, the readings and their channels, the stamps of the files, the reader
//! tabs kept by row.
use super::*;

/// The font zoom of the readers and their composers, a factor between `ZOOM_MIN` and `ZOOM_MAX`; 1.0 is the size they have at the start.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Zoom(f32);
impl Default for Zoom { fn default() -> Self { Self(1.0) } }
impl Zoom {
    /// One step bigger (`dir` above 0), smaller (below 0), or back to 1.0 (0).
    fn stepped(self, dir: i32) -> Self {
        match dir.signum() { 1 => Self((self.0 * ZOOM_STEP).min(ZOOM_MAX)), -1 => Self((self.0 / ZOOM_STEP).max(ZOOM_MIN)), _ => Self(1.0) }
    }
}

/// What the reading of a file saw of it: its size and time of change. A file is read again only when the stamp is another one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp { pub(super) modified: Option<SystemTime>, pub(super) len: u64 }
/// The stamp of the regular file at `path`; `None` when there is no such file.
fn stat(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some(Stamp { modified: meta.modified().ok(), len: meta.len() })
}

/// A reading that has been asked for and is not answered: the file, and what it looked like when the reading was asked.
/// `ask`: the number of the request; only the answer of the same number is taken (an older one for the row comes late).
struct Reading { ask: u64, path: PathBuf, stamp: Option<Stamp> }

/// A reader tab whose row is not shown (the old hub kept a reader's tab page, its composer with it, until the tab was closed):
/// its composer, what had the keyboard, the file it showed and what it kept of the text. The tab's closing (`Host::forget`) or
/// its row going from the model (`Host::retain`) takes it away.
struct Kept { compose: Composer, focus: Focus, shown: PathBuf, held: Option<Held> }

/// The readings asked of the reader's worker: one runs, the newest one asked meanwhile waits (an older waiting one is not
/// wanted any more: its row asked again or went).
#[derive(Default)]
struct Reads { running: bool, waiting: Option<(u64, PathBuf)> }
/// A job for the reader's worker thread.
type Job = Box<dyn FnOnce() + Send>;
/// A layout the worker made (`lines`; none when it has no font engine of its own) for what was asked.
pub(super) struct Laid { pub(super) ask: Ask, pub(super) lines: Option<text::Lines> }
/// The layout of `spec` at `width` and `scale` with the worker thread's own font engine, made with the window's interface font
/// `ui` at its first use (`dpr`: the scale the window's engine measures at); none when the engine cannot be made. Only at the
/// page's width: the tree does not ask a paragraph, which fills its room, its size with no width (`rustam_tree` `intrinsic`).
fn lay_off_loop(spec: &TextSpec, width: i32, scale: u32, (ui, dpr): (&str, u32)) -> Option<text::Lines> {
    thread_local! { static OWN: RefCell<Option<(String, Option<crate::fonts::Fonts>)>> = const { RefCell::new(None) }; }
    OWN.with_borrow_mut(|own| {
        if own.as_ref().is_none_or(|(name, _)| name != ui) { *own = Some((ui.to_owned(), crate::fonts::Fonts::new(Some(ui)).ok())); }
        let fonts = own.as_mut()?.1.as_mut()?;
        Some(text::layout(spec, Some(width), scale, |s, st| crate::app::measure_text(fonts, s, st, dpr)))
    })
}

pub(super) struct Reader {
    row: u64,
    pub(super) body: Body,
    /// The tab's memory of its keyboard: the part (text, search field, composer) that had it when the reader last gave it up.
    /// While the reader has the keyboard, `Ui::keys` says where (`Holder::Reader`); this is read only when it takes it again.
    last: Focus,
    pub(super) compose: Composer,
    /// The row's own file, and the file the body shows (or, while it loads, will show first): another file after "Previous transcript".
    origin: PathBuf,
    shown: PathBuf,
    /// What the reading of `shown` saw of the file.
    stamp: Option<Stamp>,
    /// The reading in flight. One at a time; the body stays as it is until it comes.
    reading: Option<Reading>,
    /// What the reader kept of the text while its row was not shown: it goes on the text when the reading comes.
    held: Option<Held>,
}

pub(super) enum Body { Loading, Failed(String), Ready(Box<Ready>) }

/// What "Refresh" (or a second choice of the row) came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refresh {
    /// A reading is on its way (or no conversation is open): nothing to do.
    Busy,
    /// The file is as it was when it was read.
    Unchanged,
    /// A reading was asked for.
    Asked,
}

/// What the header of the reader says of its row (made by `Ui::reader_head` from the model).
/// `running`: a tab of this window runs the conversation now (the message goes into that session's input box).
pub struct Head { pub(super) title: String, /// Claude Code's title of a conversation shown by a name: the first part of the line under the name.
    pub(super) claude_title: Option<String>, pub(super) cwd: String, pub(super) resumable: bool, pub(super) running: bool,
    /// «Reports» of the session that ran the conversation, while it has reports (`report.rs`): it stands in the bar.
    pub(in crate::ui) buttons: Vec<rustam_tree::Node> }

/// The reader of the window: at most one conversation open, the reader tabs not shown, and the way its reading comes to the loop.
#[derive(Default)]
pub struct Host {
    pub(super) open: Option<Reader>,
    /// The size, family and scale whose faces the window's text engine has loaded for the reader's styles (`load_faces`):
    /// loaded in the frame that opens a reader, while its file is read on the worker, not in the frame its paragraphs come in.
    /// The engine keeps a face it loaded for the window's life, so this is the window's, not one reader's.
    faces: Option<(u32, Option<Arc<str>>, u32)>,
    /// The way to the worker that resolves and opens a path the reader's Ctrl+Shift+O names (`term::open`), made at
    /// its first job.
    pub(in crate::ui) opener: Option<crate::term::open::Opener>,
    /// The jobs a test window would have given that worker.
    #[cfg(test)]
    pub(in crate::ui) open_jobs: Vec<crate::term::open::Job>,
    /// The reader tabs whose rows are not shown, by row.
    kept: HashMap<u64, Kept>,
    /// The number of the last reading asked for.
    asks: u64,
    reads: Reads,
    /// The reader's one worker thread (readings, pictures saved, thumbnails made), one job after another; it ends with the window.
    jobs: Option<std::sync::mpsc::Sender<Job>>,
    inbox: Rc<RefCell<VecDeque<Done>>>,
    tx: Option<channel::Sender<Done>>,
    /// The input method was asked to stand at the composer's caret (and has to be let go when the composer loses the keyboard).
    pub(super) ime_on: Cell<bool>,
    /// The font zoom, one for every reader of the window.
    zoom: Zoom,
    /// The size of the config's font (pt), as the last layout was told it (`Settings`, the one owner of it, gives it every layout).
    pub(super) pt: f64,
    /// The family of the config's font, as the last layout was told it (the same owner); the text of the conversation is in it.
    pub(super) family: Option<Arc<str>>,
    /// The composer's work done on workers (pictures saved, thumbnails made) for a row, as the readings come.
    work: Rc<RefCell<VecDeque<(u64, Work)>>>,
    work_tx: Option<channel::Sender<(u64, Work)>>,
    /// The layouts of long paragraphs made on the worker, as they come (`Ready::laid` takes them).
    pub(super) laid: Rc<RefCell<VecDeque<Laid>>>,
    laid_tx: Option<channel::Sender<Laid>>,
    /// What the work has to tell the owner (the old hub's toasts); `Ui::reader_wake` shows it.
    pub(super) errors: Vec<String>,
    /// The id of the next thumbnail, one count for the window.
    next_thumb: u64,
    /// Where pasted pictures are saved; `None`: `paste_dir()` (a test gives its own folder).
    pub(in crate::ui) paste_dir: Option<PathBuf>,
    /// The saving of the pictures pasted into a terminal of this window (in the paste folder, as the composer's); what it
    /// saved `Ui::reader_wake` gives to the session it was pasted into.
    terminal_pictures: TermPictures,
    /// The readings given to the worker, as (request number, file), and the file stamps as the test gives them (no file is looked at when it is set).
    #[cfg(test)]
    asked: Vec<(u64, PathBuf)>,
    #[cfg(test)]
    pub(super) fake_stat: Option<StatFn>,
}
#[cfg(test)]
pub(super) type StatFn = Box<dyn Fn(&Path) -> Option<Stamp>>;
impl Host {
    /// Join the window's loop: a finished reading lands in the inbox and wakes the loop.
    pub fn attach(&mut self, handle: &LoopHandle<'static, Win>) {
        let (tx, rx) = channel::channel();
        let inbox = self.inbox.clone();
        if let Err(error) = handle.insert_source(rx, move |event, _, _| { if let channel::Event::Msg(done) = event { inbox.borrow_mut().push_back(done); } }) {
            eprintln!("rustam: reader channel: {error}");
            return;
        }
        self.tx = Some(tx);
        let (tx, rx) = channel::channel();
        let work = self.work.clone();
        match handle.insert_source(rx, move |event, _, _| { if let channel::Event::Msg(done) = event { work.borrow_mut().push_back(done); } }) {
            Ok(_) => self.work_tx = Some(tx),
            Err(error) => eprintln!("rustam: reader work channel: {error}"),
        }
        let (tx, rx) = channel::channel();
        let laid = self.laid.clone();
        match handle.insert_source(rx, move |event, _, _| { if let channel::Event::Msg(done) = event { laid.borrow_mut().push_back(done); } }) {
            Ok(_) => self.laid_tx = Some(tx),
            Err(error) => eprintln!("rustam: reader layout channel: {error}"),
        }
        // The reader's one worker: the jobs one after another (a hundred pictures dropped at once are decoded one by one, not on
        // a hundred threads). A job that panics takes only itself; the thread ends when the window drops its end of the queue.
        let (jobs, queue) = std::sync::mpsc::channel::<Job>();
        // Named: the timing journal says which thread a slow measure was on (`app::measure_text`). A thread that cannot start
        // panics, as `thread::spawn` did.
        std::thread::Builder::new().name("rustam-reader".into()).spawn(move || { for job in queue { let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)); } }).expect("the reader's worker thread");
        // Old pasted pictures go when the window starts (the old hub's `prune_paste_cache`), as the worker's first job.
        let dir = self.paste_folder();
        let _ = jobs.send(Box::new(move || prune_pastes(&dir, SystemTime::now())));
        self.jobs = Some(jobs);
        self.terminal_pictures.attach(handle);
    }
    fn paste_folder(&self) -> PathBuf { self.paste_dir.clone().unwrap_or_else(paste_dir) }
    /// A job of the composer for `row`: on the reader's worker, the answer coming through the work channel. Without a loop (a
    /// test, a window not attached yet) it is done at once and waits in the inbox for `take`.
    fn run(&self, row: u64, job: impl FnOnce() -> Work + Send + 'static) {
        match (self.jobs.as_ref(), self.work_tx.clone()) {
            (Some(jobs), Some(tx)) => { let _ = jobs.send(Box::new(move || { let _ = tx.send((row, job())); })); }
            _ => self.work.borrow_mut().push_back((row, job())),
        }
    }
    /// The layouts the last layout of the reader asked for go to the worker, each answer coming through the layout channel
    /// (`setup`: the window engine's interface font and scale, `Cx::measure_setup`). Without a loop (a test, a window not
    /// attached yet) each is made at once and waits for `take`.
    fn lay(&self, asks: Vec<Ask>, setup: (String, u32)) {
        for ask in asks {
            let setup = setup.clone();
            let job = move || { let lines = lay_off_loop(&ask.spec, ask.width, ask.scale, (&setup.0, setup.1)); Laid { ask, lines } };
            match (self.jobs.as_ref(), self.laid_tx.clone()) {
                (Some(jobs), Some(tx)) => { let _ = jobs.send(Box::new(move || { let _ = tx.send(job()); })); }
                _ => self.laid.borrow_mut().push_back(job()),
            }
        }
    }
    /// The bench's worker without a loop: the reader's worker thread and the layout channel, whose end the bench reads.
    #[cfg(test)]
    pub(super) fn bench_worker(&mut self) -> channel::Channel<Laid> {
        let (jobs, queue) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new().name("rustam-reader".into()).spawn(move || { for job in queue { job(); } }).expect("the bench's worker thread");
        self.jobs = Some(jobs);
        let (tx, rx) = channel::channel();
        self.laid_tx = Some(tx);
        rx
    }
    /// The composer of `row`: the open reader's, or a kept tab's.
    fn composer_of<'a>(open: &'a mut Option<Reader>, kept: &'a mut HashMap<u64, Kept>, row: u64) -> Option<&'a mut Composer> {
        match open.as_mut().filter(|r| r.row == row) { Some(reader) => Some(&mut reader.compose), None => kept.get_mut(&row).map(|k| &mut k.compose) }
    }
    /// A job's answer: a saved picture is put at the caret of the row's composer (shown or kept), a made thumbnail shows, a
    /// failure is told.
    fn apply_work(&mut self, row: u64, work: Work) -> bool {
        let mut jobs = Vec::new();
        let changed = match work {
            Work::Saved(Err(why)) => { self.errors.push(why); true }
            Work::Saved(Ok((path, thumb))) => match Self::composer_of(&mut self.open, &mut self.kept, row) {
                Some(compose) => {
                    jobs = compose.insert_pieces(vec![Piece { text: mention(&path), thumb: thumb.map(Source::Made) }], &mut self.next_thumb);
                    true
                }
                None => false,
            },
            Work::Thumb(id, made) => {
                let Some(compose) = Self::composer_of(&mut self.open, &mut self.kept, row) else { return false };
                let Some(at) = compose.thumbs.iter().position(|t| t.id == id) else { return false };
                // No picture made (the file could not be decoded): the text stays and the anchor shows nothing.
                let Some(t) = made else { return false };
                compose.thumbs[at].size = Some(t.size);
                compose.pictures.insert(id, t.pixmap);
                true
            }
        };
        for (id, path) in jobs { self.run(row, move || Work::Thumb(id, file_thumb(&path))); }
        changed
    }
    /// The pixels of the open composer's thumbnails, for the painter.
    pub fn thumbs(&self) -> Option<&Thumbs> { self.open.as_ref().map(|r| &r.compose.pictures) }
    /// The selected text of the composer.
    pub(super) fn compose_selection(&self) -> Option<String> { let c = &self.open.as_ref()?.compose; c.editor.selected_text().map(|t| c.without_anchors(&t)) }
    /// The selected text of the conversation.
    pub(super) fn text_selection(&self) -> Option<String> { self.ready()?.selected_text() }
    /// The reader follows `want`: the same row keeps its reader (and reads nothing again); another row, or none, replaces it.
    /// The reader that goes is kept for its row (its composer, focus, file, switch, search, selection and place; its reading in
    /// flight is not wanted any more); a kept row that comes back gets all that back on its file read again. True when the open
    /// reader changed.
    pub fn sync(&mut self, want: Option<(u64, &Path)>) -> bool {
        if self.open.as_ref().map(|r| r.row) == want.map(|w| w.0) { return false; }
        if let Some(Reader { row, body, last: focus, compose, shown, held, .. }) = self.open.take() {
            let held = match body { Body::Ready(ready) => Some(ready.held()), Body::Loading => held, Body::Failed(_) => None };
            self.kept.insert(row, Kept { compose, focus, shown, held });
        }
        let Some((row, path)) = want else { return true };
        let (compose, focus, shown, held) = match self.kept.remove(&row) {
            Some(k) => (k.compose, k.focus, k.shown, k.held),
            None => (Composer::new(), Focus::Text, path.to_path_buf(), None),
        };
        self.open = Some(Reader { row, body: Body::Loading, last: focus, compose, origin: path.to_path_buf(), shown: shown.clone(), stamp: None, reading: None, held });
        self.request(shown);
        true
    }
    /// The reader tab of `row` was closed: what it kept goes.
    pub fn forget(&mut self, row: u64) { self.kept.remove(&row); }
    /// The rows of the model now (`alive`): a kept tab whose row went from the model goes with it.
    pub fn retain(&mut self, alive: impl Fn(u64) -> bool) { self.kept.retain(|row, _| alive(*row)); }
    /// The stamp of a file: looked at on disk (the test gives its own).
    fn stamp_of(&self, path: &Path) -> Option<Stamp> {
        #[cfg(test)]
        if let Some(fake) = &self.fake_stat { return fake(path); }
        stat(path)
    }
    /// Ask for the reading of `path` for the open row: its stamp is taken now, before the file is read, so a change during the reading
    /// is seen by the next "Refresh". The request gets the next number; the reading is a job of the reader's worker (one runs, the
    /// newest asked meanwhile waits); the sample conversation is made at once.
    fn request(&mut self, path: PathBuf) {
        let stamp = self.stamp_of(&path);
        let Some(reader) = self.open.as_mut() else { return };
        self.asks += 1;
        let ask = self.asks;
        reader.reading = Some(Reading { ask, path: path.clone(), stamp });
        if path == sample_path() { self.accept(ask, Ok(sample_transcript().into())); return; }
        self.reads.waiting = Some((ask, path));
        self.next_read();
    }
    /// The waiting reading goes to the worker when none runs. Without a loop (a test, a window not attached yet) the row waits
    /// for `finish`.
    fn next_read(&mut self) {
        if self.reads.running { return; }
        let Some((ask, path)) = self.reads.waiting.take() else { return };
        self.reads.running = true;
        #[cfg(test)]
        self.asked.push((ask, path.clone()));
        if let (Some(jobs), Some(tx)) = (self.jobs.as_ref(), self.tx.clone()) {
            let _ = jobs.send(Box::new(move || {
                // The search's texts are made here too (`Read`): not on the loop when the reading lands.
                let result = std::panic::catch_unwind(|| transcript::read(&path, LIMIT).map(Read::from).map_err(|e| e.to_string())).unwrap_or_else(|_| Err("worker panicked".into()));
                let _ = tx.send((ask, result));
            }));
        }
    }
    /// The worker's answer to the reading `ask`: the next one waiting goes to the worker, the answer is shown when it is the open
    /// reader's own request.
    fn landed(&mut self, ask: u64, result: Result<Read, String>) -> bool {
        self.reads.running = false;
        let shown = self.accept(ask, result);
        self.next_read();
        shown
    }
    /// The test's stand-in for the worker: the answer to the reading the open reader of `row` waits for.
    #[cfg(test)]
    pub fn finish(&mut self, row: u64, result: Result<Transcript, String>) -> bool {
        let Some(ask) = self.open.as_ref().filter(|r| r.row == row).and_then(|r| r.reading.as_ref()).map(|g| g.ask) else { return false };
        // Answered before it went to the (absent) worker: it waits no more.
        if self.reads.waiting.as_ref().is_some_and(|w| w.0 == ask) { self.reads.waiting = None; }
        self.landed(ask, result.map(Read::from))
    }
    /// A reading is done: it is shown only when it answers the open reader's request in flight (an answer to an older request of
    /// the row, or of another row, is thrown away). The same file read again keeps the place of the reader; another file (the
    /// previous transcript) opens as a reader of its own, at its end; a row given back gets what it kept.
    fn accept(&mut self, ask: u64, result: Result<Read, String>) -> bool {
        let Some(path) = self.open.as_ref().and_then(|r| r.reading.as_ref()).filter(|g| g.ask == ask).map(|g| g.path.clone()) else { return false };
        let result = result.map(|mut t| { let previous = t.previous_mut(); *previous = previous.take().filter(|p| *p != path && self.stamp_of(p).is_some()); t });
        let zoom = self.zoom.0;
        let Some(reader) = self.open.as_mut() else { return false };
        if let Some(reading) = reader.reading.take() { reader.stamp = reading.stamp; }
        let same = reader.shown == path;
        reader.shown = path;
        match result {
            Ok(t) => if let (true, Body::Ready(ready)) = (same, &mut reader.body) { ready.update(t); } else {
                let mut ready = Ready::new(t, zoom, (self.pt, self.family.clone()));
                if let Some(held) = reader.held.take() { ready.give_back(held); }
                reader.body = Body::Ready(Box::new(ready));
            },
            Err(e) => { reader.held = None; reader.body = Body::Failed(e); }
        }
        true
    }
    /// "Refresh": the file is read again when its size or time of change is not what the last reading saw.
    pub fn refresh(&mut self) -> Refresh {
        let Some(reader) = self.open.as_ref().filter(|r| r.reading.is_none() && !matches!(r.body, Body::Loading)) else { return Refresh::Busy };
        let path = reader.shown.clone();
        if matches!(reader.body, Body::Ready(_)) && self.stamp_of(&path) == reader.stamp { return Refresh::Unchanged; }
        self.request(path);
        Refresh::Asked
    }
    /// The row chosen again: from the previous transcript it goes back to the row's own file, from its own file it is "Refresh".
    pub fn again(&mut self) -> Refresh {
        let Some(reader) = self.open.as_ref().filter(|r| r.reading.is_none() && !matches!(r.body, Body::Loading)) else { return Refresh::Busy };
        if reader.shown == reader.origin { return self.refresh(); }
        let origin = reader.origin.clone();
        self.request(origin);
        Refresh::Asked
    }
    /// "Previous transcript": the file the conversation continues is read and shown. True when it was asked for.
    pub fn open_previous(&mut self) -> bool {
        let Some(path) = self.open.as_ref().filter(|r| r.reading.is_none()).and_then(|r| match &r.body { Body::Ready(ready) => ready.previous.clone(), _ => None }) else { return false };
        self.request(path);
        true
    }
    /// "Scroll to the beginning". True when the reader is ready.
    pub fn scroll_to_start(&mut self) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        let back = -ready.pager.offset();
        ready.pager.scroll_by(back, ready.viewport);
        true
    }
    /// The font zoom: one step bigger (`dir` above 0), smaller (below 0) or 1.0 (0). True when it changed.
    pub fn zoom(&mut self, dir: i32) -> bool {
        let next = self.zoom.stepped(dir);
        if next == self.zoom { return false; }
        self.zoom = next;
        true
    }
    /// Take the finished readings and layouts from the loop; true when the screen changes. A layout goes into the measure cache
    /// (its size, and its lines for the painter) and its paragraph gets its height.
    pub fn take(&mut self, cx: &Cx, cache: &MeasureCache) -> bool {
        let mut changed = false;
        loop {
            let done = self.laid.borrow_mut().pop_front();
            let Some(Laid { ask, lines }) = done else { break };
            // A worker without a font engine of its own: laid out here, as it was before.
            let lines = lines.unwrap_or_else(|| text::layout(&ask.spec, Some(ask.width), ask.scale, |s, st| cx.measure_text(s, st)));
            let height = lines.size.h;
            cache.put(ask.key, lines, true);
            if let Some(ready) = self.ready_mut() { changed |= ready.laid(ask.id, ask.key, height); }
        }
        loop {
            let done = self.inbox.borrow_mut().pop_front();
            let Some((ask, result)) = done else { break };
            changed |= self.landed(ask, result);
        }
        loop {
            let done = self.work.borrow_mut().pop_front();
            let Some((row, work)) = done else { break };
            changed |= self.apply_work(row, work);
        }
        changed
    }
    pub(super) fn ready(&self) -> Option<&Ready> { match &self.open { Some(Reader { body: Body::Ready(r), .. }) => Some(r), _ => None } }
    pub(super) fn ready_mut(&mut self) -> Option<&mut Ready> { match &mut self.open { Some(Reader { body: Body::Ready(r), .. }) => Some(r), _ => None } }
    #[cfg(test)]
    pub fn is_ready(&self) -> bool { self.ready().is_some() }
    /// The row of the open reader.
    pub fn row(&self) -> Option<u64> { self.open.as_ref().map(|r| r.row) }
    /// The block marked by the chat's click, and the block at the top of the view (for the tests).
    #[cfg(test)]
    pub fn marked_block(&self) -> Option<u64> { self.ready()?.marked }
    #[cfg(test)]
    pub fn top_block(&self) -> Option<u64> { let r = self.ready()?; r.pager.first_visible().map(|(i, _)| r.pager.item(i).id) }
    /// The file the open reader shows (while it reads, the one it will show): the chat panel beside it shows the same.
    pub fn shown_file(&self) -> Option<&Path> { self.open.as_ref().map(|r| r.shown.as_path()) }
    /// The chat panel's click on its message `id` (its block's place in the file, when the chat read it whole), of `role`
    /// with `text`: the reader goes to that block when it is the same message, else to the last block that is; its
    /// paragraph is marked (`Ready::show_block`).
    pub fn show_message(&mut self, id: u64, role: Role, text: &str) -> Result<(), NotShown> {
        if role == Role::Thinking { return Err(NotShown::Thinking); }
        let ready = self.ready_mut().ok_or(NotShown::NotRead)?;
        let same = |b: &Block| b.role == role && b.text == text;
        let block = usize::try_from(id).ok().filter(|&i| ready.blocks.get(i).is_some_and(same))
            .or_else(|| ready.blocks.iter().rposition(same)).ok_or(NotShown::NotRead)?;
        ready.show_block(block);
        Ok(())
    }
    /// Before every layout: the paragraphs of the view and the scroll offset of the tree. `look`: the config's font (its size and
    /// family; the old hub's text view takes only these two of the font description, not its weight or style).
    pub fn prepare(&mut self, state: &mut ViewState, cx: &Cx, cache: &MeasureCache, look: &Look) {
        let zoom = self.zoom.0;
        self.pt = look.pt;
        self.family = look.family.split(':').next().filter(|f| !f.is_empty()).map(Arc::<str>::from);
        let Some(reader) = self.open.as_mut() else { return };
        // The faces of the reader's styles are loaded when they are set (a reader opened, another size, font or scale): in the
        // frame that asks for the file, so the frame its paragraphs come in does not load them too (that one was 22 ms, 3.12).
        let faces = (text_px(self.pt, zoom).to_bits(), self.family.clone(), state.scale120.max(1));
        if cx.can_measure() && self.faces.as_ref() != Some(&faces) { load_faces(text_px(self.pt, zoom), self.family.as_ref(), cx); self.faces = Some(faces); }
        reader.compose.zoom = zoom;
        let composer = reader.compose.fit(state, &TextMeasure::new(cx, cache));
        let Body::Ready(ready) = &mut reader.body else { return };
        ready.prepare(state, cx, cache, composer, (zoom, self.pt, &self.family));
        let asks = std::mem::take(&mut ready.asks);
        if let Some(setup) = cx.measure_setup().filter(|_| !asks.is_empty()) { self.lay(asks, setup); }
    }
    pub fn is_open(&self) -> bool { self.open.is_some() }
    /// The window's language changed: the open reader makes the label lines of its paragraphs again (`Ready::language_changed`).
    /// A reader that is not open keeps nothing drawn: it is read again when its row comes back.
    pub fn language_changed(&mut self) { if let Some(ready) = self.ready_mut() { ready.language_changed(); } }
    /// Where the open reader's keyboard goes when it takes it again: the part that had it when it last gave it up (its tab's
    /// memory, kept with the tab while its row is not shown).
    pub fn remembered(&self) -> Focus { self.open.as_ref().map_or(Focus::Text, |r| r.last) }
    /// The open reader gave the keyboard up from `focus` (`Ui::give_keys`): its tab remembers it.
    pub fn remember(&mut self, focus: Focus) { if let Some(reader) = self.open.as_mut() { reader.last = focus; } }
    /// The composer takes the keyboard from another place: its caret goes to the end.
    pub fn compose_entered(&mut self) { if let Some(reader) = self.open.as_mut() { reader.compose.editor.move_caret(Move::TextEnd, false); } }
    /// Ctrl+F: the search field's text is selected (as a GTK entry's is when it takes the focus). False with no reader open.
    pub fn find_select_all(&mut self) -> bool {
        let Some(reader) = self.open.as_mut() else { return false };
        if let Body::Ready(ready) = &mut reader.body { ready.find.select_all(); }
        true
    }
    /// A press of the left button at `point` (logical) on the place `spot` of the text (`shift`: the window's Shift, held
    /// with it, carries the selection there; `ctrl`: one click with Ctrl opens what it is on, `Ready::ctrl_click`). True when
    /// the selection changed.
    pub(super) fn text_press(&mut self, spot: Spot, point: (f64, f64), now: Instant, (press, ctrl): (Press, bool)) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        // A finger's hold takes the word at once and is no click of a run (`Press::Word`).
        let n = if press == Press::Word { 2 } else { ready.count_click(now, spot.block, point) };
        let before = ready.chosen;
        ready.press(spot, n, press == Press::Shift);
        if ctrl { ready.press_with_ctrl(); }
        ready.chosen != before || ready.chosen.is_some_and(|(a, b)| a != b)
    }
    /// The button is held on the text: a drag is going on.
    pub(in crate::ui) fn dragging(&self) -> bool { self.ready().is_some_and(|r| r.drag.is_some()) }
    /// The moment of the next step of the scroll while the held pointer stays above or below the reader; none otherwise.
    pub fn edge_due(&self) -> Option<Instant> { self.ready()?.drag.as_ref()?.edge.map(|(_, due)| due) }
    /// The wheel turned the composer's text: the field keeps the place.
    pub fn compose_scrolled(&mut self, state: &ViewState) {
        let Some(reader) = self.open.as_mut() else { return };
        reader.compose.top = state.tree.scroll.get(&compose_scroll_key()).map_or(0, |o| o.y);
    }
    /// One key press for the composer, which has the keyboard (`Holder::Reader`); Esc is the window's (it gives the text the keyboard).
    pub fn compose_key(&mut self, keysym: u32, unshifted: u32, mods: Modifiers, typed: Option<&str>, cx: &mut Cx) -> Compose {
        let Some(reader) = self.open.as_mut() else { return Compose::Ignored };
        reader.compose.key(keysym, unshifted, mods, typed, cx)
    }
    /// The board's answer to a paste: text at the caret; picture files as `@path` with a thumbnail, other files as quoted paths
    /// (each followed by a blank, as the old hub pastes them); a picture is saved on a worker and its `@path` comes with the answer.
    pub fn compose_paste(&mut self, content: &Pasted) {
        let dir = self.paste_folder();
        let Some(reader) = self.open.as_mut() else { return };
        let row = reader.row;
        let jobs = match content {
            Pasted::Text(t) => { let t = reader.compose.without_anchors(&t.replace("\r\n", "\n")); reader.compose.editor.insert(&t); Vec::new() }
            Pasted::Files(files) => {
                let pieces = files.iter().map(|f| if is_image_file(f) { Piece { text: mention(f), thumb: thumbable(f).then(|| Source::File(f.clone())) } } else { Piece { text: shell_quote(f), thumb: None } }).collect();
                reader.compose.insert_pieces(pieces, &mut self.next_thumb)
            }
            Pasted::Picture { mime, bytes } => {
                let (mime, bytes, now) = (mime.clone(), bytes.clone(), Local::now());
                self.run(row, move || Work::Saved(save_picture(&dir, now, &mime, &bytes)));
                Vec::new()
            }
            Pasted::Image | Pasted::Empty => Vec::new(),
        };
        for (id, path) in jobs { self.run(row, move || Work::Thumb(id, file_thumb(&path))); }
    }
    /// A picture pasted into the terminal of `session`: saved in the paste folder off the window's loop (`TermPictures`, the
    /// same saving as the `--attach` window's); its file comes back through `take_terminal_pictures`.
    pub fn save_for_terminal(&mut self, session: String, mime: String, bytes: Vec<u8>) {
        let dir = self.paste_folder();
        self.terminal_pictures.save(dir, session, mime, bytes);
    }
    /// The pictures saved for terminals since the last take: (session, its file or the toast text).
    pub fn take_terminal_pictures(&mut self) -> Vec<TermSaved> { self.terminal_pictures.take() }
    pub fn compose_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) -> bool {
        let Some(reader) = self.open.as_mut() else { return false };
        if text.is_empty() { reader.compose.editor.clear_preedit(); } else { reader.compose.editor.set_preedit(text, cursor.map(|c| c.0)); }
        true
    }
    pub fn compose_commit(&mut self, text: &str) -> bool {
        let Some(reader) = self.open.as_mut() else { return false };
        reader.compose.editor.commit_preedit(text); true
    }
    /// The script's `compose TEXT` (the window gives the composer the keyboard first, `Ui::reader_compose_type`): the text is
    /// typed at the caret.
    pub fn compose_type(&mut self, text: &str) -> bool {
        let Some(reader) = self.open.as_mut() else { return false };
        reader.compose.editor.insert(text);
        true
    }
    /// The text to send, when there is some.
    pub fn compose_text(&self) -> Option<String> { self.open.as_ref()?.compose.sendable() }
    /// The message went into a start that is not answered yet.
    pub fn compose_sent(&mut self) { if let Some(reader) = self.open.as_mut() { reader.compose.sending = true; } }
    /// The message of `row`'s composer (shown or kept) reached its session: the field is empty.
    pub fn compose_done(&mut self, row: u64) { if let Some(compose) = Self::composer_of(&mut self.open, &mut self.kept, row).filter(|c| c.sending) { compose.clear(); } }
    /// The start of `row`'s message (shown or kept) failed: the text stays and can be sent again.
    pub fn compose_failed(&mut self, row: u64) { if let Some(compose) = Self::composer_of(&mut self.open, &mut self.kept, row) { compose.sending = false; } }
    #[cfg(test)]
    pub fn compose_value(&self) -> Option<String> { self.open.as_ref().map(|r| r.compose.text()) }
    /// The text of `row`'s composer (shown or kept) and whether it waits for the answer of its message.
    #[cfg(test)]
    pub fn compose_of(&mut self, row: u64) -> Option<(String, bool)> { Self::composer_of(&mut self.open, &mut self.kept, row).map(|c| (c.text(), c.sending)) }
    /// Whether the open reader's field waits for the answer of its message.
    #[cfg(test)]
    pub fn compose_sending(&self) -> Option<bool> { self.open.as_ref().map(|r| r.compose.sending) }
    #[cfg(test)]
    pub fn compose_height(&self) -> Option<f32> { self.open.as_ref().map(|r| r.compose.box_h) }
    /// The wheel turned the tree's scroll: the pager takes the new offset.
    pub fn scrolled(&mut self, state: &ViewState) {
        let Some(ready) = self.ready_mut() else { return };
        let y = state.tree.scroll.get(&READER_SCROLL).map_or(0, |o| i64::from(o.y));
        let delta = y - ready.pager.offset();
        ready.pager.scroll_by(delta, ready.viewport);
    }
    /// The "Tool output" switch. True when something changed.
    pub fn tools(&mut self) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        ready.tools = !ready.tools;
        ready.reshow();
        true
    }
    /// A key for the search field when the composer has not the keyboard: the field's editing keys while it has it (the keys of
    /// the dialog's field and the composer: arrows, Home/End, Backspace/Delete with Ctrl by words, Ctrl+A/C/X/V, Ctrl+Z/Y, Shift+Insert);
    /// a character typed in the text goes into the field and gives it the keyboard; Enter / Shift+Enter go to the next / previous hit,
    /// Esc gives the keyboard back to the text and empties the field. A change of the field's text searches again. True when taken.
    /// `focus` is the reader's part that has the keyboard (the text or the search field, `Holder::Reader`); the key moves it.
    pub fn key(&mut self, keysym: u32, unshifted: u32, mods: Modifiers, typed: Option<&str>, focus: &mut Focus, cx: &mut Cx) -> FindKey {
        let Some(Reader { body: Body::Ready(ready), .. }) = self.open.as_mut().filter(|_| *focus != Focus::Compose) else { return FindKey::Ignored };
        let (ctrl, shift, searching) = (mods.ctrl, mods.shift, *focus == Focus::Search);
        let typed: Option<String> = typed.map(|t| t.chars().filter(|c| !c.is_control()).collect()).filter(|t: &String| !t.is_empty());
        let e = &mut ready.find;
        match keysym {
            // Esc: the search field gives the keyboard back to the text (and its text goes); in the text it clears what was found.
            0xff1b => {
                if ready.query.is_empty() && e.is_empty() && !searching { return FindKey::Ignored; }
                e.set_text("");
                *focus = Focus::Text;
            }
            0xff0d | 0xff8d => return if ready.query.is_empty() { FindKey::Ignored } else { FindKey::Step(if shift { -1 } else { 1 }) },
            _ if !searching => match typed.filter(|_| !(ctrl || mods.alt || mods.logo)) {
                Some(t) => { *focus = Focus::Search; e.move_caret(Move::TextEnd, false); e.insert(&t); }
                None => return FindKey::Ignored,
            },
            0xff08 => if ctrl { e.delete_word_left() } else { e.backspace() },
            0xffff => if ctrl { e.delete_word_right() } else { e.delete() },
            0xff51 => e.move_caret(if ctrl { Move::WordLeft } else { Move::Left }, shift),
            0xff53 => e.move_caret(if ctrl { Move::WordRight } else { Move::Right }, shift),
            0xff50 => e.move_caret(if ctrl { Move::TextStart } else { Move::LineStart }, shift),
            0xff57 => e.move_caret(if ctrl { Move::TextEnd } else { Move::LineEnd }, shift),
            0xff63 if shift => cx.paste(Board::Clipboard),
            _ if ctrl && unshifted == 0x61 => e.select_all(),
            _ if ctrl && unshifted == 0x7a => { if shift { e.redo(); } else { e.undo(); } }
            _ if ctrl && unshifted == 0x79 => { e.redo(); }
            _ if ctrl && unshifted == 0x76 => cx.paste(Board::Clipboard),
            _ if ctrl && unshifted == 0x63 => { if let Some(text) = e.selected_text() { cx.copy(Board::Clipboard, text); } }
            _ if ctrl && unshifted == 0x78 => { if let Some(text) = e.cut() { cx.copy(Board::Clipboard, text); } }
            _ if ctrl || mods.alt || mods.logo => return FindKey::Ignored,
            _ => match typed { Some(t) => e.insert(&t), None => return FindKey::Ignored },
        }
        FindKey::Edited
    }
    /// The field's clear icon: the field is emptied (the window gives it the keyboard, as a GTK search entry's icon leaves the
    /// focus in it), the search with it; the reader stays where it is. True when something changed.
    pub fn find_clear(&mut self, m: &dyn Measure, scale: u32) -> bool {
        let Some(Reader { body: Body::Ready(ready), .. }) = self.open.as_mut() else { return false };
        ready.find.set_text("");
        ready.sync_query(m, scale);
        true
    }
    /// After an edit of the search field: the search follows its text.
    pub fn find_sync(&mut self, m: &dyn Measure, scale: u32) { if let Some(ready) = self.ready_mut() { ready.sync_query(m, scale); } }
    /// The board's text for the search field: its first line goes in at the caret (as in the dialog's field).
    pub fn find_paste(&mut self, content: &str, m: &dyn Measure, scale: u32) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        let line = content.split(['\r', '\n']).next().unwrap_or("");
        if line.is_empty() { return false; }
        ready.find.insert(line);
        ready.sync_query(m, scale);
        true
    }
    /// The input method's preview in the search field (an empty one clears it), and its commit.
    pub fn find_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        if text.is_empty() { ready.find.clear_preedit(); } else { ready.find.set_preedit(text, cursor.map(|c| c.0)); }
        true
    }
    pub fn find_commit(&mut self, text: &str, m: &dyn Measure, scale: u32) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        ready.find.commit_preedit(text);
        ready.sync_query(m, scale);
        true
    }
    /// The script's `reader-search TEXT`: the field's text is replaced.
    pub fn search(&mut self, query: &str, m: &dyn Measure, scale: u32) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        ready.find.set_text(query);
        ready.sync_query(m, scale);
        true
    }
    pub fn step(&mut self, dir: i32, m: &dyn Measure, scale: u32) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        if ready.query.is_empty() { return false; }
        ready.step(dir, m, scale);
        true
    }
    #[cfg(test)]
    pub fn query(&self) -> Option<&str> { self.ready().map(|r| r.query.as_str()) }
    #[cfg(test)]
    pub fn counter(&self) -> Option<String> { self.ready().map(Ready::counter) }
    #[cfg(test)]
    pub fn current_block(&self) -> Option<u64> { let r = self.ready()?; r.pager.hits().get(r.pager.current_hit()?).map(|h| r.pager.item(h.item).id) }
    #[cfg(test)]
    pub fn paragraphs(&self) -> Vec<u64> { self.ready().map(|r| r.frame.paras.iter().map(|p| p.id).collect()).unwrap_or_default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::testing::*;

    #[test]
    fn choosing_a_saved_row_shows_the_bar_then_the_paragraphs_and_reads_once() {
        let (mut ui, mut cx) = rig();
        assert!(ui.laid.get(Key::from_text(READER_TOOLS)).is_none());
        click_row(&mut ui, &mut cx, 1);
        assert_eq!(ui.reader.row(), Some(1));
        assert!(ui.laid.get(Key::from_text(READER_TOOLS)).is_some() && ui.laid.get(Key::from_text("reader-message")).is_some(), "the bar and Loading…");
        assert!(ui.laid.get(TERM_VIEW).is_none());
        assert!(ui.reader.finish(1, Ok(transcript())));
        ui.rebuild(&mut cx);
        assert!(ui.laid.get(Key::from_text("reader-message")).is_none() && laid_count(&ui) > 0);
        // The same row again reads nothing and keeps the open reader.
        assert!(!ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl")))));
        assert!(ui.reader.is_ready());
        // A reading of another row is not shown.
        assert!(!ui.reader.finish(7, Ok(transcript())));
    }
    #[test]
    fn a_failed_reading_shows_its_text() {
        let (mut ui, mut cx) = rig();
        click_row(&mut ui, &mut cx, 1);
        assert!(ui.reader.finish(1, Err("no such file".into())));
        ui.rebuild(&mut cx);
        assert!(has_text(&ui.root, "Could not read transcript: no such file"));
    }
    #[test]
    fn choosing_a_rustam_session_after_the_reader_brings_the_terminal_back() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        click_row(&mut ui, &mut cx, 2);
        assert_eq!(ui.reader.row(), None);
        assert!(ui.laid.get(READER_SCROLL).is_none() && ui.laid.get(TERM_VIEW).is_some());
        click_row(&mut ui, &mut cx, 1);
        assert_eq!(ui.reader.row(), Some(1));
        assert!(matches!(ui.reader.open.as_ref().map(|r| &r.body), Some(Body::Loading)), "opening again reads again");
    }

    // ---- the previous transcript, reading again, the zoom ----
    fn asked(ui: &Ui) -> Vec<String> { ui.reader.asked.iter().map(|(_, p)| p.display().to_string()).collect() }
    fn shown_file(ui: &Ui) -> String { ui.reader.open.as_ref().unwrap().shown.display().to_string() }

    #[test]
    fn the_previous_transcript_shows_only_for_an_existing_other_file_and_asks_to_read_it() {
        for (previous, visible) in [(None, false), (Some("/nowhere/a.jsonl"), false), (Some("/nowhere/gone.jsonl"), false), (Some("/nowhere/old.jsonl"), true)] {
            let (ui, _, _) = file_rig(&Rc::default(), previous);
            assert_eq!(ui.laid.get(previous_key()).is_some(), visible, "{previous:?}");
        }
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), Some("/nowhere/old.jsonl"));
        assert_eq!(asked(&ui), ["/nowhere/a.jsonl"]);
        let at = centre(&ui, previous_key());
        click(&mut ui, &mut cx, at);
        assert_eq!(asked(&ui), ["/nowhere/a.jsonl", "/nowhere/old.jsonl"]);
        assert_eq!(shown_file(&ui), "/nowhere/a.jsonl", "the body stays until the reading comes");
        ui.run_script(ScriptAction::ReaderPrevious, &mut cx);
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        assert_eq!(asked(&ui).len(), 2, "one reading at a time");
        let mut older = transcript();
        older.previous = Some("/nowhere/older.jsonl".into());
        assert!(ui.reader.finish(1, Ok(older)));
        ui.rebuild(&mut cx);
        assert_eq!(shown_file(&ui), "/nowhere/old.jsonl");
        assert_eq!(ui.reader.row(), Some(1), "the same row stays chosen");
        assert!(ui.laid.get(previous_key()).is_some(), "from the previous one the way goes on to its own previous");
        ui.run_script(ScriptAction::ReaderPrevious, &mut cx);
        assert_eq!(asked(&ui).last().map(String::as_str), Some("/nowhere/older.jsonl"));
        assert!(ui.reader.finish(1, Ok(transcript())));
        assert_eq!(shown_file(&ui), "/nowhere/older.jsonl");
        // Back: the row chosen again reads its own file.
        click_row(&mut ui, &mut cx, 1);
        assert_eq!(asked(&ui).last().map(String::as_str), Some("/nowhere/a.jsonl"));
        assert!(ui.reader.finish(1, Ok(transcript())));
        assert_eq!(shown_file(&ui), "/nowhere/a.jsonl");
    }
    #[test]
    fn refresh_reads_again_only_a_changed_file_and_stays_at_the_end() {
        let len = Rc::new(Cell::new(5));
        let (mut ui, mut cx, _) = file_rig(&len, None);
        assert_eq!(ui.reader.paragraphs().last(), Some(&999));
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        assert_eq!(asked(&ui).len(), 1, "the file is as it was: not read again");
        assert_eq!(ui.toasts.current(), Some(("Nothing new in this conversation", false)));
        ui.toasts.dismiss(std::time::Instant::now());
        click_row(&mut ui, &mut cx, 1);
        assert_eq!(asked(&ui).len(), 1, "the row chosen again is the same");
        assert_eq!(ui.toasts.current(), Some(("Nothing new in this conversation", false)));
        len.set(6);
        let at = centre(&ui, refresh_key());
        click(&mut ui, &mut cx, at);
        assert_eq!(asked(&ui).len(), 2, "the file changed: read again");
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        assert_eq!(asked(&ui).len(), 2, "one reading at a time");
        let mut more = transcript();
        more_blocks(&mut more, 1010);
        assert!(ui.reader.finish(1, Ok(more)));
        ui.rebuild(&mut cx);
        assert_eq!(ui.reader.ready().unwrap().blocks.len(), 1010);
        assert_eq!(ui.reader.paragraphs().last(), Some(&1009), "the reader was at the end and is still");
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        assert_eq!(asked(&ui).len(), 2, "after the reading the file is as it was");
        // Not at the end: the paragraph at the top of the screen stays where it is.
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        ui.event(InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: -400.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
        let top = *ui.reader.paragraphs().iter().find(|id| ui.laid.get(Key::from_text("para").child_number(**id)).is_some_and(|i| i.rect.bottom() > scroll.y)).unwrap();
        let y = ui.laid.get(Key::from_text("para").child_number(top)).unwrap().rect.y;
        len.set(7);
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        let mut again = transcript();
        more_blocks(&mut again, 1020);
        assert!(ui.reader.finish(1, Ok(again)));
        ui.rebuild(&mut cx);
        assert_eq!(ui.laid.get(Key::from_text("para").child_number(top)).map(|i| i.rect.y), Some(y), "the place of the reader is kept");
    }
    #[test]
    fn the_zoom_steps_between_half_and_four_resets_and_measures_the_paragraphs_again() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), None);
        let zoom = |ui: &Ui| ui.reader.zoom.0;
        let measured = |ui: &Ui| ui.reader.ready().unwrap().measured;
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        let visible = |ui: &Ui, last: bool| {
            let mut ids = ui.reader.paragraphs().into_iter().filter(|id| ui.laid.get(Key::from_text("para").child_number(*id)).is_some_and(|i| i.rect.bottom() > scroll.y && i.rect.y < scroll.bottom()));
            if last { ids.last() } else { ids.next() }.unwrap()
        };
        let on_screen = |ui: &Ui, id: u64| ui.laid.get(Key::from_text("para").child_number(id)).is_some_and(|i| i.rect.bottom() > scroll.y && i.rect.y < scroll.bottom());
        assert_eq!(zoom(&ui), 1.0);
        // At the end: the paragraph at the bottom stays on the screen.
        let (before, last) = (measured(&ui), visible(&ui, true));
        chord(&mut ui, &mut cx, '=', true);
        assert!((zoom(&ui) - 1.2).abs() < 1e-6);
        assert!(measured(&ui) >= before + 3, "the paragraphs of the screen were measured again: {before} -> {}", measured(&ui));
        assert!(on_screen(&ui, last));
        assert_eq!(ui.reader.open.as_ref().unwrap().compose.zoom, zoom(&ui), "the composer has the same zoom");
        let settled = measured(&ui);
        ui.rebuild(&mut cx);
        assert_eq!(measured(&ui), settled, "nothing is measured again while the zoom stays");
        // In the middle: the paragraph at the top of the screen stays on the screen.
        ui.event(InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: -400.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
        let (before, first) = (measured(&ui), visible(&ui, false));
        chord(&mut ui, &mut cx, '+', true);
        assert!((zoom(&ui) - 1.44).abs() < 1e-5);
        assert!(measured(&ui) > before && on_screen(&ui, first));
        // Out, the limits, reset.
        chord(&mut ui, &mut cx, '-', true);
        chord(&mut ui, &mut cx, '_', true);
        assert!((zoom(&ui) - 1.0).abs() < 1e-5);
        for _ in 0..12 { ui.run_script(ScriptAction::ReaderZoom(1), &mut cx); }
        assert_eq!(zoom(&ui), 4.0);
        assert!(!ui.reader.zoom(1), "four is the most");
        for _ in 0..30 { ui.run_script(ScriptAction::ReaderZoom(-1), &mut cx); }
        assert_eq!(zoom(&ui), 0.5);
        assert!(!ui.reader.zoom(-1), "half is the least");
        chord(&mut ui, &mut cx, '\u{ff08}', true);
        assert_eq!(zoom(&ui), 1.0);
        assert!(!ui.reader.zoom(0), "already 1.0");
        // The keys are the reader's in the composer too: Ctrl+Shift+Backspace does not delete a word there.
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "ab cd");
        chord(&mut ui, &mut cx, '=', true);
        assert!((zoom(&ui) - 1.2).abs() < 1e-6 && ui.reader.open.as_ref().unwrap().compose.zoom == zoom(&ui));
        chord(&mut ui, &mut cx, '\u{ff08}', true);
        assert_eq!((zoom(&ui), value(&ui).as_str()), (1.0, "ab cd"));
        // The zoom belongs to the window: the next reader has it.
        ui.run_script(ScriptAction::ReaderZoom(1), &mut cx);
        ui.reader.sync(None);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        assert!(ui.reader.finish(1, Ok(transcript())));
        assert_eq!(ui.reader.ready().unwrap().zoom, 1.2);
    }
    fn ask_of(ui: &Ui) -> u64 { ui.reader.open.as_ref().unwrap().reading.as_ref().unwrap().ask }
    /// A5a-03: the answer of an older request of the row (the previous transcript asked, the row left and chosen again before
    /// it came) is thrown away, and the newest one is shown. A5a-14: while one reading runs, only the newest one asked waits.
    #[test]
    fn a_late_answer_of_an_older_request_is_thrown_away_and_only_the_newest_waits() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), Some("/nowhere/old.jsonl"));
        ui.run_script(ScriptAction::ReaderPrevious, &mut cx);
        let older = ask_of(&ui);
        assert_eq!(asked(&ui), ["/nowhere/a.jsonl", "/nowhere/old.jsonl"], "the previous one runs");
        for _ in 0..3 { ui.reader.sync(None); ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl")))); }
        let newest = ask_of(&ui);
        assert!(newest > older);
        assert_eq!(asked(&ui).len(), 2, "one runs: the others wait, and only the newest of them");
        let mut old = transcript();
        old.blocks[0].text = "the old file".into();
        assert!(!ui.reader.landed(older, Ok(old.into())), "the older answer is not shown");
        assert!(!ui.reader.is_ready());
        assert_eq!(asked(&ui), ["/nowhere/a.jsonl", "/nowhere/old.jsonl", "/nowhere/a.jsonl"], "the newest one went to the worker");
        assert_eq!(ui.reader.asked.last().map(|a| a.0), Some(newest));
        assert!(!ui.reader.landed(newest - 1, Ok(transcript().into())), "a number not in flight");
        assert!(ui.reader.landed(newest, Ok(transcript().into())));
        assert_eq!(shown_file(&ui), "/nowhere/a.jsonl");
        assert_eq!(ready_of(&ui).blocks[0].text, "message 0");
    }
    /// A5a-05: the reader of a row left for another and chosen again gets back its draft, its selection, its search and its
    /// place (the text itself is read again); a kept composer takes the work and the answers of its row; the closed tab and the
    /// row gone from the model lose it all.
    #[test]
    fn a_row_left_and_chosen_again_gives_back_its_draft_selection_search_and_place() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), None);
        ui.run_script(ScriptAction::ReaderSelect(3, 5), &mut cx);
        ui.run_script(ScriptAction::ReaderSearch("needle".into()), &mut cx);
        ui.run_script(ScriptAction::ReaderStep(1), &mut cx);
        wheel(&mut ui, &mut cx, -30.0);
        ui.reader.compose_type("draft");
        ui.rebuild(&mut cx);
        let (chosen, counter, place) = (chosen_text(&ui), ui.reader.counter(), top(&ui));
        assert!(chosen.is_some() && counter.as_deref().is_some_and(|c| c.ends_with(" of 2")) && !ready_of(&ui).pager.at_end(ready_of(&ui).viewport));
        ui.reader.compose_sent();
        ui.reader.sync(None);
        assert!(ui.reader.compose_value().is_none(), "nothing is open");
        // The kept composer: a picture saved meanwhile lands in it; the start of its message failed.
        ui.reader.apply_work(1, Work::Saved(Ok((PathBuf::from("/tmp/p.png"), None))));
        ui.reader.compose_failed(1);
        ui.reader.retain(|_| true);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        assert_eq!(asked(&ui).len(), 2, "the text is read again");
        assert_eq!((value(&ui).as_str(), ui.reader.compose_sending()), ("draft @/tmp/p.png ", Some(false)), "the draft is there before the text");
        assert!(ui.reader.finish(1, Ok(transcript())));
        ui.rebuild(&mut cx);
        assert_eq!(chosen_text(&ui), chosen, "the selection");
        assert_eq!((ui.reader.query(), ui.reader.counter()), (Some("needle"), counter), "the search and its hit");
        assert_eq!(top(&ui), place, "the paragraph at the top, at its place");
        // Changed blocks under the selection: it does not come back.
        ui.reader.sync(None);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        let mut changed = transcript();
        changed.blocks[1].text = "another text".into();
        assert!(ui.reader.finish(1, Ok(changed)));
        assert!(chosen_text(&ui).is_none() && ui.reader.query() == Some("needle"));
        // The row went from the model / the tab closed: nothing is kept.
        for gone in [true, false] {
            ui.reader.sync(None);
            if gone { ui.reader.retain(|row| row != 1); } else { ui.reader.forget(1); }
            ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
            assert!(ui.reader.finish(1, Ok(transcript())));
            assert_eq!((value(&ui).as_str(), ui.reader.query()), ("", Some("")), "gone: {gone}");
            ui.reader.compose_type("x");
        }
    }
}
