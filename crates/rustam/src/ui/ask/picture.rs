//! A picture or files pasted into a field of the panel or into the draft editor: the field takes the file's path as text,
//! and the program of the session reads the picture by that path when the text arrives.
//!
//! The picture is saved as the terminal's pasted pictures are — the same paste folder, the same worker off the window's
//! loop (`reader::TermPictures`) — and its path comes back through the loop. Who owns what: a paste in flight is an entry
//! of `Pictures::jobs` under its own number, naming the session and the field by the dictation's lasting address
//! (`voice::Target`), so a field that moved in the list still gets its path and a field that is gone gets nothing.
use std::collections::BTreeMap;
use std::path::PathBuf;
use calloop::LoopHandle;
use super::Spot;
use super::voice::Target;
use crate::app::{Cx, Pasted};
use crate::ui::Ui;
use crate::ui::reader::{TermPictures, paste_dir};
use crate::wl::Win;

#[derive(Default)]
pub(super) struct Pictures {
    saver: TermPictures,
    jobs: BTreeMap<String, (String, Target)>,
    serial: u64,
    /// The folder the pictures are saved in; none — the window's paste folder. A test gives its own.
    pub(super) dir: Option<PathBuf>,
}
impl Pictures {
    pub(super) fn attach(&mut self, handle: &LoopHandle<'static, Win>) { self.saver.attach(handle); }
}

impl Ui {
    /// What the board gave for the field at `spot`, other than text. True: the content was one of these.
    pub(super) fn ask_paste_other(&mut self, session: &str, spot: Spot, board: crate::app::Board, content: &Pasted, cx: &mut Cx) -> bool {
        let target = self.questions.target_of(session, spot);
        self.paste_other_into(session, target, board, content, cx)
    }
    /// What the board gave for the field `target` of `session` (a field of the panel, or the session's draft), other than
    /// text: a picture is saved and its path goes in at the caret when it is written; files go in as their paths. True:
    /// the content was one of these. `None`: the field is gone, the content is dropped.
    pub(in crate::ui) fn paste_other_into(&mut self, session: &str, target: Option<Target>, board: crate::app::Board, content: &Pasted, cx: &mut Cx) -> bool {
        match content {
            Pasted::Text(_) | Pasted::Empty => false,
            // The board holds a picture and no text, and it was not read: ask for the picture itself.
            Pasted::Image => { cx.paste_picture(board); true }
            Pasted::Picture { mime, bytes } => {
                let Some(target) = target else { return true };
                let pictures = &mut self.questions.pictures;
                pictures.serial += 1;
                let tag = pictures.serial.to_string();
                pictures.jobs.insert(tag.clone(), (session.to_owned(), target));
                let dir = pictures.dir.clone().unwrap_or_else(paste_dir);
                pictures.saver.save(dir, tag, mime.clone(), bytes.clone());
                self.take_ask_pictures(cx);
                true
            }
            Pasted::Files(paths) => {
                let text = paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(" ");
                if let Some(target) = target { self.ask_put_path(session, &target, &text); }
                self.rebuild(cx);
                true
            }
        }
    }
    /// The pictures saved since the loop last woke: each path goes into its field, a failure is a toast.
    pub(in crate::ui) fn take_ask_pictures(&mut self, cx: &mut Cx) {
        for (tag, file) in self.questions.pictures.saver.take() {
            let Some((session, target)) = self.questions.pictures.jobs.remove(&tag) else { continue };
            match file {
                Ok(path) => { self.ask_put_path(&session, &target, &path.display().to_string()); self.rebuild(cx); }
                Err(why) => self.toast_error(why, cx),
            }
        }
    }
    /// The path at the caret, parted by a space from what stands before it and followed by one, as a path pasted into the
    /// terminal is.
    fn ask_put_path(&mut self, session: &str, target: &Target, path: &str) {
        // A picture saved after its draft's tab or session went has no draft to go into (none is made for it).
        if *target == Target::Draft && !self.draft_editing(session) { return; }
        let Some(field) = self.voice_field(session, target) else { return };
        let lead = field.editor.beside_caret().0.is_some_and(|c| !c.is_whitespace());
        field.paste(&format!("{}{path} ", if lead { " " } else { "" }));
        self.voice_touch(session, target);
    }
}
