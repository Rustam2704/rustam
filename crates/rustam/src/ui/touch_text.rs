//! A finger held on text of the window (the reader, the Reports text, a field): it selects the word under it, a drag of
//! the same finger widens the selection, its lift opens the text's menu over the selection.
//!
//! The hold of a finger decides its target once, in one place (`Ui::touch_timer`): text first (here), then a node with a
//! menu, then a node with a tooltip. This file is the text's part of that order. It is empty for now: the selection by
//! finger in the window fills it, and until then a hold on text goes on to the menu or the tooltip as before.

use super::Ui;
use crate::app::Cx;

impl Ui {
    /// The finger at `at` (points of the window) has been held for the long touch's time: `true` when text under it took
    /// the hold (a word is selected and the finger now drags the selection), `false` to let the hold go on to the menu
    /// or the tooltip of the node there.
    pub(super) fn touch_text_hold(&mut self, at: (f64, f64), cx: &mut Cx) -> bool {
        let _ = (at, cx);
        false
    }
}
