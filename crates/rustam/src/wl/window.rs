use std::error::Error;
use std::time::{Duration, Instant};
use std::cell::RefCell;
use std::rc::Rc;
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;

use calloop::EventLoop;
use calloop::signals::{Signal, Signals};
use smithay_client_toolkit::activation::{ActivationHandler, ActivationState, RequestData};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, FrameCallbackData};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::LoopHandle;
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::csd_frame::WindowState;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Modifiers, RawModifiers};
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    Shape, WpCursorShapeDeviceV1,
};
use smithay_client_toolkit::seat::pointer::cursor_shape::CursorShapeManager;
use smithay_client_toolkit::seat::pointer::{CursorIcon, PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::touch::TouchHandler;
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::reexports::csd_frame::{DecorationsFrame, FrameAction, FrameClick, ResizeEdge};
use smithay_client_toolkit::reexports::protocols::xdg::shell::client::xdg_toplevel::ResizeEdge as XdgResizeEdge;
use smithay_client_toolkit::seat::pointer::PointerData;
use smithay_client_toolkit::shell::xdg::{XdgShell, XdgSurface};
use smithay_client_toolkit::shell::xdg::fallback_frame::FallbackFrame;
use smithay_client_toolkit::shell::xdg::window::{
    DecorationMode, Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::subcompositor::SubcompositorState;
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface, wl_touch};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_cursor::CursorTheme;
use rustam_tree::Cursor;
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1;
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_v1::WpAlphaModifierV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{
    self, WpFractionalScaleV1,
};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exported_v2::{self, ZxdgExportedV2};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exporter_v2::ZxdgExporterV2;

use smithay_client_toolkit::data_device_manager::WritePipe;
use smithay_client_toolkit::data_device_manager::data_device::DataDeviceHandler;
use smithay_client_toolkit::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use smithay_client_toolkit::data_device_manager::data_source::DataSourceHandler;
use smithay_client_toolkit::primary_selection::device::PrimarySelectionDeviceHandler;
use smithay_client_toolkit::primary_selection::selection::PrimarySelectionSourceHandler;
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1;
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1;

use super::clipboard::{self, Clipboard, Target};
use super::clock::Clock;
use super::input::{InputEvent, Modifiers as InputMods, TouchTable, keyboard_gone};
use super::text_input::TextInput;
use crate::app::{Canvas, Content, Cx, HandOverAsk, PasteAsk, Pasted, Rect, Size, device_size};
use super::present::{Chain, Frame, NoBuffer, ShmBuffer};

struct Plain;
impl<I: Proxy> Dispatch2<I, Win> for Plain {
    fn event(&self, _: &mut Win, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<Win>) {}
}
/// The handle of the exported window goes to the content (`Content::exported`).
struct Exported;
impl Dispatch2<ZxdgExportedV2, Win> for Exported {
    fn event(&self, win: &mut Win, _: &ZxdgExportedV2, event: zxdg_exported_v2::Event, _: &Connection, _: &QueueHandle<Win>) {
        if let zxdg_exported_v2::Event::Handle { handle } = event { win.content.exported(&handle); }
    }
}
struct Fractional;
impl Dispatch2<WpFractionalScaleV1, Win> for Fractional {
    fn event(
        &self,
        win: &mut Win,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<Win>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && scale > 0
            && win.scale120 != scale
        {
            win.set_scale120(scale);
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Stats {
    pub commits: u64,
    pub frames: u64,
    pub ticks: u64,
    /// The passes in which the exact-time slot came (`Content::timer` was called).
    pub timers: u64,
    pub damage_pixels: u64,
    /// The pixels the content drew (the damage less what a shift of drawn pixels made right, `Cx::shift`).
    pub painted_pixels: u64,
    /// Bytes copied into the shm buffers from the one shown (`present::Frame::present_bytes`).
    pub present_bytes: u64,
    /// The most shm buffers one chain made (`present::Chain::buffers`).
    pub buffers: u64,
    /// Bytes a buffer lacked outside its commit's damage (`present::Frame::stale_outside_bytes`).
    pub stale_outside_bytes: u64,
}
#[derive(Clone, Copy, Default)]
struct States {
    suspended: bool,
    /// The window is the one in front (xdg-toplevel `activated`): what the content hears by `Content::front`.
    activated: bool,
    maximized: bool,
    fullscreen: bool,
}
impl States {
    fn from_flags(f: WindowState) -> Self {
        Self {
            suspended: f.contains(WindowState::SUSPENDED),
            activated: f.contains(WindowState::ACTIVATED),
            maximized: f.contains(WindowState::MAXIMIZED),
            fullscreen: f.contains(WindowState::FULLSCREEN),
        }
    }
}

pub struct Win {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    compositor: CompositorState,
    shm: Shm,
    /// The frame the window draws itself where the compositor draws none (`configure`, `draw_frame`): subsurfaces of the
    /// window's surface, so it is declared before `window` and goes first. `None` until the compositor says the
    /// decorations are the client's, and for ever when the compositor has no `wl_subcompositor`.
    frame: Option<FallbackFrame<Win>>,
    /// The subcompositor the frame needs; taken away when the frame could not be made, so that is tried once.
    subcompositor: Option<Arc<SubcompositorState>>,
    /// `--client-decorations`: every configure counts as "the decorations are the client's" (a test of the frame on a
    /// compositor that decorates the window itself).
    client_decorations: bool,
    /// The last configure left the window with its own frame around the content (the owner of "the frame is shown").
    framed: bool,
    /// The pointer image the frame asked for last, since the pointer came onto it (`None`: nothing given yet).
    frame_shape: Option<Shape>,
    window: Window,
    viewport: Option<WpViewport>,
    _fractional: Option<WpFractionalScaleV1>,
    /// The window's opacity given to the compositor (`set_opacity`); destroyed in `leave` before the surface goes.
    alpha: Option<WpAlphaModifierSurfaceV1>,
    /// The picture and its shm buffers for the size the window has now (`present::Chain`); `None` before the first configure.
    chain: Option<Chain<ShmBuffer>>,
    text: Rc<RefCell<crate::fonts::Fonts>>,
    qh: QueueHandle<Win>,
    loop_handle: LoopHandle<'static, Win>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    /// The shape global is only used to choose the pointer image owner when the seat gains a pointer.
    cursor_shape: Option<CursorShapeManager>,
    pointer_image: PointerImage,
    theme_warning_logged: bool,
    /// The serial of the pointer's enter: `set_cursor` and `set_shape` name it. `None` while the pointer is elsewhere.
    pointer_serial: Option<u32>,
    pointer_look: PointerLook,
    touch: Option<wl_touch::WlTouch>,
    /// The fingers on the screen and their last points (for the end events).
    touches: TouchTable,
    clipboard: Clipboard,
    pub(super) text_input: TextInput,
    /// The last answer given to the compositor for the drag in progress (`None`: not answered yet).
    drag_answer: Option<bool>,
    mods: InputMods,
    layouts: super::keys::Layouts,
    /// The keys the compose state took: not the window's (`keys::Composing`).
    composing: super::keys::Composing,
    events: Vec<InputEvent>,
    logical: Size,
    scale120: u32,
    states: States,
    /// What the content was last told of `States::activated` (`None`: nothing yet).
    front_told: Option<bool>,
    activation: Option<ActivationState>,
    configured: bool,
    rebuild: bool,
    /// Damage not yet committed, kept merged and bounded (`app::merge_damage`): it waits while the window is suspended
    /// or a commit waits for its frame signal.
    pending: Vec<Rect>,
    /// The pixels of a region move a distance in the next commit's buffer before its damage is drawn (`Cx::shift`), the
    /// shifts of the passes since the last commit added up; `pending` holds what the move drags along stale.
    moved: Option<(Rect, i32)>,
    /// Also the owner of "a commit waits for its frame signal" (`Clock::awaiting_frame`).
    clock: Clock,
    timer: Option<Instant>,
    content: Box<dyn Content>,
    exit: bool,
    /// The launch that asked the window to hand over to another build (`Cx::hand_over`), and the activation token the
    /// compositor gave for the new window once it came. It is the owner of "the window leaves for a hand-over": `leave`
    /// takes it and runs the hand-over (`takeover::hand_over`).
    hand_over: Option<(HandOverAsk, Option<String>)>,
    /// The marks of a window that was started to take over from another build (`--take-over`): the owner of "ready" and
    /// of "the window made itself the installed build" (`takeover::Child`). `None` in every other start.
    take_over: Option<crate::takeover::Child>,
    error: Option<String>,
    stats: Stats,
}

impl Win {
    /// The bus gave this window its name (`claim_queued`'s `on_acquired`): the window that took over is the owner now.
    pub fn name_acquired(&mut self) {
        if let Some(child) = &mut self.take_over { child.name_acquired(); }
    }
    /// What a window that takes over tells the window it replaces, after the pass has drawn and flushed: the first frame
    /// is committed to the compositor, and the content says it is ready. Both facts arrive as events that already wake the
    /// loop and end in a pass, so this is asked after every pass and nothing is polled.
    /// `acted`: the pass just drawn handled a key, a click or the wheel (the user used the window: one half of "the build
    /// on trial is confirmed", `takeover::Child`; the other is the content's `settled`).
    fn take_over_progress(&mut self, acted: bool) {
        let Some(child) = &mut self.take_over else { return };
        if self.stats.commits > 0 { child.frame_drawn(); }
        if child.waits_for_content() && self.content.ready() { child.content_ready(); }
        // Every session answered and none could be attached: "ready" can never come (`Child::never_ready`).
        if child.waits_for_content() && self.content.settled() && !self.content.ready() { child.never_ready(); }
        if acted { child.acted(); }
        if self.content.settled() { child.settled(); }
    }
    fn set_scale120(&mut self, scale: u32) {
        if self.scale120 == scale { return; }
        self.scale120 = scale;
        self.rebuild = true;
        if let Some(frame) = &mut self.frame {
            frame.set_scaling_factor(frame_scale(scale));
        }
        if matches!(self.pointer_image, PointerImage::Theme(_))
            && let Some(look @ Shown::Shape(_)) = self.pointer_look.shown
        {
            self.show_pointer(look);
        }
    }
    /// Ask the compositor to raise the window with a token from another launch. Without the global there is
    /// nothing to ask: the compositor decides who may take the focus.
    fn raise(&self, token: String) {
        if let Some(activation) = &self.activation {
            activation.activate::<Win>(self.window.wl_surface(), token);
        }
    }
    /// The window was asked to hand over: it asks the compositor for a token the new window takes the focus with, and leaves
    /// when `new_token` brings it (the protocol always answers with `done`: no timer here). Without the global it leaves
    /// at once, with no token. A second ask while the first waits is refused: the first is under way.
    fn begin_hand_over(&mut self, ask: HandOverAsk) {
        if self.hand_over.is_some() {
            if let Some(answer) = ask.answer { answer.give(Err("a hand-over is already under way".into())); }
            return;
        }
        self.hand_over = Some((ask, None));
        let Some(activation) = &self.activation else {
            self.exit = true;
            return;
        };
        let seat_and_serial = self.seat_state.seats().next().zip(self.clipboard.last_serial());
        activation.request_token(&self.qh, RequestData {
            app_id: Some("rustam".into()),
            seat_and_serial,
            surface: Some(self.window.wl_surface().clone()),
            udata: (),
        });
    }
    fn size_px(&self) -> Size {
        device_size(self.logical, self.scale120)
    }
    fn bounds(&self) -> Rect {
        Rect::full(self.size_px())
    }
    fn rebuild_if_needed(&mut self, now: Instant) -> Result<(), Box<dyn Error>> {
        if !self.configured || !self.rebuild {
            return Ok(());
        }
        let size = self.size_px();
        let began = crate::timing::on().then(Instant::now);
        self.chain =
            Some(Chain::new(size).ok_or("cannot allocate the window picture")?);
        if let Some(began) = began { crate::timing::mark(format_args!("configure {}x{}: picture {:.2} ms", size.w, size.h, began.elapsed().as_secs_f64() * 1000.0)); }
        let mut cx = Cx::with_text(self.text.clone(), self.scale120, now);
        if !self.states.maximized && !self.states.fullscreen {
            self.content.floating_size(self.logical, &mut cx);
        }
        self.content.resize(self.logical, self.scale120, &mut cx);
        self.apply_cx(&mut cx);
        self.pending.clear();
        self.pending.push(self.bounds());
        self.moved = None;
        self.rebuild = false;
        Ok(())
    }
    fn apply_cx(&mut self, cx: &mut Cx) {
        if let Some((region, dy)) = cx.take_shift() {
            let (pending, moved) = shift_pending(std::mem::take(&mut self.pending), self.moved, region, dy, self.bounds());
            self.pending = pending;
            self.moved = moved;
        }
        let marks = cx.take_marks(self.bounds());
        if !marks.is_empty() {
            let pending = std::mem::take(&mut self.pending);
            self.pending = crate::app::merge_damage(pending.into_iter().chain(marks), self.bounds());
        }
        tick_slot(&mut self.clock, self.content.ticks(), cx.take_deadline());
        let asked = cx.take_timer();
        self.timer = timer_slot(self.timer, self.content.dues(), asked);
        if cx.take_quit() {
            self.exit = true;
        }
        if let Some(ask) = cx.take_hand_over() {
            self.begin_hand_over(ask);
        }
        // Texts and pictures in the order they were asked: the clipboard decides which ask is the latest.
        for ask in cx.take_copy_asks() {
            if self.clipboard.ask(ask, &self.qh) { self.events.push(InputEvent::ImageCopied); }
        }
        if let Some(area) = cx.take_ime() {
            self.text_input.want(area.map(|a| a.rect));
            let mut out = Vec::new();
            self.text_input.sync(&mut out);
            self.events.extend(out);
        }
        if let Some(cursor) = cx.take_cursor() {
            self.pointer_look.want(cursor);
        }
        if let Some(area) = cx.take_hide_pointer() {
            self.pointer_look.hide_over(area, self.scale120);
        }
        if let Some(size) = cx.take_resize() {
            let size = Size { w: size.w.max(MIN_SIZE.0), h: size.h.max(MIN_SIZE.1) };
            if size != self.logical && !self.states.maximized && !self.states.fullscreen {
                self.logical = size;
                self.place_frame(size, self.framed);
                self.rebuild = true;
            }
        }
        if self.pointer_image.mode() != PointerMode::None
            && let Some(look) = self.pointer_look.settle()
        {
            self.show_pointer(look);
        }
        let (pastes, picture_pastes) = cx.take_paste_asks();
        for ask in pastes {
            if let Some(content) = self.clipboard.paste(ask, &self.loop_handle) {
                self.deliver(ask, content);
            }
        }
        for ask in picture_pastes {
            if let Some(content) = self.clipboard.paste_picture(ask, &self.loop_handle) {
                self.deliver(ask, content);
            }
        }
    }
    /// Give the compositor the pointer's image: a shape by name, or none (hidden).
    fn show_pointer(&self, look: Shown) {
        let (Some(pointer), Some(serial)) = (&self.pointer, self.pointer_serial) else { return };
        match self.pointer_image.mode().request(look) {
            PointerRequest::Shape(shape) => {
                if let PointerImage::Shape(device) = &self.pointer_image { device.set_shape(serial, shape); }
            }
            PointerRequest::Theme(shape) => {
                if let PointerImage::Theme(theme) = &self.pointer_image {
                    theme.borrow_mut().show(pointer, serial, shape, cursor_scale(self.scale120));
                }
            }
            PointerRequest::Hide => pointer.set_cursor(serial, None, 0, 0),
            PointerRequest::None => {}
        }
    }
    /// The answer to a paste: an event for the content, delivered in this or the next pass of `process`. A paste whose
    /// asker the content named (`Cx::claim_pastes`) is answered with its ticket.
    pub(super) fn deliver(&mut self, ask: PasteAsk, content: Pasted) {
        let PasteAsk { board, ticket } = ask;
        self.events.push(if ticket == 0 { InputEvent::Pasted { board, content } } else { InputEvent::PasteAnswer { ticket, board, content } });
    }
    /// A drop read from its pipe, or a paste: the event for the content at the point it was made.
    pub(super) fn deliver_to(&mut self, target: Target, content: Pasted) {
        match target {
            Target::Board(ask) => self.deliver(ask, content),
            Target::Drop { x, y } => self.events.push(InputEvent::Dropped { x, y, content }),
        }
    }
    /// Events made outside the content's own calls (the input method); delivered in this or the next pass.
    pub(super) fn push_events(&mut self, events: Vec<InputEvent>) {
        self.events.extend(events);
    }
    /// One pass after a wake-up of the loop. The clock is read once here: the resize, the wake-up, the events, the time
    /// that came and the frame tick of this pass all get the same "now" (`Cx::now`, and the `now` of `timer`/`tick`).
    fn process(&mut self) -> Result<(), Box<dyn Error>> {
        let now = crate::clock::now();
        self.rebuild_if_needed(now)?;
        let mut cx = Cx::with_text(self.text.clone(), self.scale120, now);
        self.content.wake(&mut cx);
        // The hand-over came to this window (the bus gave it the name after its `R`, or `R` after the name): told once.
        if self.take_over.as_mut().is_some_and(crate::takeover::Child::take_arrived) { self.content.took_over(&mut cx); }
        // Whether the window is in front, once per change of the compositor's word (`configure`). Nothing is told before
        // the window was first activated: the first configure of a new window says "not activated" before the activation
        // comes (critic p-perm-crit B2: a notification flashed at every start while a session waited).
        if self.configured && (self.states.activated || self.front_told.is_some()) && self.front_told != Some(self.states.activated) {
            self.front_told = Some(self.states.activated);
            self.content.front(self.states.activated);
        }
        self.flush_events(&mut cx);
        if self.timer.is_some_and(|at| at <= now) {
            self.timer = None;
            self.stats.timers += 1;
            let mut cx = Cx::with_text(self.text.clone(), self.scale120, now);
            self.content.timer(now, &mut cx);
            self.flush_events(&mut cx);
        }
        if self.clock.take_due(now) {
            self.stats.ticks += 1;
            let mut cx = Cx::with_text(self.text.clone(), self.scale120, now);
            self.content.tick(now, &mut cx);
            self.flush_events(&mut cx);
        }
        // The frame is drawn before the window's own commit so that one commit shows both; a frame that needs the parent's
        // commit (its parts are synchronised with it) and finds none made in this pass gets a bare one.
        let sync = self.draw_frame();
        let commits = self.stats.commits;
        self.render()?;
        if sync && self.stats.commits == commits {
            self.window.commit();
        }
        Ok(())
    }
    /// The compositor's word on the decorations came: the frame is made once when they are the client's (`want`), shown and
    /// given the window's state and abilities; when the server draws them, a frame that exists is hidden. `true`: the
    /// window has its frame now.
    fn update_frame(&mut self, want: bool, c: &WindowConfigure) -> bool {
        if !want {
            if let Some(frame) = &mut self.frame {
                frame.set_hidden(true);
            }
            return false;
        }
        if self.frame.is_none()
            && let Some(subcompositor) = &self.subcompositor
        {
            match FallbackFrame::new(&self.window, &self.shm, subcompositor.clone(), self.qh.clone()) {
                Ok(mut frame) => {
                    frame.set_title("rustam");
                    frame.set_scaling_factor(frame_scale(self.scale120));
                    self.frame = Some(frame);
                }
                Err(e) => {
                    eprintln!("rustam: the window's own frame could not be made: {e}");
                    self.subcompositor = None;
                }
            }
        }
        let Some(frame) = &mut self.frame else { return false };
        frame.set_hidden(false);
        frame.update_state(c.state);
        frame.update_wm_capabilities(c.capabilities);
        true
    }
    /// The frame and the window's geometry for the content of `size`: the geometry is the content with the frame around it
    /// (the frame's parts lie outside the content's surface), the window's smallest size counts the frame too. A change
    /// of "framed" gives a new picture, so a commit carries the new geometry.
    fn place_frame(&mut self, size: Size, framed: bool) {
        let geometry = match &mut self.frame {
            Some(frame) if framed => {
                let (w, h) = (NonZeroU32::new(size.w).unwrap_or(NonZeroU32::MIN), NonZeroU32::new(size.h).unwrap_or(NonZeroU32::MIN));
                frame.resize(w, h);
                let (x, y) = frame.location();
                let (ow, oh) = frame.add_borders(size.w, size.h);
                Some((x, y, ow, oh))
            }
            // a frame that was shown and is hidden: the geometry is the content's again
            Some(_) => Some((0, 0, size.w, size.h)),
            None => None,
        };
        if let Some((x, y, w, h)) = geometry {
            self.window.xdg_surface().set_window_geometry(x, y, w as i32, h as i32);
        }
        if framed != self.framed {
            self.framed = framed;
            let least = match &self.frame {
                Some(frame) if framed => frame.add_borders(MIN_SIZE.0, MIN_SIZE.1),
                _ => MIN_SIZE,
            };
            self.window.set_min_size(Some(least));
            self.rebuild = true;
        }
    }
    /// Draw the frame if the compositor's word, the size, the window's state or the pointer over a button made it stale.
    /// `true`: the frame's parts wait for the parent surface's next commit.
    fn draw_frame(&mut self) -> bool {
        match &mut self.frame {
            Some(frame) if !frame.is_hidden() && frame.is_dirty() => frame.draw(),
            _ => false,
        }
    }
    /// What the pointer did on a surface that is not the window's: the frame's parts. The frame names the pointer's image
    /// and the action a click on it means.
    fn frame_pointer(&mut self, pointer: &wl_pointer::WlPointer, event: &PointerEvent) {
        let Some(frame) = self.frame.as_mut() else { return };
        let (x, y) = event.position;
        let moved = |frame: &mut FallbackFrame<Win>, at: Duration| frame.click_point_moved(at, &event.surface.id(), x, y);
        let icon = match event.kind {
            PointerEventKind::Enter { serial } => {
                self.pointer_serial = Some(serial);
                // the image is undefined since the enter: it is given again whatever it was
                self.frame_shape = None;
                moved(frame, Duration::ZERO)
            }
            PointerEventKind::Motion { time } => moved(frame, Duration::from_millis(u64::from(time))),
            PointerEventKind::Leave { .. } => {
                self.pointer_serial = None;
                self.frame_shape = None;
                frame.click_point_left();
                None
            }
            PointerEventKind::Press { button, serial, time } | PointerEventKind::Release { button, serial, time } => {
                let click = match button {
                    BTN_LEFT => FrameClick::Normal,
                    BTN_RIGHT => FrameClick::Alternate,
                    _ => return,
                };
                let pressed = matches!(event.kind, PointerEventKind::Press { .. });
                if let Some(action) = frame.on_click(Duration::from_millis(u64::from(time)), click, pressed) {
                    self.frame_action(pointer, serial, action);
                }
                None
            }
            PointerEventKind::Axis { .. } => None,
        };
        if let Some(shape) = icon.map(frame_shape)
            && self.frame_shape != Some(shape)
        {
            self.frame_shape = Some(shape);
            self.show_pointer(Shown::Shape(shape));
        }
    }
    /// What a click on the frame means: the window is moved, resized, closed, minimised or maximised.
    fn frame_action(&mut self, pointer: &wl_pointer::WlPointer, serial: u32, action: FrameAction) {
        let Some(data) = pointer.data::<PointerData<()>>() else { return };
        let seat = data.seat();
        match action {
            // the one door out of the loop, as `request_close` and Ctrl+Q
            FrameAction::Close => self.exit = true,
            FrameAction::Minimize => self.window.set_minimized(),
            FrameAction::Maximize => self.window.set_maximized(),
            FrameAction::UnMaximize => self.window.unset_maximized(),
            FrameAction::ShowMenu(x, y) => self.window.show_window_menu(seat, serial, (x, y)),
            FrameAction::Resize(edge) => {
                if let Some(edge) = xdg_edge(edge) {
                    self.window.resize(seat, serial, edge);
                }
            }
            FrameAction::Move => self.window.move_(seat, serial),
            _ => {}
        }
    }
    /// Hand the queued events to the content and apply what it asked for. A paste answered at once (own text)
    /// queues its event while the previous ones are handled, so go on until the queue is empty.
    fn flush_events(&mut self, cx: &mut Cx) {
        loop {
            for ev in std::mem::take(&mut self.events) {
                self.content.event(ev, cx);
            }
            self.apply_cx(cx);
            if self.events.is_empty() {
                break;
            }
        }
    }
    fn render(&mut self) -> Result<(), Box<dyn Error>> {
        if !self.configured
            || self.states.suspended
            || self.clock.awaiting_frame()
            || self.pending.is_empty()
        {
            return Ok(());
        }
        let rects = crate::app::merge_damage(std::mem::take(&mut self.pending), self.bounds());
        if rects.is_empty() {
            return Ok(());
        }
        let chain = self.chain.as_mut().ok_or("missing window picture")?;
        // The chain hands out a free buffer, caught up from the one shown for what it lacks outside the damage; the
        // content draws the damage straight into it, and Wayland receives the same rectangles.
        let frame = match chain.begin(&self.shm, &rects, self.moved) {
            Ok(frame) => frame,
            Err(e) => {
                // No buffer this time (all held by the compositor, or none could be made): nothing is drawn, the
                // damage goes back to the pending set and the next pass draws it. A release of a buffer wakes the loop.
                if let NoBuffer::Create(why) = &e {
                    eprintln!("rustam: SHM buffer: {why}");
                }
                self.pending = keep_damage(std::mem::take(&mut self.pending), rects, self.bounds());
                return Ok(());
            }
        };
        let Frame { target, index: idx, damage: rects, shown, present_bytes, stale_outside_bytes } = frame;
        self.moved = None;
        let began = crate::timing::on().then(|| (Instant::now(), crate::timing::cpu_ms()));
        let mut text = self.text.borrow_mut();
        // What the engine made before this draw (the layouts' measures) is not the draw's.
        if began.is_some() { text.take_made(); }
        self.content.draw(&mut Canvas::new(target, &mut text, self.scale120), &rects);
        let made = text.take_made();
        drop(text);
        if let Some((began, cpu)) = began {
            // A draw of one rectangle names it, so a drawing that keeps coming can be told by its place.
            let only = match rects.as_slice() { [r] => format!(" at {},{} {}x{}", r.x0, r.y0, r.width(), r.height()), _ => String::new() };
            crate::timing::mark(format_args!("draw {:.2} ms, cpu {:.2} ms, {} px{only}, shaped {} drawn {}", began.elapsed().as_secs_f64() * 1000.0, crate::timing::cpu_ms() - cpu, rects.iter().map(|r| r.area()).sum::<u64>(), made.shaped, made.drawn));
        }
        self.stats.present_bytes += present_bytes;
        self.stats.stale_outside_bytes += stale_outside_bytes;
        let surface = self.window.wl_surface();
        if let Some(v) = &self.viewport {
            surface.set_buffer_scale(1);
            v.set_destination(self.logical.w as i32, self.logical.h as i32);
        } else {
            surface.set_buffer_scale((self.scale120 / 120).max(1) as i32);
        }
        chain.buffer(idx).buffer()
            .attach_to(surface)
            .map_err(|e| format!("SHM attach: {e}"))?;
        self.stats.painted_pixels += rects.iter().map(|r| r.area()).sum::<u64>();
        for r in &shown {
            surface.damage_buffer(r.x0, r.y0, r.width(), r.height());
            self.stats.damage_pixels += r.area();
        }
        surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        self.window.commit();
        chain.finish(idx, &shown);
        self.stats.buffers = self.stats.buffers.max(chain.buffers() as u64);
        self.clock.on_commit();
        self.stats.commits += 1;
        Ok(())
    }
    fn push_key(&mut self, event: KeyEvent, pressed: bool, repeat: bool) {
        let keysym = event.keysym.raw();
        let mut text = event.utf8;
        if !self.composing.passes(event.raw_code, keysym, &mut text, pressed, repeat) {
            return;
        }
        let (unshifted, base) = self.layouts.levels(event.raw_code);
        self.events.push(InputEvent::Key {
            raw: event.raw_code,
            keysym,
            unshifted,
            base,
            keypad: super::keys::keypad_keysym(keysym),
            text,
            mods: self.mods,
            pressed,
            repeat,
        });
    }
}

/// The image the window gives the pointer: a shape by name or none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Shape(Shape),
    Hidden,
}
/// The shape the tree names, as the old hub's GTK widgets show it: the arrow (`default`) by default, the text bar
/// (`text`) over GTK's entries and text views, `col-resize` / `row-resize` over a `GtkPaned`'s handle, the hand
/// (`pointer`) where the tree says so.
fn shown_for(cursor: Cursor) -> Shown {
    match cursor {
        Cursor::Arrow => Shown::Shape(Shape::Default),
        Cursor::Hand => Shown::Shape(Shape::Pointer),
        Cursor::Text => Shown::Shape(Shape::Text),
        Cursor::ResizeHorizontal => Shown::Shape(Shape::ColResize),
        Cursor::ResizeVertical => Shown::Shape(Shape::RowResize),
        Cursor::Hidden => Shown::Hidden,
    }
}

fn cursor_icon(shape: Shape) -> CursorIcon {
    match shape {
        Shape::Default => CursorIcon::Default,
        Shape::Pointer => CursorIcon::Pointer,
        Shape::Text => CursorIcon::Text,
        Shape::ColResize => CursorIcon::ColResize,
        Shape::RowResize => CursorIcon::RowResize,
        Shape::NResize => CursorIcon::NResize,
        Shape::NeResize => CursorIcon::NeResize,
        Shape::EResize => CursorIcon::EResize,
        Shape::SeResize => CursorIcon::SeResize,
        Shape::SResize => CursorIcon::SResize,
        Shape::SwResize => CursorIcon::SwResize,
        Shape::WResize => CursorIcon::WResize,
        Shape::NwResize => CursorIcon::NwResize,
        _ => unreachable!("the tree and the frame only ask for the arrow, the hand, the text bar and the resize shapes"),
    }
}

/// The left and the right button of a pointer (linux input codes).
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
/// The frame's pointer image (the frame names a cursor icon: the arrow over the bar, a resize arrow over an edge) as the
/// shape the window gives the compositor.
fn frame_shape(icon: CursorIcon) -> Shape {
    match icon {
        CursorIcon::NResize => Shape::NResize,
        CursorIcon::NeResize => Shape::NeResize,
        CursorIcon::EResize => Shape::EResize,
        CursorIcon::SeResize => Shape::SeResize,
        CursorIcon::SResize => Shape::SResize,
        CursorIcon::SwResize => Shape::SwResize,
        CursorIcon::WResize => Shape::WResize,
        CursorIcon::NwResize => Shape::NwResize,
        _ => Shape::Default,
    }
}
/// The frame's scale: its parts take a whole one (the fractional scale rounds up).
fn frame_scale(scale120: u32) -> f64 {
    f64::from(scale120.div_ceil(120).max(1))
}
/// The edge `xdg_toplevel.resize` takes for the one the frame named; none for "no edge".
fn xdg_edge(edge: ResizeEdge) -> Option<XdgResizeEdge> {
    Some(match edge {
        ResizeEdge::Top => XdgResizeEdge::Top,
        ResizeEdge::Bottom => XdgResizeEdge::Bottom,
        ResizeEdge::Left => XdgResizeEdge::Left,
        ResizeEdge::TopLeft => XdgResizeEdge::TopLeft,
        ResizeEdge::BottomLeft => XdgResizeEdge::BottomLeft,
        ResizeEdge::Right => XdgResizeEdge::Right,
        ResizeEdge::TopRight => XdgResizeEdge::TopRight,
        ResizeEdge::BottomRight => XdgResizeEdge::BottomRight,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointerMode { Shape, Theme, None }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointerRequest { Shape(Shape), Theme(Shape), Hide, None }
impl PointerMode {
    fn choose(shape_protocol: bool, theme_loaded: bool) -> Self {
        if shape_protocol { Self::Shape } else if theme_loaded { Self::Theme } else { Self::None }
    }
    fn request(self, look: Shown) -> PointerRequest {
        match (self, look) {
            (Self::Shape, Shown::Shape(shape)) => PointerRequest::Shape(shape),
            (Self::Theme, Shown::Shape(shape)) => PointerRequest::Theme(shape),
            (Self::Shape | Self::Theme, Shown::Hidden) => PointerRequest::Hide,
            (Self::None, _) => PointerRequest::None,
        }
    }
}

fn cursor_scale(scale120: u32) -> i32 {
    scale120.div_ceil(120).max(1) as i32
}

enum PointerImage {
    Shape(WpCursorShapeDeviceV1),
    Theme(RefCell<ThemeCursor>),
    None,
}
impl PointerImage {
    fn mode(&self) -> PointerMode {
        match self {
            Self::Shape(_) => PointerMode::Shape,
            Self::Theme(_) => PointerMode::Theme,
            Self::None => PointerMode::None,
        }
    }
    fn destroy(self) {
        match self {
            Self::Shape(device) => device.destroy(),
            Self::Theme(_) => {},
            Self::None => {}
        }
    }
}

struct ThemeCursor {
    conn: Connection,
    shm: wl_shm::WlShm,
    surface: wl_surface::WlSurface,
    name: String,
    size: u32,
    themes: HashMap<i32, CursorTheme>,
}
impl ThemeCursor {
    fn new(conn: &Connection, shm: &Shm, compositor: &CompositorState, qh: &QueueHandle<Win>) -> Result<Self, String> {
        // Match SCTK's ThemeSpec::System defaults, then multiply the base size for each output scale.
        let name = std::env::var("XCURSOR_THEME").ok().unwrap_or_else(|| "default".into());
        let size = std::env::var("XCURSOR_SIZE").ok().and_then(|s| s.parse().ok()).unwrap_or(24);
        let mut theme = CursorTheme::load_from_name(conn, shm.wl_shm().clone(), &name, size)
            .map_err(|e| format!("cannot load cursor theme: {e}"))?;
        for shape in [Shape::Default, Shape::Pointer, Shape::Text, Shape::ColResize, Shape::RowResize] {
            let icon = cursor_icon(shape);
            if std::iter::once(icon.name()).chain(icon.alt_names().iter().copied()).all(|name| theme.get_cursor(name).is_none()) {
                return Err(format!("cursor theme lacks {}", icon.name()));
            }
        }
        let surface = compositor.create_surface(qh);
        Ok(Self { conn: conn.clone(), shm: shm.wl_shm().clone(), surface, name, size, themes: HashMap::from([(1, theme)]) })
    }
    fn show(&mut self, pointer: &wl_pointer::WlPointer, serial: u32, shape: Shape, scale: i32) {
        if !self.themes.contains_key(&scale) {
            let Ok(theme) = CursorTheme::load_from_name(&self.conn, self.shm.clone(), &self.name, self.size.saturating_mul(scale as u32)) else { return };
            self.themes.insert(scale, theme);
        }
        let icon = cursor_icon(shape);
        let theme = self.themes.get_mut(&scale).expect("cursor theme at the current scale");
        let image = std::iter::once(icon.name()).chain(icon.alt_names().iter().copied())
            .find_map(|name| theme.get_cursor(name).map(|cursor| cursor[0].clone()));
        let Some(image) = image else { return };
        let (width, height) = image.dimensions();
        let (hot_x, hot_y) = image.hotspot();
        self.surface.set_buffer_scale(scale);
        self.surface.attach(Some(&image), 0, 0);
        if self.surface.version() >= 4 {
            self.surface.damage_buffer(0, 0, width as i32, height as i32);
        } else {
            self.surface.damage(0, 0, width as i32 / scale, height as i32 / scale);
        }
        self.surface.commit();
        pointer.set_cursor(serial, Some(&self.surface), hot_x as i32 / scale, hot_y as i32 / scale);
    }
}
impl Drop for ThemeCursor {
    fn drop(&mut self) {
        self.surface.destroy();
    }
}

/// Where the pointer stands on the window, the shape the content wants there, whether typing hid it, and the image
/// last given to the compositor since the pointer came in. The window owns the pointer's image: the content says the
/// shape on its pointer events and asks to hide the pointer over an area; any move, press or wheel step shows it again.
/// `settle` gives the image only when it differs from the one shown, so the same place asks nothing.
#[derive(Clone, Copy, Debug, Default)]
struct PointerLook {
    /// Points of the window; `None` while the pointer is not on the window.
    at: Option<(f64, f64)>,
    hidden: bool,
    wanted: Cursor,
    /// `None`: nothing given since the enter (the image is undefined until set).
    shown: Option<Shown>,
}
impl PointerLook {
    /// The pointer came onto the window: its image is undefined until set, and the next `settle` sets it.
    fn entered(&mut self, at: (f64, f64)) {
        *self = Self { at: Some(at), wanted: self.wanted, ..Self::default() };
    }
    fn left(&mut self) {
        *self = Self { wanted: self.wanted, ..Self::default() };
    }
    /// A move, press or wheel step at `at`: a hidden pointer comes back.
    fn moved(&mut self, at: (f64, f64)) {
        self.at = Some(at);
        self.hidden = false;
    }
    /// The content named the shape over what lies under the pointer now.
    fn want(&mut self, cursor: Cursor) {
        self.wanted = cursor;
    }
    /// The owner typed into `area` (device px): hide the pointer if it stands there.
    fn hide_over(&mut self, area: Rect, scale120: u32) {
        let Some((x, y)) = self.at else { return };
        let k = f64::from(scale120) / 120.0;
        let (x, y) = (x * k, y * k);
        if x >= f64::from(area.x0) && x < f64::from(area.x1) && y >= f64::from(area.y0) && y < f64::from(area.y1) {
            self.hidden = true;
        }
    }
    /// The image to give now: `None` when the pointer is elsewhere or the image shown is the one wanted.
    fn settle(&mut self) -> Option<Shown> {
        self.at?;
        let look = if self.hidden { Shown::Hidden } else { shown_for(self.wanted) };
        (self.shown != Some(look)).then(|| {
            self.shown = Some(look);
            look
        })
    }
}

/// The opacity of the whole window, background and text alike: the old hub's `window.hub-window { opacity: 0.9; }`
/// (`claude-hub/app/data/style.css`, set on the window in its `ui/window.rs`).
const WINDOW_OPACITY: f64 = 0.9;
/// `wp_alpha_modifier_surface_v1.set_multiplier`'s factor for an opacity: 0 is transparent, `u32::MAX` opaque.
fn alpha_factor(opacity: f64) -> u32 {
    (opacity.clamp(0.0, 1.0) * f64::from(u32::MAX)).round() as u32
}
/// The window's opacity done by the compositor (`wp_alpha_modifier_v1`): it multiplies the alpha of the whole surface
/// after its own pixels, as GTK's window opacity did, so nothing is drawn weaker by the window itself. Asked once, before
/// the first commit (the multiplier is double-buffered state). A compositor without the protocol: the window stays opaque.
/// The window sets no opaque region, so the compositor never takes the surface for opaque.
fn set_opacity(
    globals: &wayland_client::globals::GlobalList,
    qh: &QueueHandle<Win>,
    surface: &wl_surface::WlSurface,
) -> Option<WpAlphaModifierSurfaceV1> {
    let Ok(manager) = globals.bind::<WpAlphaModifierV1, _, _>(qh, 1..=1, Plain) else {
        eprintln!("rustam: the compositor has no wp_alpha_modifier_v1; the window stays opaque");
        return None;
    };
    let alpha = manager.get_surface(surface, qh, Plain);
    alpha.set_multiplier(alpha_factor(WINDOW_OPACITY));
    // the manager is not needed for the object it made
    manager.destroy();
    Some(alpha)
}

/// The loop sleeps until the earliest of: the frame-gated tick, the exact timer (script), the exit time.
/// Each one is its own deadline; none replaces another.
fn next_wake(tick: Option<Instant>, timer: Option<Instant>, exit_at: Option<Instant>) -> Option<Instant> {
    [tick, timer, exit_at].into_iter().flatten().min()
}

/// The frame clock's request after a call of the content, by the same rule as `timer_slot`: a full set (`Dues::Full`)
/// replaces the request, and the ticks the content asked besides are not read; an asking content adds what it asked.
fn tick_slot(clock: &mut Clock, ticks: crate::app::Dues, asked: Option<Instant>) {
    match ticks {
        crate::app::Dues::Full(set) => clock.replace_request(set),
        crate::app::Dues::Asked => {
            if let Some(at) = asked {
                clock.request_tick_at(at);
            }
        }
    }
}
/// The exact-time slot after a call of the content. A content that names its full set (`Dues::Full`) replaces the slot
/// with it: a time its owner dropped leaves the slot, and an empty set leaves no time for the loop to wake at
/// (`next_wake`). A content that asks (`Dues::Asked`) adds the time it asked to what the slot holds.
fn timer_slot(slot: Option<Instant>, dues: crate::app::Dues, asked: Option<Instant>) -> Option<Instant> {
    match dues {
        crate::app::Dues::Full(set) => set,
        crate::app::Dues::Asked => [slot, asked].into_iter().flatten().min(),
    }
}

/// A pass shifted the pixels of `region` by `dy` (`Cx::shift`) before the next commit, which may already carry a shift
/// (`moved`): what is pending is stale in the buffer and the move drags it, so it is pending where it lands too. Shifts of
/// one region add up; a second region, or a move as far as the region is high, draws the regions whole instead.
fn shift_pending(pending: Vec<Rect>, moved: Option<(Rect, i32)>, region: Rect, dy: i32, bounds: Rect) -> (Vec<Rect>, Option<(Rect, i32)>) {
    let carried: Vec<Rect> = pending.iter().map(|p| p.intersect(region).down(dy).intersect(region)).filter(|r| !r.empty()).collect();
    let total = match moved {
        None => Some(dy),
        Some((was, d)) if was == region => Some(d + dy),
        Some(_) => None,
    };
    match total.filter(|t| t.abs() < region.height()) {
        Some(0) => (crate::app::merge_damage(pending.into_iter().chain(carried), bounds), None),
        Some(t) => (crate::app::merge_damage(pending.into_iter().chain(carried), bounds), Some((region, t))),
        None => {
            let whole = moved.map(|(r, _)| r).into_iter().chain([region]);
            (crate::app::merge_damage(pending.into_iter().chain(whole), bounds), None)
        }
    }
}

/// A commit that found no buffer: its damage joins what is pending, so none of it is lost (the window stays open).
fn keep_damage(pending: Vec<Rect>, unsent: Vec<Rect>, bounds: Rect) -> Vec<Rect> {
    crate::app::merge_damage(unsent.into_iter().chain(pending), bounds)
}

/// The size of a window the owner has not sized yet: the old hub's `default_width(1100)` / `default_height(740)`.
const DEFAULT_SIZE: Size = Size { w: 1100, h: 740 };
/// The smallest window (logical points); `ui/launch.rs` keeps a saved size at least this. 200 wide (the owner's word 1.12:
/// the window folds its parts for it, `ui/fold.rs`); 300 high keeps the bar, a few lines of the terminal and the draft
/// strip, the dialogs scrolling.
pub const MIN_SIZE: (u32, u32) = (200, 300);
/// The size the window starts with: the one the owner left (the content keeps it), else the default; the compositor may still
/// choose another.
fn start_size(saved: Option<Size>) -> Size { saved.unwrap_or(DEFAULT_SIZE) }
/// The start size within the compositor's suggested bounds (`xdg_toplevel.configure_bounds`: the room of the output the
/// window will stand on), never below the window's minimum; a bound of 0 says nothing about its side.
fn fit_bounds(start: Size, bounds: Option<(u32, u32)>) -> Size {
    let Some((bw, bh)) = bounds else { return start };
    let fit = |side: u32, bound: u32, least: u32| if bound == 0 { side } else { side.min(bound.max(least)) };
    Size { w: fit(start.w, bw, MIN_SIZE.0), h: fit(start.h, bh, MIN_SIZE.1) }
}

/// The size of the content for a configure. `new_size` is the window's size as the compositor names it (an axis it leaves
/// to the window is `None`), `own` the content's own size. With a frame, the compositor's size is the outer one: `add` says
/// what the frame makes of the content's own size, `subtract` what is left inside the frame of an outer size (no frame:
/// the sizes pass unchanged). The content is never smaller than a point.
fn content_size(
    new_size: (Option<NonZeroU32>, Option<NonZeroU32>),
    own: Size,
    add: impl Fn(u32, u32) -> (u32, u32),
    subtract: impl Fn(NonZeroU32, NonZeroU32) -> (Option<NonZeroU32>, Option<NonZeroU32>),
) -> Size {
    let (outer_w, outer_h) = add(own.w, own.h);
    let one = NonZeroU32::MIN;
    let w = new_size.0.unwrap_or_else(|| NonZeroU32::new(outer_w).unwrap_or(one));
    let h = new_size.1.unwrap_or_else(|| NonZeroU32::new(outer_h).unwrap_or(one));
    let (w, h) = subtract(w, h);
    Size { w: w.unwrap_or(one).get(), h: h.unwrap_or(one).get() }
}

/// The window's icon: the one picture the tray draws too (`rustam-tray/assets/app-icon-96.png`).
const ICON_PNG: &[u8] = rustam_tray::icon::ICON_PNG;
/// The side of the icon and its pixels as `wl_shm` ARGB8888 wants them: little-endian words, B G R A bytes, colour multiplied
/// by alpha (tiny-skia's pixels are multiplied already).
fn icon_argb(png: &[u8]) -> Option<(i32, Vec<u8>)> {
    let picture = tiny_skia::Pixmap::decode_png(png).ok().filter(|p| p.width() == p.height())?;
    let bytes = picture.data().as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| [b, g, r, a]).collect();
    Some((picture.width() as i32, bytes))
}
/// The window's icon given to the compositor as pixels (xdg-toplevel-icon), so nothing has to be installed: the compositor
/// copies it when it is set, then the icon object and its buffer go. A compositor without the protocol shows its own.
fn set_icon(globals: &wayland_client::globals::GlobalList, qh: &QueueHandle<Win>, shm: &Shm, window: &Window) {
    use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1;
    let Ok(manager) = globals.bind::<XdgToplevelIconManagerV1, _, _>(qh, 1..=1, Plain) else { return };
    let given = (|| {
        let (side, pixels) = icon_argb(ICON_PNG)?;
        let mut pool = SlotPool::new(pixels.len(), shm).ok()?;
        let (buffer, canvas) = pool.create_buffer(side, side, side * 4, wayland_client::protocol::wl_shm::Format::Argb8888).ok()?;
        canvas.copy_from_slice(&pixels);
        let icon = manager.create_icon(qh, Plain);
        icon.add_buffer(buffer.wl_buffer(), 1);
        manager.set_icon(window.xdg_toplevel(), Some(&icon));
        // the toplevel keeps its icon; the buffer may go once the icon object is gone
        icon.destroy();
        drop(buffer);
        Some(())
    })();
    if given.is_none() { eprintln!("rustam: the window icon could not be made"); }
    manager.destroy();
}

#[cfg(test)]
mod start_tests {
    use super::*;
    #[test]
    fn the_default_size_is_the_old_hubs_and_the_saved_one_wins() {
        assert_eq!(start_size(None), Size { w: 1100, h: 740 });
        assert_eq!(start_size(Some(Size { w: 1405, h: 942 })), Size { w: 1405, h: 942 });
    }
    #[test]
    fn the_start_size_fits_the_compositors_bounds() {
        let start = Size { w: 1100, h: 740 };
        assert_eq!(fit_bounds(start, Some((900, 668))), Size { w: 900, h: 668 }, "a 900 px screen: the window is no wider");
        assert_eq!(fit_bounds(start, Some((1920, 1050))), start, "room enough: the start size stays");
        assert_eq!(fit_bounds(start, Some((0, 0))), start, "0 tells nothing");
        assert_eq!(fit_bounds(start, None), start, "no bounds from an older compositor");
        assert_eq!(fit_bounds(start, Some((150, 250))), Size { w: 200, h: 300 }, "never below the window's minimum");
    }
    #[test]
    fn the_icon_is_the_old_hubs_picture_in_shm_byte_order() {
        let (side, bytes) = icon_argb(ICON_PNG).expect("the icon decodes");
        assert_eq!((side, bytes.len()), (96, 96 * 96 * 4));
        let png = tiny_skia::Pixmap::decode_png(ICON_PNG).unwrap();
        let at = png.data().as_chunks::<4>().0.iter().position(|p| p[3] == 255 && p[0] != p[2]).expect("an opaque coloured pixel");
        let (rgba, bgra) = (&png.data()[at * 4..at * 4 + 4], &bytes[at * 4..at * 4 + 4]);
        assert_eq!([bgra[2], bgra[1], bgra[0], bgra[3]], [rgba[0], rgba[1], rgba[2], rgba[3]]);
    }
}

#[cfg(test)]
mod frame_tests {
    use super::*;
    fn nz(n: u32) -> Option<NonZeroU32> { NonZeroU32::new(n) }
    /// The fallback frame's borders: 4 on each side, a 24 header on top.
    fn add(w: u32, h: u32) -> (u32, u32) { (w + 8, h + 32) }
    fn subtract(w: NonZeroU32, h: NonZeroU32) -> (Option<NonZeroU32>, Option<NonZeroU32>) {
        (nz(w.get().saturating_sub(8)), nz(h.get().saturating_sub(32)))
    }
    #[test]
    fn the_content_is_the_configure_size_less_the_frame() {
        let own = Size { w: 1100, h: 740 };
        assert_eq!(content_size((nz(900), nz(700)), own, add, subtract), Size { w: 892, h: 668 });
    }
    #[test]
    fn without_a_size_the_frame_wraps_the_content_that_was() {
        let own = Size { w: 1100, h: 740 };
        assert_eq!(content_size((None, None), own, add, subtract), own);
        assert_eq!(content_size((nz(900), None), own, add, subtract), Size { w: 892, h: 740 });
    }
    #[test]
    fn no_frame_leaves_the_sizes_as_they_are_and_a_tiny_one_is_a_point() {
        let own = Size { w: 1100, h: 740 };
        let (same_add, same_sub) = (|w, h| (w, h), |w, h| (Some(w), Some(h)));
        assert_eq!(content_size((nz(900), nz(700)), own, same_add, same_sub), Size { w: 900, h: 700 });
        assert_eq!(content_size((None, None), own, same_add, same_sub), own);
        assert_eq!(content_size((nz(5), nz(30)), own, add, subtract), Size { w: 1, h: 1 }, "never nothing");
    }
    #[test]
    fn the_frames_resize_cursors_are_the_compositors_shapes_and_back() {
        for icon in [CursorIcon::NResize, CursorIcon::NeResize, CursorIcon::EResize, CursorIcon::SeResize,
                     CursorIcon::SResize, CursorIcon::SwResize, CursorIcon::WResize, CursorIcon::NwResize] {
            assert_eq!(cursor_icon(frame_shape(icon)), icon);
        }
        assert_eq!(frame_shape(CursorIcon::Default), Shape::Default, "over the bar: the arrow");
    }
    #[test]
    fn the_frame_takes_whole_scales_and_the_edges_map_to_xdg() {
        for (scale120, expected) in [(0, 1.0), (120, 1.0), (150, 2.0), (240, 2.0), (241, 3.0)] {
            assert_eq!(frame_scale(scale120), expected);
        }
        assert_eq!(xdg_edge(ResizeEdge::TopLeft), Some(XdgResizeEdge::TopLeft));
        assert_eq!(xdg_edge(ResizeEdge::None), None);
    }
}

#[cfg(test)]
mod wake_tests {
    use super::*;
    #[test]
    fn tick_timer_and_exit_are_independent() {
        let t0 = Instant::now();
        let at = |ms| Some(t0 + Duration::from_millis(ms));
        assert_eq!(next_wake(None, at(1000), at(8000)), at(1000), "script time comes before exit");
        assert_eq!(next_wake(at(200), at(1000), at(8000)), at(200));
        assert_eq!(next_wake(None, None, at(8000)), at(8000), "after the script the window waits for the exit time");
        assert_eq!(next_wake(None, at(9000), at(8000)), at(8000), "a later script time does not postpone exit");
        assert_eq!(next_wake(None, None, None), None);
    }
    /// A content that names its full set replaces the slot: a dropped time (a released trough) leaves it, and with an empty
    /// set the loop has no time to wake at. Before, the slot kept the minimum of every request and woke once for nothing.
    #[test]
    fn a_full_set_of_times_replaces_the_slot_and_an_empty_one_wakes_nothing() {
        use crate::app::Dues;
        let t0 = Instant::now();
        let at = |ms| Some(t0 + Duration::from_millis(ms));
        let slot = timer_slot(None, Dues::of([t0 + Duration::from_millis(300), t0 + Duration::from_millis(100)]), None);
        assert_eq!(slot, at(100), "two times: the nearer wakes");
        let slot = timer_slot(slot, Dues::of([t0 + Duration::from_millis(300)]), None);
        assert_eq!(slot, at(300), "the nearer dropped: the other stays");
        let slot = timer_slot(slot, Dues::of([]), at(50));
        assert_eq!(slot, None, "none left: the slot is empty, and what the content asked besides is not read");
        assert_eq!(next_wake(None, slot, None), None, "nothing wakes the loop");
        // A content that only asks keeps the earliest asked, as before.
        assert_eq!(timer_slot(at(300), Dues::Asked, at(100)), at(100));
        assert_eq!(timer_slot(at(100), Dues::Asked, None), at(100));
    }
    /// The frame clock follows the content's full set of ticks: a glide stopped by input between two ticks leaves an
    /// empty set, and the tick it had asked for is not taken (before, the clock kept every request until its tick and
    /// woke the loop once for nothing).
    #[test]
    fn a_full_set_of_ticks_replaces_the_request_and_an_empty_one_takes_no_tick() {
        use crate::app::Dues;
        use super::super::clock::Clock;
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut clock = Clock::default();
        tick_slot(&mut clock, Dues::of([ms(16)]), Some(ms(16)));
        assert_eq!(clock.deadline(), Some(ms(16)), "the glide's tick is armed");
        tick_slot(&mut clock, Dues::of([]), None);
        assert_eq!(clock.deadline(), None, "the glide stopped: nothing is armed");
        assert!(!clock.take_due(ms(20)), "no empty tick");
        assert_eq!(next_wake(clock.deadline(), None, None), None, "nothing wakes the loop");
        // While a commit waits for its frame signal, the set is armed by that signal, as an asked tick is.
        tick_slot(&mut clock, Dues::of([ms(30), ms(25)]), None);
        clock.on_commit();
        tick_slot(&mut clock, Dues::of([ms(30), ms(25)]), Some(ms(5)));
        assert_eq!(clock.deadline(), None);
        clock.on_frame();
        assert_eq!(clock.deadline(), Some(ms(25)), "the earliest of the set, not what was asked besides");
        // A content that only asks keeps every request until its tick, as before.
        let mut asked = Clock::default();
        tick_slot(&mut asked, Dues::Asked, Some(ms(16)));
        tick_slot(&mut asked, Dues::Asked, None);
        assert!(asked.take_due(ms(20)));
    }
    /// The damage of a commit that got no buffer stays pending with what was marked meanwhile (before, `render` returned
    /// the error, the loop ended and the window closed with the damage thrown away).
    #[test]
    fn a_commit_without_a_buffer_keeps_its_damage() {
        let bounds = Rect::new(0, 0, 1000, 800);
        let unsent = vec![Rect::new(10, 10, 50, 30), Rect::new(600, 500, 700, 520)];
        assert_eq!(keep_damage(Vec::new(), unsent.clone(), bounds), unsent);
        let pending = Rect::new(40, 20, 90, 40);
        let kept = keep_damage(vec![pending], unsent.clone(), bounds);
        // every pixel of both is kept once (two overlapping marks whose box is much more than the two are not merged)
        let area: u64 = kept.iter().map(|r| r.area()).sum();
        assert_eq!(area, unsent[0].area() + unsent[1].area() + pending.area() - pending.intersect(unsent[0]).area(), "{kept:?}");
        for m in [unsent[0], unsent[1], pending] {
            assert_eq!(kept.iter().map(|r| r.intersect(m).area()).sum::<u64>(), m.area(), "{m:?} in {kept:?}");
        }
    }
}

#[cfg(test)]
mod pointer_tests {
    use super::*;

    const ARROW: Option<Shown> = Some(Shown::Shape(Shape::Default));

    #[test]
    fn tree_cursors_use_xcursor_names_and_library_fallbacks() {
        for (cursor, name, fallback) in [
            (Cursor::Arrow, "default", "left_ptr"),
            (Cursor::Hand, "pointer", "hand2"),
            (Cursor::Text, "text", "xterm"),
            (Cursor::ResizeHorizontal, "col-resize", "sb_h_double_arrow"),
            (Cursor::ResizeVertical, "row-resize", "sb_v_double_arrow"),
        ] {
            let Shown::Shape(shape) = shown_for(cursor) else { panic!("visible cursor became hidden") };
            let icon = cursor_icon(shape);
            assert_eq!(icon.name(), name);
            assert!(icon.alt_names().contains(&fallback));
        }
        assert_eq!(shown_for(Cursor::Hidden), Shown::Hidden);
    }

    #[test]
    fn pointer_owner_decides_shape_and_hiding_together() {
        for (protocol, theme, expected) in [
            (true, true, PointerMode::Shape),
            (true, false, PointerMode::Shape),
            (false, true, PointerMode::Theme),
            (false, false, PointerMode::None),
        ] {
            let mode = PointerMode::choose(protocol, theme);
            assert_eq!(mode, expected);
            let shape = Shown::Shape(Shape::Text);
            let (on_shape, on_hidden) = match expected {
                PointerMode::Shape => (PointerRequest::Shape(Shape::Text), PointerRequest::Hide),
                PointerMode::Theme => (PointerRequest::Theme(Shape::Text), PointerRequest::Hide),
                PointerMode::None => (PointerRequest::None, PointerRequest::None),
            };
            assert_eq!(mode.request(shape), on_shape);
            assert_eq!(mode.request(Shown::Hidden), on_hidden);
        }
    }

    #[test]
    fn the_theme_cursor_follows_the_window_scale_rounded_up() {
        for (scale120, expected) in [(0, 1), (120, 1), (121, 2), (150, 2), (168, 2), (240, 2), (241, 3), (300, 3)] {
            assert_eq!(cursor_scale(scale120), expected, "scale120 {scale120}");
        }
    }

    #[test]
    fn typing_hides_the_pointer_over_the_area_and_a_move_shows_it() {
        let area = Rect::new(0, 0, 200, 100);
        let mut look = PointerLook::default();
        look.hide_over(area, 120);
        assert_eq!(look.settle(), None, "no pointer on the window: nothing to hide");
        look.entered((50.0, 50.0));
        assert_eq!(look.settle(), ARROW);
        look.hide_over(area, 120);
        assert_eq!(look.settle(), Some(Shown::Hidden));
        look.hide_over(area, 120);
        assert_eq!(look.settle(), None, "hidden already: asked once");
        look.moved((51.0, 50.0));
        assert_eq!(look.settle(), ARROW);
        look.moved((52.0, 50.0));
        assert_eq!(look.settle(), None, "shown already");
        // at scale 2 the point (150, 20) is the device pixel (300, 40): outside the area
        look.moved((150.0, 20.0));
        look.hide_over(area, 240);
        assert_eq!(look.settle(), None, "the pointer stands beside the area");
        look.hide_over(area, 120);
        assert_eq!(look.settle(), Some(Shown::Hidden));
        look.left();
        look.hide_over(area, 120);
        assert_eq!(look.settle(), None, "the pointer left the window");
        look.entered((5.0, 5.0));
        assert_eq!(look.settle(), ARROW, "a new enter sets the image and forgets the hiding");
    }

    #[test]
    fn a_new_shape_under_the_pointer_is_one_request_and_the_same_place_none() {
        let mut look = PointerLook::default();
        look.entered((10.0, 10.0));
        look.want(Cursor::Arrow);
        assert_eq!(look.settle(), ARROW, "the enter gives the image once");
        for x in [11.0, 12.0, 13.0] {
            look.moved((x, 10.0));
            look.want(Cursor::Arrow);
            assert_eq!(look.settle(), None, "the same shape on every move: no request");
        }
        look.moved((300.0, 10.0));
        look.want(Cursor::Text);
        assert_eq!(look.settle(), Some(Shown::Shape(Shape::Text)), "over a field: one request");
        look.moved((301.0, 10.0));
        look.want(Cursor::Text);
        assert_eq!(look.settle(), None);
        look.want(Cursor::ResizeHorizontal);
        assert_eq!(look.settle(), Some(Shown::Shape(Shape::ColResize)), "over a divider: GTK's col-resize");
        // typing hides it; the move back shows the shape wanted there, not the arrow
        look.hide_over(Rect::new(0, 0, 1000, 1000), 120);
        assert_eq!(look.settle(), Some(Shown::Hidden));
        look.moved((302.0, 10.0));
        assert_eq!(look.settle(), Some(Shown::Shape(Shape::ColResize)));
        look.left();
        look.want(Cursor::Arrow);
        assert_eq!(look.settle(), None, "the pointer is elsewhere: nothing is asked");
        look.entered((5.0, 5.0));
        look.want(Cursor::Hand);
        assert_eq!(look.settle(), Some(Shown::Shape(Shape::Pointer)), "a new enter asks once with the shape of its place");
    }

    #[test]
    fn the_window_opacity_is_the_old_hubs_ninety_percent() {
        assert_eq!(WINDOW_OPACITY, 0.9);
        assert_eq!(alpha_factor(WINDOW_OPACITY), 3_865_470_566);
        assert_eq!((alpha_factor(1.0), alpha_factor(0.0)), (u32::MAX, 0));
    }
}

/// What the window keeps alive for the whole run (for the single-instance claim: the bus name and its source). Dropping
/// it gives the name back; `closing` is said before, when the window starts to leave.
pub trait Leaving {
    /// The window is leaving: stop taking requests of other launches, but keep what is held (the bus name).
    fn closing(&mut self) {}
    /// A hand-over lets the bus name go to the build queued for it, while the connection (and with it the answer still to
    /// be given) stays. What holds no name has nothing to let go.
    fn release(&mut self) -> Result<(), String> { Ok(()) }
}
impl Leaving for () {}
impl Win {
    /// The connection that holds the window's bus name is gone (the session bus went away or cut it off): the name is
    /// no longer this window's, a launch that comes now would start a second window, and no launch can reach this one.
    /// The window leaves by the door SIGTERM takes (`leave`: the state written, the sessions let go, never ended), as
    /// the old hub did: GLib ends a program whose session bus connection closes with SIGTERM.
    pub fn bus_lost(&mut self) {
        eprintln!("rustam: the connection to the session bus is gone; the window leaves (its sessions keep running)");
        self.exit = true;
    }
}
pub type Guard = Box<dyn Leaving>;
/// Runs once after the event loop exists and before the window does. `None`: no window (the launch was handed to
/// another instance); `Some(guard)`: go on, the guard is dropped when the window is gone.
pub type BeforeWindow = Box<dyn FnOnce(&LoopHandle<'static, Win>) -> Result<Option<Guard>, Box<dyn Error>>>;

#[allow(clippy::too_many_arguments)]
pub fn run(
    content: Box<dyn Content>,
    mut initial: Cx,
    exit_after: Option<Duration>,
    before_window: BeforeWindow,
    ui_font: &crate::fonts::UiFont,
    no_cursor_shape: bool,
    client_decorations: bool,
    take_over: Option<crate::takeover::Child>,
) -> Result<Stats, Box<dyn Error>> {
    let mut event_loop: EventLoop<Win> = EventLoop::try_new()?;
    let handle = event_loop.handle();
    // SIGTERM, SIGINT and SIGHUP are one more door out (`kill`, Ctrl+C in the terminal that started the window, the
    // terminal that started it going away): they come as events of the loop and end it as the close button does, so the
    // window leaves through `leave`. The source blocks
    // them for this thread before the bus and the workers start their threads (they inherit the mask); a program the
    // window starts does not keep it: the standard library clears the mask in the child.
    handle.insert_source(Signals::new(&[Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP])?, |_, _, win: &mut Win| win.exit = true)
        .map_err(|e| e.error)?;
    // The wait for the next due time (`crate::clock::Wake`): a timer of CLOCK_BOOTTIME, which counts the machine's sleep
    // as the loop's own timeout does not. Its firing only wakes the loop; `process` reads the clock and takes what is due.
    let wake = crate::clock::Wake::new()?;
    handle.insert_source(calloop::generic::Generic::new(wake.source()?, calloop::Interest::READ, calloop::Mode::Level), |_, fd, _: &mut Win| {
        crate::clock::Wake::clear(fd.as_ref());
        Ok(calloop::PostAction::Continue)
    }).map_err(|e| e.error)?;
    let Some(guard) = before_window(&handle)? else {
        return Ok(Stats::default());
    };
    // Declared after `guard`, so on a panic's unwinding it drops first: the helpers of `run_bounded` end before the
    // single-instance claim gives the bus name back, and `leave` (the state written, the content closed) is not run.
    let helpers = rustam_data::sys::proc::StopHelpersOnDrop;
    let conn = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    WaylandSource::new(conn.clone(), queue).insert(handle.clone())?;
    let compositor = CompositorState::bind(&globals, &qh)?;
    let xdg = XdgShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    // The frame of a window whose decorations are the client's needs it; without it no frame is drawn (as before).
    let subcompositor = SubcompositorState::bind(compositor.wl_compositor().clone(), &globals, &qh).ok().map(Arc::new);
    if subcompositor.is_none() {
        eprintln!("rustam: the compositor has no wl_subcompositor; the window draws no frame of its own");
    }
    let activation = ActivationState::bind(&globals, &qh).ok();
    let cursor_shape = if no_cursor_shape { None } else { CursorShapeManager::bind(&globals, &qh).ok() };
    let clipboard = Clipboard::bind(&globals, &qh);
    let fractional_manager = globals
        .bind::<WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, Plain)
        .ok();
    let viewporter = globals.bind::<WpViewporter, _, _>(&qh, 1..=1, Plain).ok();
    let surface = compositor.create_surface(&qh);
    let viewport = viewporter
        .as_ref()
        .map(|v| v.get_viewport(&surface, &qh, Plain));
    let fractional = if viewport.is_some() {
        fractional_manager
            .as_ref()
            .map(|f| f.get_fractional_scale(&surface, &qh, Fractional))
    } else {
        None
    };
    let decorations = if client_decorations { WindowDecorations::RequestClient } else { WindowDecorations::RequestServer };
    let window = xdg.create_window(surface, decorations, &qh);
    window.set_title("rustam");
    window.set_app_id("rustam");
    window.set_min_size(Some(MIN_SIZE));
    window.set_max_size(None);
    let alpha = set_opacity(&globals, &qh, window.wl_surface());
    window.commit();
    // The window named to other programs (xdg-foreign): the portal's folder chooser stands over it. The export lives as
    // long as the connection; its handle comes as an event (`Exported`).
    if let Ok(exporter) = globals.bind::<ZxdgExporterV2, _, _>(&qh, 1..=1, Plain) {
        exporter.export_toplevel(window.wl_surface(), &qh, Exported);
    }
    set_icon(&globals, &qh, &shm, &window);
    // The interface font `--ui-font` asks for (the desktop's is read once: the window has no event of changed desktop settings).
    let ui_family = ui_font.family(crate::fonts::config_home().as_deref());
    let text = crate::fonts::Fonts::new(ui_family.as_deref())?;
    let start_size = start_size(content.initial_size());
    let mut win = Win {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        compositor,
        shm,
        frame: None,
        subcompositor,
        client_decorations,
        framed: false,
        frame_shape: None,
        window,
        viewport,
        _fractional: fractional,
        alpha,
        chain: None,
        text: Rc::new(RefCell::new(text)),
        qh: qh.clone(),
        loop_handle: handle,
        keyboard: None,
        pointer: None,
        cursor_shape,
        pointer_image: PointerImage::None,
        theme_warning_logged: false,
        pointer_serial: None,
        pointer_look: PointerLook::default(),
        touch: None,
        touches: TouchTable::default(),
        clipboard,
        text_input: TextInput::bind(&globals, &qh),
        drag_answer: None,
        mods: InputMods::default(),
        layouts: super::keys::Layouts::default(),
        composing: super::keys::Composing::default(),
        events: Vec::new(),
        logical: start_size,
        scale120: 120,
        states: States::default(),
        front_told: None,
        activation,
        configured: false,
        rebuild: true,
        pending: Vec::new(),
        moved: None,
        clock: Clock::default(),
        timer: None,
        content,
        exit: false,
        hand_over: None,
        take_over,
        error: None,
        stats: Stats::default(),
    };
    // A seat the compositor announced before this state existed is bound by `SeatState::new`, and `new_seat` is called
    // only for a seat that comes later: the clipboard gets its devices (clipboard, primary selection, drag and drop)
    // from the seats of the start here. Without it the window had no data device at all.
    for seat in win.seat_state.seats().collect::<Vec<_>>() {
        win.clipboard.seat_added(&qh, &seat);
    }
    let loop_handle = win.loop_handle.clone();
    win.content.attach(&loop_handle, &mut initial);
    win.apply_cx(&mut initial);
    let exit_at = exit_after.map(|d| crate::clock::now() + d);
    let outcome = (|| -> Result<(), Box<dyn Error>> {
        while !win.exit {
            let now = crate::clock::now();
            if exit_at.is_some_and(|t| now >= t) {
                break;
            }
            // The loop waits for an event or the wake timer, with no timeout of its own.
            wake.arm(next_wake(win.clock.deadline(), win.timer, exit_at))?;
            event_loop.dispatch(None, &mut win)?;
            if let Some(e) = win.error.take() {
                return Err(e.into());
            }
            let acted = win.take_over.is_some() && win.events.iter().any(|event| matches!(event, InputEvent::Key { pressed: true, .. } | InputEvent::PointerButton { pressed: true, .. } | InputEvent::Wheel { .. }));
            win.process()?;
            if let Some(token) = win.content.take_activation() {
                win.raise(token);
            }
            conn.flush()?;
            win.take_over_progress(acted);
            // The progress just made gave the hand-over to the window (the name had come before `R`): one more pass tells it.
            if win.take_over.as_ref().is_some_and(crate::takeover::Child::arrival_untold) {
                win.process()?;
                conn.flush()?;
            }
        }
        Ok(())
    })();
    // `leave` sends the window's destroy requests itself (its flush): when the process goes on (the import-error window
    // is followed by the main window) the old window is off the screen before the new one comes.
    let stats = leave(win, helpers, guard, &conn);
    outcome?;
    Ok(stats)
}

/// The one way out of the window, whichever door was taken: Ctrl+Q and «Quit» of the account menu ask for it through
/// `Cx::quit`, the frame's close button through `request_close`, SIGTERM/SIGINT through the signal source of `run`
/// (and `--exit-after` or an error of the loop end the loop too). The loop has ended; in this order:
/// 0. the single-instance claim stops taking requests (`Leaving::closing`): a launch that comes from now on is told
///    the window is closing and waits for the name, instead of being answered and forgotten;
/// 1. the content writes what it has not written yet and lets go of what it holds (`Content::close`: the state file,
///    the sessions — let go, never ended —, the tray item);
/// 2. the window and its Wayland objects go (the screen is free first: the owner does not look at a frozen window);
/// 3. the helpers the process still waits for are asked to go with their groups and given up to `GRACE` to remove
///    what they made, then killed (`stop_helpers`);
/// 4. a hand-over that was asked for runs (`takeover::hand_over`): the new build is started, the bus name is let go to it
///    when it is ready, and the outcome is given to the launch that asked;
/// 5. the single-instance claim goes last: the bus name is free for the next launch only when the helpers are gone.
///
/// The loop goes last, when `run` returns: with it the channels of the workers close, and a worker that is still
/// reading finds nobody to give its answer to.
///
/// A panic of the loop never reaches `leave`: the unwinding drops `helpers` (step 3 alone) and then `guard` (step 4),
/// and writes no state from a broken pass.
fn leave(mut win: Win, helpers: rustam_data::sys::proc::StopHelpersOnDrop, mut guard: Guard, conn: &Connection) -> Stats {
    guard.closing();
    // A window that took over leaves by its own door, and says so before any clean-up (`takeover::leaving`): the old
    // window, still waiting for the commit, hears that it was closed on purpose, and the guard of a build on trial that
    // it ended cleanly, even when the clean-up below outlasts the unit's stop timeout and is killed.
    let mut take_over = win.take_over.take();
    crate::takeover::leaving(take_over.as_mut(), move || leave_after(win, helpers, guard, conn))
}

/// `leave` past the word of a window that took over.
fn leave_after(win: Win, helpers: rustam_data::sys::proc::StopHelpersOnDrop, mut guard: Guard, conn: &Connection) -> Stats {
    let (stats, hand_over) = {
        let mut win = win;
        // A hand-over that was asked for goes on whichever door the loop was left by: Quit and a signal do not cancel it.
        let hand_over = win.hand_over.take();
        win.content.close();
        // the protocol wants the alpha object gone before its surface, which goes with the window below
        if let Some(alpha) = win.alpha.take() {
            alpha.destroy();
        }
        (win.stats, hand_over)
        // `win` goes here: the window and its surface
    };
    // The requests that destroy the window are only queued so far: they are sent now, so the window is off the screen
    // before the wait for the helpers (a flush that fails means the compositor is gone, and the window with it).
    let _ = conn.flush();
    drop(helpers);
    // The new build is started and given the bus name while this process still holds it (`release` lets it go to the build
    // that queued for it); the outcome goes to the launch that asked, and only then the claim goes.
    if let Some((ask, token)) = hand_over {
        crate::takeover::hand_over(ask, token, &mut || guard.release());
    }
    drop(guard);
    stats
}

impl CompositorHandler for Win {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        factor: i32,
    ) {
        if self._fractional.is_none() && surface == self.window.wl_surface() && factor > 0 {
            let scale = factor as u32 * 120;
            self.set_scale120(scale);
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if surface == self.window.wl_surface() {
            self.stats.frames += 1;
            self.clock.on_frame();
        }
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}
impl OutputHandler for Win {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}
impl WindowHandler for Win {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        c: WindowConfigure,
        _: u32,
    ) {
        let states = States::from_flags(c.state);
        // The first size the window picks itself fits the room the compositor offers (GTK does the same with its
        // default size): a start size wider than the screen would leave the window's right part past its edge.
        let own = if self.configured { self.logical } else { fit_bounds(self.logical, c.suggested_bounds) };
        // Where the compositor draws no frame (GNOME) the window draws its own, around the content: the size the
        // configure names is then the outer one, and the content gets what is left inside the frame.
        let mode = if self.client_decorations { DecorationMode::Client } else { c.decoration_mode };
        let framed = self.update_frame(mode == DecorationMode::Client && !states.fullscreen, &c);
        let size = match &self.frame {
            Some(frame) if framed => content_size(c.new_size, own, |w, h| frame.add_borders(w, h), |w, h| frame.subtract_borders(w, h)),
            _ => content_size(c.new_size, own, |w, h| (w, h), |w, h| (Some(w), Some(h))),
        };
        self.place_frame(size, framed);
        if size != self.logical {
            self.logical = size;
            self.rebuild = true;
        }
        if !self.configured {
            self.configured = true;
            self.rebuild = true;
        }
        // Leaving suspended also lets go of a callback the compositor may have discarded (`Clock::set_suspended`).
        if self.states.suspended != states.suspended {
            self.clock.set_suspended(states.suspended);
        }
        self.states = states;
    }
}
impl SeatHandler for Win {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        self.clipboard.seat_added(qh, &seat);
    }
    fn new_capability(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        c: Capability,
    ) {
        match c {
            Capability::Keyboard if self.keyboard.is_none() => {
                let repeat = Box::new(
                    |win: &mut Win, _: &wl_keyboard::WlKeyboard, event: KeyEvent| {
                        win.push_key(event, true, true)
                    },
                );
                match self.seat_state.get_keyboard_with_repeat(
                    qh,
                    &seat,
                    None,
                    self.loop_handle.clone(),
                    repeat,
                ) {
                    Ok(k) => {
                        self.keyboard = Some(k);
                        self.text_input.attach(&seat, qh, &mut self.events);
                    }
                    Err(e) => self.error = Some(format!("keyboard: {e}")),
                }
            }
            Capability::Pointer if self.pointer.is_none() => {
                match self.seat_state.get_pointer(qh, &seat) {
                    Ok(p) => {
                        let theme = if self.cursor_shape.is_none() {
                            match ThemeCursor::new(conn, &self.shm, &self.compositor, qh) {
                                Ok(theme) => Some(theme),
                                Err(reason) => {
                                    if !self.theme_warning_logged {
                                        eprintln!("rustam: {reason}; leaving the compositor's pointer unchanged");
                                        self.theme_warning_logged = true;
                                    }
                                    None
                                }
                            }
                        } else { None };
                        self.pointer_image = match PointerMode::choose(self.cursor_shape.is_some(), theme.is_some()) {
                            PointerMode::Shape => PointerImage::Shape(self.cursor_shape.as_ref().unwrap().get_shape_device(&p, qh)),
                            PointerMode::Theme => PointerImage::Theme(RefCell::new(theme.unwrap())),
                            PointerMode::None => PointerImage::None,
                        };
                        self.pointer = Some(p);
                    }
                    Err(e) => self.error = Some(format!("pointer: {e}")),
                }
            }
            Capability::Touch if self.touch.is_none() => {
                match self.seat_state.get_touch(qh, &seat) {
                    Ok(t) => self.touch = Some(t),
                    Err(e) => self.error = Some(format!("touch: {e}")),
                }
            }
            _ => {}
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        c: Capability,
    ) {
        match c {
            Capability::Keyboard => {
                if let Some(k) = self.keyboard.take() {
                    k.release();
                }
                self.layouts = super::keys::Layouts::default();
                self.composing.clear();
                self.text_input.detach(&mut self.events);
                keyboard_gone(&mut self.mods, &mut self.events);
            }
            Capability::Pointer => {
                std::mem::replace(&mut self.pointer_image, PointerImage::None).destroy();
                if let Some(p) = self.pointer.take() {
                    p.release();
                }
                self.pointer_serial = None;
                self.pointer_look.left();
                self.events.push(InputEvent::PointerLeave);
            }
            Capability::Touch => {
                if let Some(t) = self.touch.take() {
                    t.release();
                }
                // the fingers that were down will never lift: end them like a compositor cancel
                let ended = self.touches.cancel_all();
                self.events.extend(ended);
            }
            _ => {}
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}
impl KeyboardHandler for Win {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[smithay_client_toolkit::seat::keyboard::Keysym],
    ) {
        self.events.push(InputEvent::KeyboardFocus(true));
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.composing.clear();
        keyboard_gone(&mut self.mods, &mut self.events);
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.clipboard.note_serial(serial);
        self.push_key(event, true, false);
    }
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.clipboard.note_serial(serial);
        self.push_key(event, true, true);
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.clipboard.note_serial(serial);
        self.push_key(event, false, false);
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        m: Modifiers,
        _: RawModifiers,
        layout: u32,
    ) {
        self.layouts.set_layout(layout);
        self.mods = InputMods {
            shift: m.shift,
            ctrl: m.ctrl,
            alt: m.alt,
            logo: m.logo,
            caps_lock: m.caps_lock,
            num_lock: m.num_lock,
        };
        self.events.push(InputEvent::Modifiers(self.mods));
    }

    fn update_keymap(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        keymap: smithay_client_toolkit::seat::keyboard::Keymap<'_>,
    ) {
        self.layouts.set_keymap(&keymap.as_string());
    }
}
impl PointerHandler for Win {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for e in events {
            // Any other surface of the window is a part of its frame (the cursor icon's own surface takes no events).
            if &e.surface != self.window.wl_surface() {
                self.frame_pointer(pointer, e);
                continue;
            }
            let (x, y) = e.position;
            // the pointer's image: set after the content has seen the enter (`apply_cx` settles it: the shape the content
            // names for that place), back after typing on any move, press or wheel step
            match e.kind {
                PointerEventKind::Enter { serial } => {
                    self.pointer_serial = Some(serial);
                    self.pointer_look.entered((x, y));
                }
                PointerEventKind::Leave { .. } => {
                    self.pointer_serial = None;
                    self.pointer_look.left();
                }
                _ => self.pointer_look.moved((x, y)),
            }
            match e.kind {
                PointerEventKind::Enter { .. } => {
                    self.events.push(InputEvent::PointerEnter { x, y })
                }
                PointerEventKind::Motion { .. } => {
                    self.events.push(InputEvent::PointerMove { x, y })
                }
                PointerEventKind::Leave { .. } => self.events.push(InputEvent::PointerLeave),
                PointerEventKind::Press { button, serial, .. } => {
                    self.clipboard.note_serial(serial);
                    self.events.push(InputEvent::PointerButton {
                        x,
                        y,
                        button,
                        pressed: true,
                    })
                }
                PointerEventKind::Release { button, serial, .. } => {
                    self.clipboard.note_serial(serial);
                    self.events.push(InputEvent::PointerButton {
                        x,
                        y,
                        button,
                        pressed: false,
                    })
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => {
                    let pixels = |a: &smithay_client_toolkit::seat::pointer::AxisScroll| {
                        wheel_pixels(a.value120, a.discrete, a.absolute)
                    };
                    self.events.push(InputEvent::Wheel {
                        x,
                        y,
                        horizontal_steps: wheel_steps(
                            horizontal.value120,
                            horizontal.discrete,
                            horizontal.absolute,
                        ),
                        vertical_steps: wheel_steps(
                            vertical.value120,
                            vertical.discrete,
                            vertical.absolute,
                        ),
                        horizontal_pixels: pixels(&horizontal),
                        vertical_pixels: pixels(&vertical),
                    });
                    // The fingers' lift (`axis_stop`) ends the scroll there, as in the terminal: nothing glides on. The window
                    // is told, so a gesture of the fingers (a sideways swipe over the projects) is one per touch.
                    if horizontal.stop || vertical.stop { self.events.push(InputEvent::WheelStop); }
                }
            }
        }
    }
}
impl TouchHandler for Win {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        serial: u32,
        time: u32,
        surface: wl_surface::WlSurface,
        id: i32,
        (x, y): (f64, f64),
    ) {
        if &surface != self.window.wl_surface() {
            return;
        }
        self.clipboard.note_serial(serial);
        let ev = self.touches.down(id, x, y, time);
        self.events.push(ev);
    }
    fn up(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        time: u32,
        id: i32,
    ) {
        self.events.extend(self.touches.up(id, time));
    }
    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        time: u32,
        id: i32,
        (x, y): (f64, f64),
    ) {
        self.events.extend(self.touches.motion(id, x, y, time));
    }
    fn shape(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64, _: f64) {}
    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64) {}
    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch) {
        let ended = self.touches.cancel_all();
        self.events.extend(ended);
    }
}
/// The pixels of an axis event: a wheel's detent (`value120`, or `discrete` before it) has none — its `absolute` is the
/// compositor's 15 per detent, which a scroll would take for pixels (GTK takes the steps, `GDK_SCROLL_UNIT_WHEEL`); a
/// touchpad's move has no steps and its pixels are its own (`GDK_SCROLL_UNIT_SURFACE`).
fn wheel_pixels(value120: i32, discrete: i32, absolute: f64) -> f64 {
    if value120 != 0 || discrete != 0 { 0.0 } else { absolute }
}
#[test]
fn a_detent_is_steps_and_a_touchpad_pixels() {
    assert_eq!((wheel_steps(120, 0, 15.0), wheel_pixels(120, 0, 15.0)), (1.0, 0.0));
    assert_eq!((wheel_steps(0, -1, -15.0), wheel_pixels(0, -1, -15.0)), (-1.0, 0.0));
    assert_eq!(wheel_pixels(0, 0, 7.5), 7.5);
}
fn wheel_steps(value120: i32, discrete: i32, absolute: f64) -> f64 {
    if value120 != 0 {
        f64::from(value120) / 120.0
    } else if discrete != 0 {
        f64::from(discrete)
    } else {
        absolute / super::input::TOUCHPAD_PX_PER_STEP
    }
}
impl Win {
    /// Answer the compositor for the drag over the window: files over a place the content takes are accepted as a
    /// copy, anything else is refused. The answer is made again only when it changes.
    fn answer_drag(&mut self, x: f64, y: f64) {
        let Some(offer) = self.clipboard.drag_offer() else { return };
        let accept = clipboard::offers_files(&offer) && self.content.accepts_drop(x, y);
        if self.drag_answer == Some(accept) {
            return;
        }
        self.drag_answer = Some(accept);
        if accept {
            offer.set_actions(DndAction::Copy, DndAction::Copy);
            offer.accept_mime_type(offer.serial, Some(clipboard::URI_LIST.to_string()));
        } else {
            offer.set_actions(DndAction::empty(), DndAction::empty());
            offer.accept_mime_type(offer.serial, None);
        }
    }
}
// Files dragged into the window: the compositor asks at every move whether the place takes them (the content
// answers `accepts_drop`); on the drop the list is read through a pipe like a paste and reaches the content as
// `InputEvent::Dropped`. The source side never starts a drag.
impl DataDeviceHandler for Win {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, x: f64, y: f64, _: &wl_surface::WlSurface) {
        self.drag_answer = None;
        self.answer_drag(x, y);
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        self.drag_answer = None;
    }
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, x: f64, y: f64) {
        self.answer_drag(x, y);
    }
    /// The new offer stays inside the device; `Clipboard::paste` reads it when the content asks. Another program's
    /// offer ends the wait for a picture being made ready (`Clipboard::clipboard_offered`).
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        self.clipboard.clipboard_offered();
    }
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        self.drag_answer = None;
        let Some(offer) = self.clipboard.drag_offer() else { return };
        // the place is asked again: the drop is the last word, not the last motion
        if !(clipboard::offers_files(&offer) && self.content.accepts_drop(offer.x, offer.y)) {
            offer.destroy();
            return;
        }
        if let Err(e) = self.clipboard.take_drop(&offer, &self.loop_handle) {
            eprintln!("rustam: drop: cannot read the list of files: {e}");
            offer.destroy();
        }
    }
}
impl DataOfferHandler for Win {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}
impl DataSourceHandler for Win {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}
    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        mime: String,
        fd: WritePipe,
    ) {
        if let Some(bytes) = self.clipboard.clipboard_send(source, &mime) {
            clipboard::start_write(&self.loop_handle, fd, bytes);
        }
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        self.clipboard.clipboard_cancelled(source);
    }
    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}
impl PrimarySelectionDeviceHandler for Win {
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &ZwpPrimarySelectionDeviceV1) {}
}
impl PrimarySelectionSourceHandler for Win {
    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &ZwpPrimarySelectionSourceV1,
        mime: String,
        fd: WritePipe,
    ) {
        if let Some(bytes) = self.clipboard.primary_send(source, &mime) {
            clipboard::start_write(&self.loop_handle, fd, bytes);
        }
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &ZwpPrimarySelectionSourceV1) {
        self.clipboard.primary_cancelled(source);
    }
}
impl ShmHandler for Win {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}
impl ActivationHandler for Win {
    type RequestUdata = ();
    /// The token for the new window of a hand-over came: the window leaves with it (`leave`).
    fn new_token(&mut self, token: String, _: &RequestData<()>) {
        if let Some((_, slot)) = &mut self.hand_over {
            *slot = Some(token);
            self.exit = true;
        }
    }
}
delegate_registry!(Win);
impl ProvidesRegistryState for Win {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState,];
}
smithay_client_toolkit::delegate_dispatch2!(Win);
