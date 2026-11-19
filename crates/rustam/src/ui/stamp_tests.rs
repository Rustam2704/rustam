//! The window draws straight into the shm buffer it commits (d117 K3), over whatever that buffer held: a pixel of the
//! damage the content leaves untouched would show a picture two frames old. These tests paint the damage with a stamp
//! before every draw of the sample hub and of the `--attach` window, and the result must not depend on it
//! (`app::draw_over_stamps`).
use std::sync::Arc;
use crate::app::{Canvas, Content, Cx, Rect, Size, device_size, draw_over_stamps};
use crate::fonts::Fonts;
use crate::wl::input::InputEvent;
use super::attached::Attached;
use super::model::Model;
use super::{ScriptAction, Ui, UiStats};

/// The content's picture of one buffer size, drawn pass after pass over stamps.
struct Frames {
    picture: Vec<u8>,
    size: Size,
}
impl Frames {
    /// A new buffer size: the picture starts empty and the content marks it whole (as `Win::rebuild_if_needed`).
    fn resize(content: &mut dyn Content, cx: &mut Cx, logical: Size, scale120: u32) -> Self {
        let size = device_size(logical, scale120);
        content.resize(logical, scale120, cx);
        cx.take_marks(Rect::full(size));
        Self { picture: vec![0; size.w as usize * size.h as usize * 4], size }
    }
    /// Draw what the content marked (or `whole`), each time over two different stamps.
    fn pass(&mut self, content: &mut dyn Content, cx: &mut Cx, fonts: &mut Fonts, scale120: u32, whole: bool, what: &str) -> usize {
        let bounds = Rect::full(self.size);
        let marks = cx.take_marks(bounds);
        let damage = if whole { vec![bounds] } else { marks };
        draw_over_stamps(&mut self.picture, self.size, &damage, what, |target| content.draw(&mut Canvas::new(target, fonts, scale120), &damage));
        damage.len()
    }
}

fn fonts() -> Option<Fonts> {
    Fonts::new(Some("DejaVu Sans")).ok()
}

#[test]
fn the_sample_hub_paints_every_pixel_it_marks_at_both_scales_and_after_a_resize() {
    let Some(mut fonts) = fonts() else { eprintln!("skipped: no fonts"); return };
    for scale120 in [120, 150] {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        let mut f = Frames::resize(&mut ui, &mut cx, Size { w: 1500, h: 1000 }, scale120);
        f.pass(&mut ui, &mut cx, &mut fonts, scale120, true, "the first frame");
        let steps = [
            ("select-session 13", ScriptAction::SelectSession(13)),
            ("hover", ScriptAction::Hover(300, 200)),
            ("usage-open", ScriptAction::UsageOpen),
            ("usage-close", ScriptAction::UsageClose),
            ("toggle-panel", ScriptAction::TogglePanel),
            ("account-menu", ScriptAction::AccountMenu),
            ("menu-close", ScriptAction::MenuClose),
        ];
        for (what, step) in steps {
            ui.run_script(step, &mut cx);
            f.pass(&mut ui, &mut cx, &mut fonts, scale120, false, what);
        }
        // maximized and back: each size is a new picture, drawn whole
        for (what, logical) in [("maximized", Size { w: 1920, h: 1080 }), ("restored", Size { w: 1500, h: 1000 })] {
            f = Frames::resize(&mut ui, &mut cx, logical, scale120);
            f.pass(&mut ui, &mut cx, &mut fonts, scale120, true, what);
        }
    }
}

#[test]
fn the_attach_window_paints_every_pixel_it_marks_with_and_without_its_menu() {
    let Some(mut fonts) = fonts() else { eprintln!("skipped: no fonts"); return };
    let pane = crate::term::Pane::new("attached-stamp".into(), false, crate::term::Stats::default()).expect("a pane");
    let mut w = Attached::new(pane, "attached-stamp", Arc::default(), Vec::new());
    let mut cx = Cx::default();
    let mut f = Frames::resize(&mut w, &mut cx, Size { w: 803, h: 497 }, 120);
    f.pass(&mut w, &mut cx, &mut fonts, 120, true, "the first frame");
    let click = |w: &mut Attached, cx: &mut Cx, button: u32, x: f64, y: f64| {
        w.event(InputEvent::PointerMove { x, y }, cx);
        w.event(InputEvent::PointerButton { x, y, button, pressed: true }, cx);
        w.event(InputEvent::PointerButton { x, y, button, pressed: false }, cx);
    };
    click(&mut w, &mut cx, 0x111, 400.0, 250.0);
    assert!(f.pass(&mut w, &mut cx, &mut fonts, 120, false, "the menu open") > 0, "the right button opens the menu");
    click(&mut w, &mut cx, 0x110, 790.0, 20.0);
    assert!(f.pass(&mut w, &mut cx, &mut fonts, 120, false, "the menu closed") > 0);
    f = Frames::resize(&mut w, &mut cx, Size { w: 1920, h: 1080 }, 120);
    f.pass(&mut w, &mut cx, &mut fonts, 120, true, "maximized");
}
