//! Hub state -> the picture of the tray icon: translation of the decision part of the old hub's `ui/app_icon.rs`.
//!
//! The rustam icon with a glow behind it — yellow while any project works, red while a session has a problem
//! or waits for the owner's input, green while sessions are open and their work is finished, no glow (the plain theme
//! icon, by name) when nothing runs. The glow is drawn in code (`glow`); the icon itself is a PNG, scaled once to the
//! side of the picture and painted over the glow. The old hub embedded `data/icons/app-icon-96.png` with
//! `include_bytes!`; here the same file is a copy in `assets/` and a path in `TrayConfig` may name another one.
use std::path::Path;

use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

use crate::glow::{Glow, Motion};
use crate::tr_key;
use std::time::Duration;

/// The theme name of the plain icon: the icon installed with the launcher (`dist/rustam.desktop`, `Icon=rustam`).
pub const APP_ID: &str = "rustam";
/// Side of the picture sent to the panel, px: a tray icon is drawn at 22-32 logical px, up to 45 device px.
pub const SIDE: u32 = 48;
/// The icon itself, drawn over the glow (96 px, scaled to the side).
pub const ICON_PNG: &[u8] = include_bytes!("../assets/app-icon-96.png");

/// What the item shows: a theme icon by its name, or a square picture of `side` px — `argb` holds A, R, G, B bytes
/// per pixel, colour not multiplied by alpha (the protocol's ARGB32 in network byte order).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picture {
    Name(String),
    Pixels { side: i32, argb: Vec<u8> },
}

/// The declaration order is the urgency: the app shows the most urgent state of its projects.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum AppState {
    Quiet,
    Done,
    Working,
    Attention,
}

impl AppState {
    /// The glow of this state; `None`: the plain icon. Work swells slowly, a session that needs the owner swells
    /// faster, finished work glows steadily.
    pub fn glow(self) -> Option<Glow> {
        let ms = Duration::from_millis;
        match self {
            Self::Quiet => None,
            Self::Done => Some(Glow { colour: (0.243, 0.812, 0.431), motion: Motion::Steady(0.8) }),
            Self::Working => Some(Glow {
                colour: (0.910, 0.773, 0.278),
                motion: Motion::Swell { low: 0.3, rise: ms(1800), fall: ms(900) },
            }),
            Self::Attention => Some(Glow {
                colour: (0.933, 0.231, 0.231),
                motion: Motion::Swell { low: 0.4, rise: ms(900), fall: ms(600) },
            }),
        }
    }

    /// What the tray tooltip says: the English text, which the window translates when it sends it (`TrayConfig::translate`).
    pub fn describe(self) -> &'static str {
        match self {
            Self::Quiet => tr_key("Nothing running"),
            Self::Done => tr_key("Sessions open, work finished"),
            Self::Working => tr_key("A project is working"),
            Self::Attention => tr_key("A session needs your input"),
        }
    }
}

/// The app state is the most urgent of the project states: needs input > working > finished > nothing.
pub fn strongest(states: impl IntoIterator<Item = AppState>) -> AppState {
    states.into_iter().max().unwrap_or(AppState::Quiet)
}

/// Draws pictures: the icon, loaded and scaled once, over a glow.
pub struct Painter {
    side: u32,
    /// `None`: the icon could not be loaded, so no picture can be drawn and the plain icon is named instead.
    icon: Option<Pixmap>,
    /// The icon is a picture given as bytes that decoded (`load_bytes`: the picture of the window's style), not the
    /// built-in one: the quiet state shows it too, where the built-in look names the plain theme icon.
    own: bool,
}

impl Painter {
    /// `png`: the icon file, or the built-in one.
    pub fn load(side: u32, png: Option<&Path>) -> Self {
        let bytes = match png {
            Some(path) => std::fs::read(path).ok(),
            None => Some(ICON_PNG.to_vec()),
        };
        Self { side, icon: bytes.and_then(|bytes| scaled_icon(&bytes, side)), own: false }
    }

    /// The side of the pictures this painter makes.
    pub fn side(&self) -> u32 { self.side }

    /// `png`: the bytes of the icon file, or (`None`) the built-in one. A picture that does not decode is the built-in one
    /// too: the tray never shows a hole for a file of the owner's.
    pub fn load_bytes(side: u32, png: Option<&[u8]>) -> Self {
        let own = png.and_then(|bytes| scaled_icon(bytes, side));
        Self { side, own: own.is_some(), icon: own.or_else(|| scaled_icon(ICON_PNG, side)) }
    }

    /// The glow with the icon over it. `None` glow: the icon alone. `None`: no icon to draw.
    pub fn render(&self, glow: Option<&Glow>, frame: u32) -> Option<Pixmap> {
        let icon = self.icon.as_ref()?;
        let mut pixmap = Pixmap::new(self.side, self.side)?;
        if let Some(glow) = glow {
            glow.paint(&mut pixmap, frame);
        }
        pixmap.draw_pixmap(0, 0, icon.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        Some(pixmap)
    }

    /// The picture of `glow` at `frame`, as the protocol wants it.
    pub fn draw(&self, glow: Option<&Glow>, frame: u32) -> Option<Picture> {
        let pixmap = self.render(glow, frame)?;
        Some(Picture::Pixels { side: self.side as i32, argb: tray_pixels(&pixmap) })
    }

    /// What the tray shows for `state` at `frame`. Without a glow the panel shows the plain theme icon by its name — or,
    /// when the icon is a picture of the window's style (`own`), that picture alone, so the style's icon is seen in the
    /// quiet state as well. If the picture cannot be drawn, the plain theme icon is named.
    pub fn picture(&self, state: AppState, frame: u32, plain: &str) -> Picture {
        let drawn = match state.glow() {
            Some(glow) => self.draw(Some(&glow), frame),
            None if self.own => self.draw(None, frame),
            None => None,
        };
        drawn.unwrap_or_else(|| Picture::Name(plain.to_owned()))
    }
}

fn scaled_icon(png: &[u8], side: u32) -> Option<Pixmap> {
    let source = Pixmap::decode_png(png).ok()?;
    let mut icon = Pixmap::new(side, side)?;
    // 2:1 by bilinear sampling is exactly the average of each 2x2 block, like cairo's best filter at half size
    let quality = match source.width() {
        w if w == side => FilterQuality::Nearest,
        w if w == side * 2 => FilterQuality::Bilinear,
        _ => FilterQuality::Bicubic,
    };
    let scale = Transform::from_scale(side as f32 / source.width() as f32, side as f32 / source.height() as f32);
    icon.draw_pixmap(0, 0, source.as_ref(), &PixmapPaint { quality, ..PixmapPaint::default() }, scale, None);
    Some(icon)
}

/// The pixels of `pixmap`, row by row, as the tray protocol wants them.
pub fn tray_pixels(pixmap: &Pixmap) -> Vec<u8> {
    pixmap.data().as_chunks::<4>().0.iter().flat_map(tray_pixel).collect()
}

/// One pixel as the tray protocol wants it — A, R, G, B bytes, colour not multiplied by alpha — from tiny-skia's
/// (R, G, B, A bytes, colour multiplied by alpha).
pub fn tray_pixel(&[r, g, b, a]: &[u8; 4]) -> [u8; 4] {
    let straight = |c: u8| {
        if a == 0 { 0 } else { ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8 }
    };
    [a, straight(r), straight(g), straight(b)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_priority_and_glow() {
        assert_eq!(strongest([AppState::Done, AppState::Working]), AppState::Working);
        assert_eq!(strongest([AppState::Working, AppState::Attention, AppState::Done]), AppState::Attention);
        assert_eq!(strongest([]), AppState::Quiet);
        // nothing running: the plain icon, no clock; finished: one picture, no clock; work and a question: a clock
        assert!(AppState::Quiet.glow().is_none());
        assert_eq!(AppState::Done.glow().and_then(|g| g.interval()), None);
        assert!(AppState::Working.glow().and_then(|g| g.interval()).is_some());
        assert!(AppState::Attention.glow().and_then(|g| g.interval()).is_some());
    }

    #[test]
    fn colours_and_motions_are_the_originals() {
        let working = AppState::Working.glow().unwrap();
        assert_eq!(working.colour, (0.910, 0.773, 0.278));
        let ms = Duration::from_millis;
        assert_eq!(working.motion, Motion::Swell { low: 0.3, rise: ms(1800), fall: ms(900) });
        assert_eq!(AppState::Attention.glow().unwrap().motion, Motion::Swell { low: 0.4, rise: ms(900), fall: ms(600) });
        assert_eq!(AppState::Done.glow().unwrap().motion, Motion::Steady(0.8));
        assert_eq!(AppState::Quiet.describe(), "Nothing running");
        assert_eq!(AppState::Attention.describe(), "A session needs your input");
    }

    #[test]
    fn pixels_go_out_as_straight_argb_bytes() {
        // opaque: R=10 G=20 B=30 A=FF goes out as A R G B
        assert_eq!(tray_pixel(&[0x10, 0x20, 0x30, 0xFF]), [0xFF, 0x10, 0x20, 0x30]);
        // half transparent red, multiplied (0x80 * 0x80 / 0xFF = 0x40): the colour comes back unmultiplied
        assert_eq!(tray_pixel(&[0x40, 0x00, 0x00, 0x80]), [0x80, 0x80, 0x00, 0x00]);
        assert_eq!(tray_pixel(&[0, 0, 0, 0]), [0, 0, 0, 0]);
    }

    #[test]
    fn a_picture_is_the_icon_over_a_glow() {
        let painter = Painter::load(SIDE, None);
        let glow = AppState::Working.glow().unwrap();
        let (dim, bright) = (glow.frame(Duration::ZERO), glow.frame(Duration::from_millis(1800)));
        let alpha_sum = |glow: Option<&Glow>, frame| match painter.draw(glow, frame) {
            Some(Picture::Pixels { side, argb }) => {
                assert_eq!(argb.len(), (side * side * 4) as usize);
                argb.as_chunks::<4>().0.iter().map(|p| u64::from(p[0])).sum::<u64>()
            }
            _ => panic!("no picture"),
        };
        let plain = alpha_sum(None, 0);
        assert!(plain > 0, "the icon is drawn");
        assert!(
            alpha_sum(Some(&glow), dim) > plain && alpha_sum(Some(&glow), bright) > alpha_sum(Some(&glow), dim),
            "the glow adds light around the icon, more when brighter"
        );
    }

    /// A picture of the window's style is the tray's icon in the quiet state too; the built-in look and a picture that
    /// does not decode keep naming the plain theme icon there.
    #[test]
    fn a_style_picture_is_shown_in_the_quiet_state_and_the_built_in_one_is_named() {
        let own = Painter::load_bytes(SIDE, Some(ICON_PNG));
        assert!(matches!(own.picture(AppState::Quiet, 0, "plain"), Picture::Pixels { side, .. } if side == SIDE as i32));
        assert_eq!(Painter::load_bytes(SIDE, None).picture(AppState::Quiet, 0, "plain"), Picture::Name("plain".into()));
        assert_eq!(Painter::load_bytes(SIDE, Some(b"not a png")).picture(AppState::Quiet, 0, "plain"), Picture::Name("plain".into()));
    }

    #[test]
    fn state_to_picture_table() {
        let painter = Painter::load(SIDE, None);
        // nothing running: the plain icon, by name
        assert_eq!(painter.picture(AppState::Quiet, 0, "plain"), Picture::Name("plain".into()));
        // every glowing state: pixels, the colour is not multiplied by alpha (the glow is not grey)
        for state in [AppState::Done, AppState::Working, AppState::Attention] {
            let glow = state.glow().unwrap();
            let Picture::Pixels { side, argb } = painter.picture(state, glow.frame(Duration::ZERO), "plain") else {
                panic!("{state:?}: no pixels")
            };
            assert_eq!(side, SIDE as i32);
            assert_eq!(argb.len(), (SIDE * SIDE * 4) as usize);
            // the glow alone, a pixel off the icon's centre: straight colour is the glow's own, within rounding
            let mut glow_only = Pixmap::new(SIDE, SIDE).unwrap();
            glow.paint(&mut glow_only, glow.frame(Duration::ZERO));
            let at = (SIDE as usize / 2) * SIDE as usize + 12;
            let pixel = tray_pixel(&glow_only.data().as_chunks::<4>().0[at]);
            assert!(pixel[0] > 0, "{state:?}: light in the middle row");
            let (r, g, b) = glow.colour;
            let near = |got: u8, want: f64| (f64::from(got) - want * 255.0).abs() <= 5.0;
            assert!(near(pixel[1], r) && near(pixel[2], g) && near(pixel[3], b), "{state:?}: {pixel:?}");
        }
        // an icon that cannot be loaded: the plain icon by name even for a glowing state
        let broken = Painter::load(SIDE, Some(Path::new("/nonexistent/rustam-tray/icon.png")));
        assert_eq!(broken.picture(AppState::Working, 8, "plain"), Picture::Name("plain".into()));
    }
}
