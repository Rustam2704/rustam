//! The grey notices of the lane (owner 3.12: the toasts "Report from …" and "N questions from …" go to the notice lane at
//! the top, in the red strip's style but grey): news from a session the owner is not looking at — reports it wrote,
//! questions it asked.
//!
//! Who owns what:
//! - the news: `Notices` (the field `Ui.notices`), one line per session and kind; a newer word of the same session and
//!   kind takes its place and becomes the newest. It is put where the toast was pushed (`report.rs` `take_reports`,
//!   `ask.rs` `take_questions`), on the same conditions;
//! - going away: a line goes when its reason is gone — the session's reports are all read, its questions all answered
//!   or dismissed, its row gone — or when the owner is at that session (its tab shown); this is checked before every
//!   layout against the owners of those facts (`Reports::unread`, `Questions::count`, the model), never on a timer; and
//!   by the owner: «Show» (the session's tab with its panel, as the toast's button did), «×», a line of the list — the
//!   buttons are keyed by the notice they were drawn for, so a newer notice that came before the click is not touched;
//! - on screen: the lane (`permission.rs`) shows the red strip while any session asks for permission, else the newest
//!   notice here, grey; either strip counts the rest ("+N more waiting") and a click on it opens the list of all of them
//!   (`Target::Notices`: the asks first, then the notices, newest first).
use rustam_tree::{Color, Key};
use super::Ui;
use super::menu::{Act, Item};
use crate::app::Cx;
use crate::i18n::{tr, trf};

/// What a notice tells of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum News { Reports, Questions }

#[derive(Clone, Debug, PartialEq)]
pub struct Notice { pub news: News, pub session: String, pub words: String, pub order: u64 }

#[derive(Default)]
pub(super) struct Notices { list: Vec<Notice>, serial: u64 }
impl Notices {
    /// The word of `session` about `news`: it replaces the line of the same session and kind and is the newest.
    pub(super) fn put(&mut self, news: News, session: &str, words: String) {
        self.list.retain(|n| !(n.news == news && n.session == session));
        self.serial += 1;
        self.list.push(Notice { news, session: session.to_owned(), words, order: self.serial });
    }
    pub(super) fn newest(&self) -> Option<&Notice> { self.list.iter().max_by_key(|n| n.order) }
    fn take(&mut self, order: u64) -> Option<Notice> {
        let at = self.list.iter().position(|n| n.order == order)?;
        Some(self.list.remove(at))
    }
    pub(super) fn len(&self) -> usize { self.list.len() }
    /// The lines, newest first.
    fn newest_first(&self) -> Vec<&Notice> { let mut all: Vec<_> = self.list.iter().collect(); all.sort_by_key(|n| std::cmp::Reverse(n.order)); all }
    #[cfg(test)]
    pub(super) fn words(&self) -> Vec<String> { self.newest_first().into_iter().map(|n| n.words.clone()).collect() }
}

pub fn strip_key() -> Key { Key::from_text("notice-strip") }
/// «Show» and «×» of the strip of the notice `order`: keyed by the notice shown, so a click that lands after a newer one
/// came acts on the one the owner saw (that one, gone meanwhile, takes no click).
pub fn show_key(order: u64) -> Key { strip_key().child_text("show").child_number(order) }
pub fn close_key(order: u64) -> Key { strip_key().child_text("close").child_number(order) }

/// The grey of the strip and its darker shade under the pointer: the red strip's look in grey.
pub const GREY: Color = Color { r: 84, g: 90, b: 98, a: 255 };
pub const GREY_HOVER: Color = Color { r: 66, g: 71, b: 78, a: 255 };

impl Ui {
    /// News of `session` the owner may not have seen: the newest notice of the lane.
    pub(super) fn notice(&mut self, news: News, session: &str, words: String) { self.notices.put(news, session, words); }
    /// Before every layout: the lines whose reason is gone go, and the line of the session the owner is at.
    pub(super) fn notices_prune(&mut self) {
        let shown = super::view::selected_terminal(&self.model, &self.state).map(str::to_owned);
        let (reports, questions, model) = (&self.reports, &self.questions, &self.model);
        self.notices.list.retain(|n| {
            shown.as_deref() != Some(n.session.as_str())
                && model.sessions.iter().any(|r| r.terminal.as_deref() == Some(n.session.as_str()))
                && match n.news { News::Reports => reports.unread(&n.session), News::Questions => questions.count(&n.session) > 0 }
        });
    }
    /// The strip of the lane: the red one while any session asks, else the newest notice, grey. Each counts the rest.
    pub(super) fn lane_strip(&self) -> Option<rustam_tree::Node> {
        if let Some(red) = super::permission::strip(&self.model, self.notices.len()) { return Some(red); }
        let newest = self.notices.newest()?;
        let more = self.notices.len() - 1;
        let look = super::permission::LaneLook::grey();
        Some(super::permission::lane_strip(strip_key(), &look, "✉", newest.words.clone(), (more > 0).then(|| trf("+{0} more waiting", &[&more])), tr("Go to the session and show what it sent").into_owned(), Some(newest.order)))
    }
    /// The lines of the lane's list: every ask that waits, the longest first, then every notice, the newest first.
    pub(super) fn lane_items(&self) -> Vec<Item> {
        let mut items = super::permission::items(&self.model);
        items.extend(self.notices.newest_first().into_iter().map(|n| Item { label: "", act: Some(Act::News(n.order)), danger: false, why: None, shown: Some(n.words.clone()) }));
        items
    }
    pub(super) fn notices_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        if key == strip_key() { return Some(self.open_notices()); }
        let orders: Vec<u64> = self.notices.list.iter().map(|n| n.order).collect();
        if let Some(order) = orders.iter().copied().find(|o| key == show_key(*o)) { return Some(self.show_news(order, cx)); }
        if let Some(order) = orders.iter().copied().find(|o| key == close_key(*o)) { return Some(self.notices.take(order).is_some()); }
        // A button of a notice that went meanwhile matches none: its click does nothing.
        None
    }
    /// The notice `order` goes, and the window shows its session with the panel of what it sent, as the toast's «Show» did.
    pub(super) fn show_news(&mut self, order: u64, cx: &mut Cx) -> bool {
        let Some(notice) = self.notices.take(order) else { return false };
        self.show_panel(&notice.session, cx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_word_of_the_same_session_and_kind_takes_the_place_and_is_the_newest() {
        let mut n = Notices::default();
        n.put(News::Reports, "a", "Report from a: one".into());
        n.put(News::Questions, "b", "1 question from b".into());
        n.put(News::Reports, "a", "2 reports from a".into());
        assert_eq!(n.words(), ["2 reports from a", "1 question from b"]);
        assert_eq!(n.newest().map(|x| x.session.as_str()), Some("a"));
        n.put(News::Questions, "a", "1 question from a".into());
        assert_eq!(n.len(), 3, "a session's questions and reports are two lines");
    }
}
