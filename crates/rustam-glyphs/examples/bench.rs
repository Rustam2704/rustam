use rustam_glyphs::{Cell, FontSpec, Glyphs, Underline};
use std::time::Instant;

fn main() -> Result<(), String> {
    let mut glyphs=Glyphs::new(FontSpec { family:"monospace".into(), px:15.4 })?;
    let m=glyphs.metrics(); let cols=200u16;
    let cells:Vec<_>=(0..cols).map(|col| Cell { col, c:char::from(b'A'+(col%26) as u8), extra:&[],
        fg:[230,230,230], bg:[0,0,0], bold:false, italic:false, underline:Underline::None, strike:false, wide:false }).collect();
    let mut row=vec![0u8;cols as usize*m.cell_w as usize*m.cell_h as usize*4];
    glyphs.paint_row(&mut row,cols,[0;3],&cells,None);
    let rounds=3000;
    let start=Instant::now();
    for _ in 0..rounds { glyphs.paint_row(&mut row,cols,[0;3],&cells,None); std::hint::black_box(&row); }
    let us=start.elapsed().as_secs_f64()*1_000_000.0/rounds as f64;
    let screens=40;
    let start=Instant::now();
    for _ in 0..screens { for _ in 0..53 { glyphs.paint_row(&mut row,cols,[0;3],&cells,None); std::hint::black_box(&row); } }
    let ms=start.elapsed().as_secs_f64()*1000.0/screens as f64;
    println!("warm 200-cell row: {us:.2} us; measured 200x53 screen: {ms:.2} ms; cache {}",glyphs.cache_len());
    Ok(())
}
