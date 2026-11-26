//! Pure decisions for the mouse: what a wheel step does, which button is which, which cell a point is in.

use rustam_keys::{Modes, MouseMode};

use crate::app::Rect;

/// Lines of history for one wheel step.
pub const HISTORY_LINES_PER_STEP: i32 = 3;

/// How far one wheel step moves the history, device px, for rows `cell_h` device px high: the window's every other scroll
/// moves as far for a step (`ui::node_host::WheelStep`).
pub fn wheel_step_px(cell_h: u32) -> f64 {
    f64::from(HISTORY_LINES_PER_STEP) * f64::from(cell_h.max(1))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelPlan {
    /// The program asked for the mouse: report each step.
    Mouse { up: bool, count: u32 },
    /// Alternate screen with alternate scroll: the encoder turns each step into an arrow key.
    Arrows { up: bool, count: u32 },
    /// Move the history; positive = towards older lines.
    History(i32),
    Nothing,
}

/// `steps` > 0 is the wheel turning down (the Wayland axis sign).
pub fn wheel_plan(modes: &Modes, shift: bool, steps: i32) -> WheelPlan {
    if steps == 0 {
        return WheelPlan::Nothing;
    }
    let up = steps < 0;
    let count = steps.unsigned_abs();
    if modes.mouse != MouseMode::Off && !shift {
        WheelPlan::Mouse { up, count }
    } else if modes.alt_screen && modes.alternate_scroll {
        WheelPlan::Arrows { up, count }
    } else {
        WheelPlan::History(-steps * HISTORY_LINES_PER_STEP)
    }
}

/// Evdev button code to the encoder's zero-based button.
pub fn button_index(code: u32) -> Option<u8> {
    match code {
        // Linux button codes: BTN_LEFT 0x110, BTN_RIGHT 0x111, BTN_MIDDLE 0x112; the encoder counts 0 left, 1 middle, 2 right.
        0x110 => Some(0),
        0x112 => Some(1),
        0x111 => Some(2),
        _ => None,
    }
}

/// Cell under a device-pixel point inside the node, clamped to the grid.
pub fn cell_at(x: f64, y: f64, rect: Rect, cell_w: u32, cell_h: u32, cols: u16, rows: u16) -> (u32, u32) {
    let px = ((x - f64::from(rect.x0)).max(0.0) as u32) / cell_w.max(1);
    let py = ((y - f64::from(rect.y0)).max(0.0) as u32) / cell_h.max(1);
    (px.min(u32::from(cols.max(1)) - 1), py.min(u32::from(rows.max(1)) - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_wheel_modes() {
        let plain = Modes::default();
        assert_eq!(wheel_plan(&plain, false, -1), WheelPlan::History(3));
        assert_eq!(wheel_plan(&plain, false, 2), WheelPlan::History(-6));
        let alt = Modes { alt_screen: true, alternate_scroll: true, ..Modes::default() };
        assert_eq!(wheel_plan(&alt, false, 1), WheelPlan::Arrows { up: false, count: 1 });
        let mouse = Modes { mouse: MouseMode::PressRelease, alt_screen: true, alternate_scroll: true, ..Modes::default() };
        assert_eq!(wheel_plan(&mouse, false, -2), WheelPlan::Mouse { up: true, count: 2 });
        // Shift hands the wheel back to the terminal itself.
        assert_eq!(wheel_plan(&mouse, true, -2), WheelPlan::Arrows { up: true, count: 2 });
        assert_eq!(wheel_plan(&plain, true, 0), WheelPlan::Nothing);
    }

    #[test]
    fn buttons_and_cells() {
        assert_eq!(button_index(0x110), Some(0));
        assert_eq!(button_index(0x112), Some(1));
        assert_eq!(button_index(0x111), Some(2));
        assert_eq!(button_index(0x113), None);
        let r = Rect::new(10, 20, 110, 220);
        assert_eq!(cell_at(10.0, 20.0, r, 10, 20, 10, 10), (0, 0));
        assert_eq!(cell_at(35.0, 61.0, r, 10, 20, 10, 10), (2, 2));
        assert_eq!(cell_at(5000.0, 5000.0, r, 10, 20, 10, 10), (9, 9));
        assert_eq!(cell_at(-5.0, -5.0, r, 10, 20, 10, 10), (0, 0));
    }
}
