use crate::app::{Canvas, Content, Cx, Rect, Size, edge_px, logical_span_px};
use crate::panel_render::text::TextStyle;
use crate::anim::{Players, RenderStats, STATUS_WORKING, Placement};
use std::sync::Arc;
use crate::wl::input::InputEvent;
use std::time::Instant;

pub struct Demo {
    logical: Size,
    scale120: u32,
    hover: Option<usize>,
    blinking: bool,
    fps: f64,
    players: Players,
}
impl Demo {
    pub fn new(blink_hz: f64, blink_on_start: bool, stats: Arc<RenderStats>) -> Self {
        Self {
            logical: Size { w: 1405, h: 942 },
            scale120: 120,
            hover: None,
            blinking: blink_on_start,
            fps: blink_hz,
            players: Players::new(Instant::now(), stats),
        }
    }
    pub fn initial(&mut self, cx: &mut Cx) {
        cx.mark(self.full());
        self.sync_animations(cx.now(), cx);
    }
    fn sync_animations(&mut self, now: Instant, cx: &mut Cx) {
        let placements = self.placements();
        self.players.sync(&placements, now, cx);
    }
    fn placements(&self) -> [Placement; 2] {
        [(0, STATUS_WORKING, self.dot(0), self.fps, self.blinking),
         (1, STATUS_WORKING, self.dot(1), self.fps, self.blinking)]
    }
    fn full(&self) -> Rect {
        Rect::new(
            0,
            0,
            edge_px(self.logical.w, self.scale120) as i32,
            edge_px(self.logical.h, self.scale120) as i32,
        )
    }
    fn logical_edges(&self) -> [u32; 4] {
        panel_edges(self.logical.w)
    }
    fn panel(&self, i: usize) -> Rect {
        let e = self.logical_edges();
        let (x0, x1) = logical_span_px(e[i], e[i + 1], self.scale120);
        Rect::new(
            x0 as i32,
            0,
            x1 as i32,
            edge_px(self.logical.h, self.scale120) as i32,
        )
    }
    fn dot(&self, panel_index: usize) -> Rect {
        let p = self.panel(panel_index);
        let size = edge_px(28, self.scale120) as i32;
        let inset = edge_px(12, self.scale120) as i32;
        Rect::new(p.x0 + inset, p.y0 + inset, p.x0 + inset + size, p.y0 + inset + size).intersect(p)
    }
    fn hovered(&self, x: f64) -> Option<usize> {
        if x < 0.0 || x >= self.logical.w as f64 {
            return None;
        }
        let e = self.logical_edges();
        (0..3).find(|&i| x >= e[i] as f64 && x < e[i + 1] as f64)
    }
}
pub fn panel_edges(width: u32) -> [u32; 4] {
    if width >= 407 {
        [0, 234, 407, width]
    } else {
        let first = (u64::from(width) * 234 / 407) as u32;
        [0, first, width, width]
    }
}
impl Content for Demo {
    fn resize(&mut self, logical: Size, scale120: u32, cx: &mut Cx) {
        self.logical = logical;
        self.scale120 = scale120;
        self.hover = self
            .hover
            .and_then(|i| (self.panel(i).width() > 0).then_some(i));
        let mut ignored = Cx::new(cx.now());
        self.sync_animations(cx.now(), &mut ignored);
    }
    fn event(&mut self, ev: InputEvent, cx: &mut Cx) {
        match ev {
            InputEvent::PointerEnter { x, .. } | InputEvent::PointerMove { x, .. } => {
                let next = self.hovered(x);
                if next != self.hover {
                    if let Some(i) = self.hover {
                        cx.mark(self.panel(i));
                    }
                    if let Some(i) = next {
                        cx.mark(self.panel(i));
                    }
                    self.hover = next;
                }
            }
            InputEvent::PointerLeave => {
                if let Some(i) = self.hover.take() {
                    cx.mark(self.panel(i));
                }
            }
            InputEvent::PointerButton {
                x,
                y,
                button: 0x110,
                pressed: true,
            } => {
                let sx = (x * self.scale120 as f64 / 120.0).floor() as i32;
                let sy = (y * self.scale120 as f64 / 120.0).floor() as i32;
                if (0..2).map(|i| self.dot(i)).any(|r| sx >= r.x0 && sx < r.x1 && sy >= r.y0 && sy < r.y1) {
                    self.blinking = !self.blinking;
                    self.sync_animations(cx.now(), cx);
                }
            }
            InputEvent::Key {
                keysym: 0xff1b,
                pressed: true,
                ..
            } => cx.quit(),
            _ => {}
        }
    }
    fn tick(&mut self, now: Instant, cx: &mut Cx) {
        self.players.tick(now, cx);
    }
    fn draw(&mut self, canvas: &mut Canvas<'_>, damage: &[Rect]) {
        let labels = ["rustam", "Animation", "Panel"];
        for (i, label) in labels.iter().enumerate() {
            let panel = self.panel(i);
            if panel.empty() {
                continue;
            }
            for &dirty in damage {
                let clip = panel.intersect(dirty);
                if clip.empty() {
                    continue;
                }
                canvas.with_clip(clip, |canvas| {
                    let bg = if self.hover == Some(i) {
                        [13, 70, 101, 255]
                    } else {
                        [13, 22, 32, 255]
                    };
                    canvas.fill_rect(panel, bg);
                    if i > 0 {
                        canvas.fill_rect(
                            Rect::new(panel.x0, panel.y0, panel.x0 + 1, panel.y1),
                            [13, 142, 203, 255],
                        );
                    }
                    let style = TextStyle {
                        family: "DejaVu Sans".into(),
                        size_px: 18.0,
                        colour: [230, 239, 245, 255],
                        tabular_figures: false,
                        bold: false,
                        italic: false,
                        dpr: 1.0,
                        opacity: 1.0,
                    };
                    let tx = panel.x0 + edge_px(20, self.scale120) as i32;
                    let ty = panel.y0 + edge_px(56, self.scale120) as i32;
                    let _measured = canvas.measure_text(label, &style);
                    canvas.draw_text(tx, ty, label, &style);
                    if i < 2 {
                        self.players.draw(i as u64, canvas, damage, 1.0);
                    }
                });
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn narrow_panels_fit() {
        for w in [0, 1, 100, 300, 406, 407] {
            let e = panel_edges(w);
            assert_eq!(e[0], 0);
            assert_eq!(e[3], w);
            assert!(e.windows(2).all(|p| p[0] <= p[1]));
        }
    }
}
