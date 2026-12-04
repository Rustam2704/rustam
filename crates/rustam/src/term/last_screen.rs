//! The picture of the last screen of an ended session, made from its journal record alone: no socket, no
//! session process. It is the picture the terminal node draws (the same core, palette, font and cell size), so the
//! card of an ended session shows the screen as the live tab showed it.

use rustam_client::journal::LastScreen;
use rustam_glyphs::Glyphs;
use rustam_term::{Frame, TermCore};

use super::image::Image;
use super::{Stats, palette};

/// A finished picture: `width` x `height` pixels, rows top to bottom, four bytes per pixel in the order R, G, B, A
/// (A = 255), as the node's own picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenPicture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// The size of one cell in pixels (the picture is `cols * cell_w` wide, `rows * cell_h` high).
    pub cell_w: u32,
    pub cell_h: u32,
}

/// Draws `screen` with the font and cell size of `glyphs` (the node's: `glyphs_at(look, scale120, font_scale)`)
/// and the node's palette. The record's stream is fed to an empty core of `screen.cols` x `screen.rows`, every row
/// is painted, and no cursor is shown (the program has ended). The caller owns the scaling of the picture to the
/// card.
pub fn render(screen: &LastScreen, glyphs: &mut Glyphs) -> ScreenPicture {
    let (cols, rows) = (screen.cols.max(1), screen.rows.max(1));
    let mut core = TermCore::new(cols, rows, 0, palette::palette());
    core.feed(&screen.bytes);
    // The cursor of the ended program is not drawn.
    core.feed(b"\x1b[?25l");
    let mut image = Image::new(cols, rows, glyphs.metrics());
    let frame = Frame { rows: (0..rows).collect(), full: true, shift_bottom: rows, ..Frame::default() };
    image.apply(&core, &frame, glyphs, false, &Stats::default());
    let [(_, head), (_, tail)] = image.parts();
    ScreenPicture { width: image.width(), height: image.height(), rgba: [head, tail].concat(), cell_w: image.cell_w, cell_h: image.cell_h }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyphs() -> Glyphs {
        super::super::glyphs_at(&super::super::Look::default(), 120, 1.0).unwrap()
    }

    /// Whether the cell (`row`, `col`) holds a pixel of `color`, and how many pixels differ from the background.
    fn cell_pixels(p: &ScreenPicture, row: u32, col: u32, color: [u8; 3]) -> (bool, usize) {
        let (mut found, mut other) = (false, 0);
        for y in row * p.cell_h..(row + 1) * p.cell_h {
            for x in col * p.cell_w..(col + 1) * p.cell_w {
                let at = ((y * p.width + x) * 4) as usize;
                let px = &p.rgba[at..at + 4];
                assert_eq!(px[3], 255, "opaque");
                found |= px[..3] == color;
                other += usize::from(px[..3] != rustam_style::Role::TermBackground.rgb());
            }
        }
        (found, other)
    }

    #[test]
    fn a_coloured_line_is_drawn_in_its_colour_on_the_background() {
        let mut g = glyphs();
        let screen = LastScreen { cols: 10, rows: 3, bytes: b"\x1b[0m\x1b[H\x1b[0;31mWWW\x1b[0m".to_vec() };
        let p = render(&screen, &mut g);
        assert_eq!((p.width, p.height), (10 * g.metrics().cell_w, 3 * g.metrics().cell_h));
        assert_eq!(p.rgba.len(), (p.width * p.height * 4) as usize);
        let red = rustam_style::Role::ansi(1).rgb();
        for col in 0..3 {
            let (found, other) = cell_pixels(&p, 0, col, red);
            assert!(found, "no text-coloured pixel in cell {col} of the line");
            assert!(other > 0);
        }
        // Empty cells, in the line and below it, are the background.
        for (row, col) in [(0, 5), (0, 9), (1, 0), (2, 9)] {
            assert_eq!(cell_pixels(&p, row, col, red), (false, 0), "cell ({row}, {col}) is not background");
        }
    }
}
