//! The hub's tray icon with a glow while any session works (owner 07.11, 12.11): the one exception to "an idle hub
//! does not wake up". A translation of the old hub's `tray.rs`, `glow.rs` and `app_icon.rs` without GTK: the bus is
//! `zbus` (`item`), drawing is `tiny-skia` (`glow`, `icon`), the clock is a `calloop` timer owned by `Tray`.
//!
//! The clock lives exactly as long as the state it animates. A moving glow arms ONE one-shot deadline, to the
//! next tick at which `Glow::frame` names another picture, and re-arms it when it fires; a steady glow and the plain
//! icon arm nothing, so with nothing moving the event loop sleeps. A picture is drawn and sent (`NewIcon`) only when
//! the frame number changed.
pub mod glow;
pub mod icon;
pub mod item;
pub mod notify;

use std::{cell::RefCell, path::PathBuf, rc::{Rc, Weak}, time::Instant};

use calloop::{
    LoopHandle, RegistrationToken,
    channel::{self, Event},
    timer::{TimeoutAction, Timer},
};

pub use glow::{Glow, Motion};
pub use icon::{AppState, Picture, strongest};
pub use notify::Notifier;

use glow::until_change;
use icon::{APP_ID, Painter, SIDE};
use item::{Item, ItemConfig};

/// Marks an English text that is shown to the owner and translated later, where the window sends it (`TrayConfig::translate`,
/// `Notifier::translating`). The identity; the catalog test finds the marked literals by the name.
pub const fn tr_key(text: &'static str) -> &'static str { text }

/// What the tray item is called and drawn with.
#[derive(Clone, Debug)]
pub struct TrayConfig {
    /// The item's `Id` property.
    pub id: String,
    /// The item's `Title` property.
    pub title: String,
    /// The plain icon's theme name, shown when nothing runs.
    pub icon_name: String,
    /// A well-known bus name to take; `None`: only the connection's own. A trial build uses its own.
    pub bus_name: Option<String>,
    /// Side of the pictures sent to the panel, px.
    pub side: u32,
    /// The icon drawn over the glow; `None`: the built-in `assets/app-icon-96.png`.
    pub icon_png: Option<PathBuf>,
    /// Turns a tooltip text (its English `tr_key` literal) into the window's language; called on the thread that
    /// sends it. The default keeps the English text.
    pub translate: fn(&'static str) -> String,
}

impl TrayConfig {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            icon_name: APP_ID.to_owned(),
            bus_name: None,
            side: SIDE,
            icon_png: None,
            translate: |text| text.to_owned(),
        }
    }
}

type Sink<'l> = Box<dyn FnMut(Picture, &str) + 'l>;

/// What is on the tray now: the state, when it began, the picture last sent and the deadline of a moving glow.
struct Shown {
    state: AppState,
    since: Instant,
    frame: Option<u32>,
    deadline: Option<RegistrationToken>,
}

/// The clock and the choice of pictures; knows nothing of the bus — pictures go to `sink`.
struct Clock<'l, D> {
    handle: LoopHandle<'l, D>,
    painter: Painter,
    plain: String,
    sink: Sink<'l>,
    shown: Option<Shown>,
    translate: fn(&'static str) -> String,
}

impl<'l, D: 'l> Clock<'l, D> {
    fn new(handle: LoopHandle<'l, D>, painter: Painter, plain: String, sink: Sink<'l>) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self { handle, painter, plain, sink, shown: None, translate: |text| text.to_owned() }))
    }

    /// Send the picture the shown state has at this moment, unless it is the one already sent.
    fn send_frame(&mut self) {
        let Some(shown) = self.shown.as_mut() else { return };
        let frame = shown.state.glow().map_or(0, |glow| glow.frame(shown.since.elapsed()));
        if shown.frame.replace(frame) == Some(frame) {
            return;
        }
        let state = shown.state;
        let picture = self.painter.picture(state, frame, &self.plain);
        let tip = (self.translate)(state.describe());
        (self.sink)(picture, &tip);
    }

    /// How long until the picture of the shown state changes; `None`: it never does, no deadline is needed.
    fn wait(&self) -> Option<std::time::Duration> {
        let shown = self.shown.as_ref()?;
        until_change(&shown.state.glow()?, shown.since.elapsed(), shown.frame?)
    }

    fn disarm(&mut self) {
        if let Some(token) = self.shown.as_mut().and_then(|shown| shown.deadline.take()) {
            self.handle.remove(token);
        }
    }
}

/// Show `state`; the same state again changes nothing.
fn show<'l, D: 'l>(clock: &Rc<RefCell<Clock<'l, D>>>, state: AppState) {
    let mut inner = clock.borrow_mut();
    if inner.shown.as_ref().is_some_and(|shown| shown.state == state) {
        return;
    }
    inner.disarm();
    inner.shown = Some(Shown { state, since: Instant::now(), frame: None, deadline: None });
    inner.send_frame();
    arm(&mut inner, clock);
}

/// Say the shown state again: its tooltip is translated anew (the window's language changed), the picture goes with it.
fn retell<'l, D: 'l>(clock: &Rc<RefCell<Clock<'l, D>>>) {
    let mut inner = clock.borrow_mut();
    if let Some(shown) = inner.shown.as_mut() {
        shown.frame = None;
    }
    inner.send_frame();
}

/// The icon over the glow is made of `png` (`None`: the built-in one) from now on; the shown picture is sent again, the
/// state, the glow and the clock stay as they are.
fn redraw_icon<'l, D: 'l>(clock: &Rc<RefCell<Clock<'l, D>>>, png: Option<&[u8]>) {
    let mut inner = clock.borrow_mut();
    inner.painter = Painter::load_bytes(inner.painter.side(), png);
    if let Some(shown) = inner.shown.as_mut() {
        shown.frame = None;
    }
    inner.send_frame();
}

/// The deadline of a moving glow: it ends with the state (taken off the loop when the next state comes).
fn arm<'l, D: 'l>(inner: &mut Clock<'l, D>, clock: &Rc<RefCell<Clock<'l, D>>>) {
    let Some(wait) = inner.wait() else { return };
    let weak = Rc::downgrade(clock);
    let token = inner.handle.insert_source(Timer::from_duration(wait), move |_, _, _| tick(&weak));
    if let Some(shown) = inner.shown.as_mut() {
        shown.deadline = token.ok();
    }
}

/// The deadline came: send the frame if it changed and ask for the next change, or end.
fn tick<'l, D: 'l>(clock: &Weak<RefCell<Clock<'l, D>>>) -> TimeoutAction {
    let Some(clock) = clock.upgrade() else { return TimeoutAction::Drop };
    let mut inner = clock.borrow_mut();
    inner.send_frame();
    match inner.wait() {
        Some(wait) => TimeoutAction::ToDuration(wait),
        None => {
            if let Some(shown) = inner.shown.as_mut() {
                shown.deadline = None;
            }
            TimeoutAction::Drop
        }
    }
}

/// The tray item and the clock of its glow. Dropping it takes the item off the bus and the clock off the loop.
pub struct Tray<'l, D: 'l> {
    clock: Rc<RefCell<Clock<'l, D>>>,
    handle: LoopHandle<'l, D>,
    activations: RegistrationToken,
}

impl<'l, D: 'l> Tray<'l, D> {
    /// Put the item on the session bus. `on_activate` runs in the loop on a click (`Activate`, `SecondaryActivate`)
    /// with the XDG activation token the panel sent just before it (`ProvideXdgActivationToken`), `None` if none came.
    /// An error means no tray item; the caller prints it and goes on: a desktop without a tray has no tray icon.
    pub fn new(
        handle: &LoopHandle<'l, D>,
        config: TrayConfig,
        mut on_activate: impl FnMut(Option<String>) + 'l,
    ) -> Result<Self, String> {
        let (sender, receiver) = channel::channel();
        let item = Item::new(
            &ItemConfig {
                id: config.id,
                title: config.title,
                icon_name: config.icon_name.clone(),
                bus_name: config.bus_name,
            },
            sender,
        )?;
        let activations = handle
            .insert_source(receiver, move |event, _, _| {
                if let Event::Msg(token) = event {
                    on_activate(token);
                }
            })
            .map_err(|e| e.to_string())?;
        let painter = Painter::load(config.side, config.icon_png.as_deref());
        let clock = Clock::new(handle.clone(), painter, config.icon_name, Box::new(move |p, t| item.show(p, t)));
        clock.borrow_mut().translate = config.translate;
        Ok(Self { clock, handle: handle.clone(), activations })
    }

    /// Show `state` on the tray icon; the same state again changes nothing.
    pub fn set_state(&self, state: AppState) {
        show(&self.clock, state);
    }

    /// The icon drawn over the glow is another picture now (`png`: a PNG file's bytes; `None` or bytes that do not decode:
    /// the built-in one). Only the picture changes: the shown state, its glow and its clock stay, and the picture is sent again.
    pub fn set_icon(&self, png: Option<&[u8]>) {
        redraw_icon(&self.clock, png);
    }

    /// The window's language changed: the shown state's tooltip is told again, in the new language (`translate`).
    pub fn retranslate(&self) {
        retell(&self.clock);
    }
}

impl<D> Drop for Tray<'_, D> {
    fn drop(&mut self) {
        self.handle.remove(self.activations);
        if let Ok(mut clock) = self.clock.try_borrow_mut() {
            clock.disarm();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use calloop::EventLoop;

    use super::*;

    type Sent = Rc<RefCell<Vec<(Picture, String)>>>;

    fn clock<'l>(event_loop: &EventLoop<'l, ()>) -> (Rc<RefCell<Clock<'l, ()>>>, Sent) {
        let sent = Sent::default();
        let log = sent.clone();
        let sink: Sink<'l> = Box::new(move |picture, tip| log.borrow_mut().push((picture, tip.to_owned())));
        (Clock::new(event_loop.handle(), Painter::load(SIDE, None), "plain".into(), sink), sent)
    }

    fn run(event_loop: &mut EventLoop<'_, ()>, span: Duration) {
        let end = Instant::now() + span;
        while Instant::now() < end {
            event_loop.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        }
    }

    fn deadline<D>(clock: &Rc<RefCell<Clock<'_, D>>>) -> Option<bool> {
        clock.borrow().shown.as_ref().map(|shown| shown.deadline.is_some())
    }

    thread_local! { static SHOUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

    #[test]
    fn another_icon_is_sent_at_once_over_the_same_state_and_a_broken_one_is_the_built_in_one() {
        let event_loop = EventLoop::<()>::try_new().unwrap();
        let (clock, sent) = clock(&event_loop);
        show(&clock, AppState::Done);
        let built_in = sent.borrow().last().unwrap().0.clone();
        let mut own = tiny_skia::Pixmap::new(96, 96).unwrap();
        own.fill(tiny_skia::Color::from_rgba8(200, 30, 90, 255));
        redraw_icon(&clock, Some(&own.encode_png().unwrap()));
        assert_eq!(sent.borrow().len(), 2, "the picture goes again with the state unchanged");
        assert_ne!(sent.borrow()[1].0, built_in, "it is the owner's icon");
        assert_eq!(sent.borrow()[1].1, sent.borrow()[0].1, "the tooltip is the same");
        redraw_icon(&clock, Some(b"not a png"));
        assert_eq!(sent.borrow()[2].0, built_in, "a file that does not decode is the built-in icon, not a hole");
        redraw_icon(&clock, None);
        assert_eq!(sent.borrow()[3].0, built_in);
    }

    #[test]
    fn a_new_language_tells_the_tooltip_again() {
        let event_loop = EventLoop::<()>::try_new().unwrap();
        let (clock, sent) = clock(&event_loop);
        clock.borrow_mut().translate = |text| if SHOUT.with(std::cell::Cell::get) { text.to_uppercase() } else { text.to_owned() };
        retell(&clock);
        assert!(sent.borrow().is_empty(), "nothing shown, nothing to tell");
        show(&clock, AppState::Quiet);
        show(&clock, AppState::Quiet);
        assert_eq!(sent.borrow().len(), 1, "the same state again changes nothing");
        SHOUT.with(|c| c.set(true));
        retell(&clock);
        assert_eq!(sent.borrow().last().map(|(_, tip)| tip.as_str()), Some("NOTHING RUNNING"));
        SHOUT.with(|c| c.set(false));
    }

    #[test]
    fn nothing_running_or_steady_light_arms_no_deadline() {
        let mut event_loop = EventLoop::<()>::try_new().unwrap();
        let (clock, sent) = clock(&event_loop);
        show(&clock, AppState::Quiet);
        assert_eq!(deadline(&clock), Some(false));
        assert_eq!(sent.borrow().as_slice(), [(Picture::Name("plain".into()), "Nothing running".to_owned())]);
        show(&clock, AppState::Done);
        assert_eq!(deadline(&clock), Some(false));
        run(&mut event_loop, Duration::from_millis(400));
        // one picture per state, nothing in between: the loop slept
        assert_eq!(sent.borrow().len(), 2);
        assert!(matches!(sent.borrow()[1].0, Picture::Pixels { .. }));
        // no wake-up source is left in the loop: with nothing armed a dispatch waits out its whole timeout
        let start = Instant::now();
        event_loop.dispatch(Some(Duration::from_millis(300)), &mut ()).unwrap();
        assert!(start.elapsed() >= Duration::from_millis(290));
        assert_eq!(sent.borrow().len(), 2);
    }

    #[test]
    fn a_swell_keeps_one_deadline_and_sends_only_changed_frames() {
        let mut event_loop = EventLoop::<()>::try_new().unwrap();
        let (clock, sent) = clock(&event_loop);
        show(&clock, AppState::Working);
        assert_eq!(deadline(&clock), Some(true));
        show(&clock, AppState::Working);
        assert_eq!(sent.borrow().len(), 1, "the same state again changes nothing");
        run(&mut event_loop, Duration::from_millis(1100));
        let count = sent.borrow().len();
        // ten ticks passed; the smooth start holds a picture for a few of them, but the picture does move
        assert!((2..=10).contains(&count), "{count} pictures");
        let pictures = sent.borrow();
        assert!(pictures.windows(2).all(|pair| pair[0].0 != pair[1].0), "a picture was sent twice in a row");
        drop(pictures);
        // the next state takes the deadline off the loop; nothing more arrives
        show(&clock, AppState::Quiet);
        assert_eq!(deadline(&clock), Some(false));
        let after = sent.borrow().len();
        run(&mut event_loop, Duration::from_millis(400));
        assert_eq!(sent.borrow().len(), after);
        // from one moving state to another the clock restarts from the new state's own beginning
        show(&clock, AppState::Attention);
        assert_eq!(deadline(&clock), Some(true));
        show(&clock, AppState::Working);
        assert_eq!(deadline(&clock), Some(true));
    }
}
