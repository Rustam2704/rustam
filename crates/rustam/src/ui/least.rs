//! The least widths the columns give way to in a narrow window (`ViewState::room`), measured from their rows.
use super::Ui;
use super::text::TextMeasure;
use crate::app::Cx;

impl Ui {
    /// Before each layout, after the bar's least (`right_least`): the least width of each column at which its rows still
    /// show a name's first characters and "…" (`rustam_tree::least_width`, the layout's own rule). Measured only while a
    /// narrow window makes the columns give way, and only when their rows or the scale changed since the last measure
    /// (`ViewState::measured`), so a wheel step or a blink measures nothing.
    pub(super) fn column_least(&mut self, cx: &mut Cx) {
        if !self.state.squeezed() { return; }
        let (projects, sessions) = super::view::column_rows(&self.model, &self.state);
        let scale = self.state.scale120.max(1);
        if self.state.measured.columns.as_ref().is_some_and(|(p, s, at)| *at == scale && *p == projects && *s == sessions) { return; }
        let measure = TextMeasure::new(cx, &self.measures);
        let least = |rows: &[rustam_tree::Node]| rows.iter().map(|n| rustam_tree::least_width(n, scale, &measure)).max().unwrap_or(0) as f32 * 120.0 / scale as f32;
        self.state.column_least = [least(&projects).ceil(), least(&sessions).ceil()];
        if crate::timing::on() { crate::timing::mark(format_args!("column least {:?}, bar least {}", self.state.column_least, self.state.bar_least)); }
        self.state.measured.columns = Some((projects, sessions, scale));
    }
}
