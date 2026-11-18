use rustam_glyphs::{Cell, CursorPaint, CursorShape, FontSpec, Glyphs, Underline};
use std::{fs, io::Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let family = args.get(1).map(String::as_str).unwrap_or("monospace");
    let px = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(15.4);
    let mut glyphs = Glyphs::new(FontSpec { family: family.into(), px })?;
    let m = glyphs.metrics();
    let lines = [
        "Latin: ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789",
        "Cyrillic: Привет, світ, ґ ї є — Русский українська",
        "Bold: The quick brown fox 0123456789",
        "Italic: The quick brown fox 0123456789",
        "┌───┬───┐  ┏━━━┳━━━┓  ╔═══╦═══╗",
        "│   │   │  ┃   ┃   ┃  ║   ║   ║",
        "└───┴───┘  ┗━━━┻━━━┛  ╚═══╩═══╝",
        "Blocks: █ ▀ ▄ ▌ ▐ ░ ▒ ▓ ▖ ▗ ▘ ▙",
        "Braille: ⣿ ⠁ ⠃ ⠇ ⡇ ⣇ ⣧ ⣷ ⣿",
        "Emoji: 😀 🔥 ✅",
        "CJK: 你好",
        "Powerline:    ",
        "Underline: single double curly dotted dashed",
        "Cursor: block",
        "Cursor: beam",
        "Cursor: underline",
        "Cursor: hollow block",
    ];
    let cols=80u16; let width=cols as usize*m.cell_w as usize; let height=lines.len()*m.cell_h as usize;
    let mut rgb=vec![0u8;width*height*3];
    for (row,line) in lines.iter().enumerate() {
        let mut cells=Vec::new(); let mut col=0u16;
        for ch in line.chars() {
            if col>=cols { break; }
            let wide=matches!(ch,'😀'|'🔥'|'✅'|'你'|'好');
            cells.push(Cell { col, c:ch, extra:&[], fg:[226,233,244], bg:[0,0,0], bold:row==2,
                italic:row==3, underline:if row==12 { match (col/11)%5 {0=>Underline::Single,1=>Underline::Double,
                    2=>Underline::Curly,3=>Underline::Dotted,_=>Underline::Dashed} } else {Underline::None},
                strike:false, wide });
            col+=if wide {2} else {1};
        }
        let cursor=if (13..=16).contains(&row) {Some(CursorPaint { col:8, shape:match row {13=>CursorShape::Block,
            14=>CursorShape::Beam,15=>CursorShape::Underline,_=>CursorShape::HollowBlock}, color:[13,142,203], wide:false })} else {None};
        let mut bgr=vec![0u8;width*m.cell_h as usize*4];
        glyphs.paint_row(&mut bgr,cols,[0,0,0],&cells,cursor);
        for y in 0..m.cell_h as usize { for x in 0..width {
            let src=(y*width+x)*4; let dst=((row*m.cell_h as usize+y)*width+x)*3;
            rgb[dst..dst+3].copy_from_slice(&[bgr[src+2],bgr[src+1],bgr[src]]);
        }}
    }
    fs::create_dir_all("/tmp/rustam-glyphs")?;
    let mut file=fs::File::create("/tmp/rustam-glyphs/sheet.ppm")?;
    write!(file,"P6\n{width} {height}\n255\n")?; file.write_all(&rgb)?;
    println!("/tmp/rustam-glyphs/sheet.ppm {width}x{height}; cell {}x{} baseline {}; cache {}",m.cell_w,m.cell_h,m.baseline,glyphs.cache_len());
    Ok(())
}
