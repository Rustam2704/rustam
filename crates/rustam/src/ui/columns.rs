//! The width of a side column: the numbers of the old hub (`collapsible.rs`) and the rule of its divider.
//! The pure rule only; who owns the width is `ViewState` while a divider is dragged and the state file after.

/// A folded column: the rail.
pub const RAIL: f32 = 52.0;
/// The narrowest full column.
pub const FULL_MIN: f32 = 62.0;
/// A drag that started from a full column folds it when it goes below this.
pub const FOLD_BELOW: f32 = RAIL + 5.0;
/// A drag that started from the rail unfolds the column at this width or more.
pub const UNFOLD_AT: f32 = RAIL + 10.0;
/// The work area keeps at least this much.
pub const MIN_WORK: f32 = 200.0;
/// A divider: one line and the strip beside it the pointer can take.
pub const DIVIDER: f32 = 5.0;
/// The strip at the window's left edge that stands for the hidden columns: one icon button of the column heads' size
/// (`fold.rs`).
pub const HANDLE: f32 = 32.0;

/// A column: `width` is its full width (kept while it is a rail), `folded` shows the rail.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Column { pub width: f32, pub folded: bool }
impl Column {
    /// What a file says, made usable: a width that is not a number or is too small becomes `fallback`.
    pub fn restored(width: f32, folded: bool, fallback: f32) -> Self {
        Self { width: if width.is_finite() && width >= FULL_MIN { width } else { fallback }, folded }
    }
    /// The width on the screen.
    pub fn shown(self) -> f32 { if self.folded { RAIL } else { self.width } }
    /// The button: the other state, the full width is not forgotten.
    pub fn toggled(self) -> Self { Self { folded: !self.folded, ..self } }
    /// The column after the divider moved by `dx` from where this one stood when the drag began. `max` is the widest
    /// the window leaves it (never below the narrowest full column).
    pub fn dragged(self, dx: f32, max: f32) -> Self {
        let raw = self.shown() + dx;
        let max = max.max(FULL_MIN);
        if self.folded {
            if raw >= UNFOLD_AT { Self { width: raw.clamp(FULL_MIN, max), folded: false } } else { self }
        } else if raw < FOLD_BELOW {
            Self { folded: true, ..self }
        } else {
            // 57..62 is nudged to 62, as the old hub did on release.
            Self { width: raw.clamp(FULL_MIN, max), folded: false }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const FULL: Column = Column { width: 234.0, folded: false };
    #[test]
    fn thresholds_of_the_old_hub() {
        assert_eq!(FULL.dragged(-178.0, 900.0), Column { width: 234.0, folded: true }, "56 folds, the full width is kept");
        assert_eq!(FULL.dragged(-177.0, 900.0), Column { width: 62.0, folded: false }, "57 stays, nudged to 62");
        assert_eq!(FULL.dragged(-172.0, 900.0).width, 62.0);
        let rail = FULL.toggled();
        assert!(rail.folded && rail.shown() == RAIL);
        assert_eq!(rail.dragged(9.0, 900.0), rail, "61 stays a rail");
        assert_eq!(rail.dragged(10.0, 900.0), Column { width: 62.0, folded: false }, "62 unfolds");
        assert_eq!(rail.dragged(40.0, 900.0), Column { width: 92.0, folded: false });
        assert_eq!(FULL.dragged(5000.0, 300.0).width, 300.0, "the work area keeps its share");
        assert_eq!(FULL.dragged(5000.0, 10.0).width, FULL_MIN, "max never below the narrowest full column");
        assert_eq!(FULL.toggled().toggled(), FULL);
    }
    #[test]
    fn a_file_with_nonsense_widths_gives_the_fallback() {
        assert_eq!(Column::restored(f32::NAN, true, 234.0), Column { width: 234.0, folded: true });
        assert_eq!(Column::restored(10.0, false, 173.0).width, 173.0);
        assert_eq!(Column::restored(300.0, false, 173.0).width, 300.0);
    }
}
