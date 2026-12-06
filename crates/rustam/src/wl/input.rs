#[derive(Clone, Copy, Debug, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
}

/// A touchpad's surface px for one wheel step: the compositor's `absolute` of a detent (15), as GTK and VTE take a
/// scroll without detents.
pub const TOUCHPAD_PX_PER_STEP: f64 = 15.0;

#[derive(Clone, Debug)]
pub enum InputEvent {
    KeyboardFocus(bool),
    Modifiers(Modifiers),
    Key {
        raw: u32,
        keysym: u32,
        unshifted: u32,
        base: u32,
        keypad: bool,
        text: Option<String>,
        mods: Modifiers,
        pressed: bool,
        repeat: bool,
    },
    PointerEnter {
        x: f64,
        y: f64,
    },
    PointerLeave,
    PointerMove {
        x: f64,
        y: f64,
    },
    PointerButton {
        x: f64,
        y: f64,
        button: u32,
        pressed: bool,
    },
    /// The wheel or a touchpad's scroll. Steps: a wheel's detents, or a touchpad's surface px over `TOUCHPAD_PX_PER_STEP`
    /// (`wl::window::wheel_steps`); pixels: a touchpad's own surface px, none for a wheel. Every scroll of the window goes as
    /// far for them as the terminal (its rows, `ui::node_host::WheelStep`).
    Wheel {
        x: f64,
        y: f64,
        horizontal_steps: f64,
        vertical_steps: f64,
        horizontal_pixels: f64,
        vertical_pixels: f64,
    },
    /// A touchpad's fingers lifted (`wl_pointer.axis_stop`): the scroll they made ends here. One sideways swipe of them
    /// steps the folder of projects once (`ui::folders::Swipe`).
    WheelStop,
    /// The answer to `Cx::paste`.
    Pasted {
        board: crate::app::Board,
        content: crate::app::Pasted,
    },
    /// The answer to a paste the content named its asker for (`Cx::claim_pastes`): `ticket` is the one it gave, so
    /// the answer goes to whoever asked, not to whoever has the keyboard when it comes.
    PasteAnswer {
        ticket: u64,
        board: crate::app::Board,
        content: crate::app::Pasted,
    },
    /// The picture of a `Cx::copy_image` became the clipboard's (no other copy was asked after its ask).
    ImageCopied,
    /// Text being composed by the input method, drawn at the cursor and not yet sent to the program; `cursor` is the
    /// input method's own caret or marked range, in bytes of `text`. An empty text: there is no preview.
    Preedit { text: String, cursor: Option<(usize, usize)> },
    /// Text the input method finished: it goes to the program as ordinary typing.
    Commit(String),
    /// Files dropped from a drag at this point (window points); the answer to `Content::accepts_drop`.
    Dropped { x: f64, y: f64, content: crate::app::Pasted },
    /// One finger on the touch screen: `id` names it from `Down` to `Up` or `Cancel`; the point is in window points.
    /// `Up` and `Cancel` carry the last point known for this finger; `time_ms` is the compositor's own clock.
    Touch { id: i32, phase: TouchPhase, x: f64, y: f64, time_ms: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    Down,
    Move,
    Up,
    Cancel,
}

/// The fingers now on the screen and the last point of each, in the order they came down. The owner of the
/// "last known point" the end events need; knows nothing of Wayland.
/// The keyboard left the window (the compositor's `leave`, or the seat lost its keyboard): the modifiers it held are let
/// go, and that is said before the focus goes. The window's copy is the one source of Shift and Ctrl for all it holds (a
/// Ctrl+click in the reader or the Chat panel, a Shift+click in a field, the terminal's mouse and its Ctrl hover); the
/// release of a key held while the keyboard went never comes to this window, so without this they stayed held until
/// the next change of a modifier (critic 4, C5).
pub fn keyboard_gone(mods: &mut Modifiers, events: &mut Vec<InputEvent>) {
    *mods = Modifiers::default();
    events.push(InputEvent::Modifiers(*mods));
    events.push(InputEvent::KeyboardFocus(false));
}

#[derive(Default)]
pub struct TouchTable {
    points: Vec<Finger>,
}

struct Finger {
    id: i32,
    x: f64,
    y: f64,
    time_ms: u32,
}

impl TouchTable {
    fn event(id: i32, phase: TouchPhase, x: f64, y: f64, time_ms: u32) -> InputEvent {
        InputEvent::Touch { id, phase, x, y, time_ms }
    }
    /// A finger came down. The same `id` still in the table (an `Up` was lost) is replaced, not doubled.
    pub fn down(&mut self, id: i32, x: f64, y: f64, time_ms: u32) -> InputEvent {
        self.points.retain(|f| f.id != id);
        self.points.push(Finger { id, x, y, time_ms });
        Self::event(id, TouchPhase::Down, x, y, time_ms)
    }
    /// A finger moved; `None` for a finger that is not down.
    pub fn motion(&mut self, id: i32, x: f64, y: f64, time_ms: u32) -> Option<InputEvent> {
        let f = self.points.iter_mut().find(|f| f.id == id)?;
        (f.x, f.y, f.time_ms) = (x, y, time_ms);
        Some(Self::event(id, TouchPhase::Move, x, y, time_ms))
    }
    /// A finger left; `None` for a finger that is not down. Its record is removed.
    pub fn up(&mut self, id: i32, time_ms: u32) -> Option<InputEvent> {
        let at = self.points.iter().position(|f| f.id == id)?;
        let f = self.points.remove(at);
        Some(Self::event(id, TouchPhase::Up, f.x, f.y, time_ms))
    }
    /// The compositor took the whole touch sequence away: one `Cancel` per finger that was down, in the order
    /// they came down, each at its last point and time. The table is empty afterwards.
    pub fn cancel_all(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.points)
            .into_iter()
            .map(|f| Self::event(f.id, TouchPhase::Cancel, f.x, f.y, f.time_ms))
            .collect()
    }
}

#[cfg(test)]
mod touch_tests {
    use super::*;

    fn parts(ev: &InputEvent) -> (i32, TouchPhase, f64, f64, u32) {
        match ev {
            InputEvent::Touch { id, phase, x, y, time_ms } => (*id, *phase, *x, *y, *time_ms),
            other => panic!("not a touch event: {other:?}"),
        }
    }

    #[test]
    fn down_move_up_gives_the_last_known_point_at_the_end() {
        let mut t = TouchTable::default();
        assert_eq!(parts(&t.down(3, 10.0, 20.0, 100)), (3, TouchPhase::Down, 10.0, 20.0, 100));
        let m = t.motion(3, 12.0, 25.0, 116).unwrap();
        assert_eq!(parts(&m), (3, TouchPhase::Move, 12.0, 25.0, 116));
        let u = t.up(3, 130).unwrap();
        assert_eq!(parts(&u), (3, TouchPhase::Up, 12.0, 25.0, 130));
        assert!(t.motion(3, 1.0, 1.0, 140).is_none(), "the record is gone after Up");
        assert!(t.up(3, 150).is_none());
    }

    #[test]
    fn cancel_ends_every_finger_once() {
        let mut t = TouchTable::default();
        t.down(1, 1.0, 2.0, 10);
        t.down(2, 5.0, 6.0, 11);
        t.motion(1, 3.0, 4.0, 12);
        let ev = t.cancel_all();
        let got: Vec<_> = ev.iter().map(parts).collect();
        assert_eq!(
            got,
            vec![(1, TouchPhase::Cancel, 3.0, 4.0, 12), (2, TouchPhase::Cancel, 5.0, 6.0, 11)]
        );
        assert!(t.cancel_all().is_empty());
        assert!(t.up(1, 20).is_none());
    }

    #[test]
    fn an_id_can_be_reused_after_up() {
        let mut t = TouchTable::default();
        t.down(0, 1.0, 1.0, 1);
        t.up(0, 2);
        assert_eq!(parts(&t.down(0, 9.0, 9.0, 3)), (0, TouchPhase::Down, 9.0, 9.0, 3));
        assert_eq!(parts(&t.up(0, 4).unwrap()), (0, TouchPhase::Up, 9.0, 9.0, 4));
    }

    #[test]
    fn two_fingers_are_independent() {
        let mut t = TouchTable::default();
        t.down(0, 1.0, 1.0, 1);
        t.down(1, 7.0, 7.0, 1);
        t.motion(0, 2.0, 2.0, 2);
        assert_eq!(parts(&t.up(1, 3).unwrap()), (1, TouchPhase::Up, 7.0, 7.0, 3));
        assert_eq!(parts(&t.up(0, 4).unwrap()), (0, TouchPhase::Up, 2.0, 2.0, 4));
    }
}
