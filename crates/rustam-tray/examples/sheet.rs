//! Not a check: writes the pictures of every state side by side, as the panel gets them, for looking at an effect
//! without installing it. No bus. `cargo run -p rustam-tray --example sheet [out.ppm] [icon.png]`
use std::{fs, io::Write, path::PathBuf, time::Duration};

use rustam_tray::{AppState, icon::Painter};

const SIDE: u32 = 64;
const COLUMNS: u32 = 14;
const GAP: u32 = 6;
/// Milliseconds between neighbours: 2.8 s, a little more than one swell of the slowest state.
const STEP_MS: u64 = 200;

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let out = args.next().map_or_else(|| PathBuf::from("/tmp/rustam-tray/sheet.ppm"), PathBuf::from);
    let png = args.next().map(PathBuf::from);
    let painter = Painter::load(SIDE, png.as_deref());
    let states = [AppState::Quiet, AppState::Working, AppState::Attention, AppState::Done];
    let cell = SIDE + GAP;
    let (width, height) = (COLUMNS * cell + GAP, states.len() as u32 * cell + GAP);
    // a dark panel
    let background = [22.0, 22.0, 25.0];
    let mut rgb = [22u8, 22, 25].repeat((width * height) as usize);
    for (row, state) in states.iter().enumerate() {
        let glow = state.glow();
        for column in 0..COLUMNS {
            let frame = glow.map_or(0, |g| g.frame(Duration::from_millis(STEP_MS * u64::from(column))));
            let Some(picture) = painter.render(glow.as_ref(), frame) else {
                eprintln!("no icon to draw");
                std::process::exit(1);
            };
            for (i, pixel) in picture.data().as_chunks::<4>().0.iter().enumerate() {
                let (x, y) = (GAP + column * cell + i as u32 % SIDE, GAP + row as u32 * cell + i as u32 / SIDE);
                let at = ((y * width + x) * 3) as usize;
                // premultiplied source over the panel
                let keep = 1.0 - f32::from(pixel[3]) / 255.0;
                for c in 0..3 {
                    rgb[at + c] = (f32::from(pixel[c]) + background[c] * keep).round().min(255.0) as u8;
                }
            }
        }
    }
    if let Some(dir) = out.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = fs::File::create(&out)?;
    write!(file, "P6\n{width} {height}\n255\n")?;
    file.write_all(&rgb)?;
    println!("{} ({width}x{height}; rows: quiet, working, attention, done; {COLUMNS} frames {STEP_MS} ms apart)", out.display());
    Ok(())
}
