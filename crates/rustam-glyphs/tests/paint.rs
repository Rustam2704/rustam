use rustam_glyphs::{Cell, CursorPaint, CursorShape, FontSpec, Glyphs, Underline};

fn cell(col: u16, c: char) -> Cell<'static> {
    Cell { col, c, extra: &[], fg: [255;3], bg: [0;3], bold: false, italic: false,
        underline: Underline::None, strike: false, wide: false }
}
fn pixel(buf: &[u8], w: usize, x: usize, y: usize) -> bool { buf[(y*w+x)*4] != 0 }

#[test]
fn box_edges_match_all_128_side_masks() {
    // Each quartet of corners and each tee/cross family has the same edge mask.
    fn sides(u: u32) -> u8 { match u {
        0x2500..=0x2501|0x2504..=0x2505|0x2508..=0x2509|0x254c..=0x254d|0x2550 => 3,
        0x2502..=0x2503|0x2506..=0x2507|0x250a..=0x250b|0x254e..=0x254f|0x2551 => 12,
        0x250c..=0x250f|0x2552..=0x2554|0x256d => 10,
        0x2510..=0x2513|0x2555..=0x2557|0x256e => 9,
        0x2514..=0x2517|0x2558..=0x255a|0x2570 => 6,
        0x2518..=0x251b|0x255b..=0x255d|0x256f => 5,
        0x251c..=0x2523|0x255e..=0x2560 => 14,
        0x2524..=0x252b|0x2561..=0x2563 => 13,
        0x252c..=0x2533|0x2564..=0x2566 => 11,
        0x2534..=0x253b|0x2567..=0x2569 => 7,
        0x253c..=0x254b|0x256a..=0x256c|0x2571..=0x2573 => 15,
        0x2574|0x2578 => 1, 0x2575|0x2579 => 4,
        0x2576|0x257a => 2, 0x2577|0x257b => 8,
        0x257c|0x257e => 3, 0x257d|0x257f => 12,
        _ => unreachable!(), } }
    for (w,h) in [(9,19),(10,20),(13,27)] {
        // The public metrics come from the font. Test the same geometry by scaling the
        // requested size until the requested cell size is represented where possible.
        for u in 0x2500..=0x257f {
            let mut buf=vec![0; (w*h*4) as usize];
            rustam_glyphs::test_paint_special(&mut buf,w,h,char::from_u32(u).unwrap());
            let expect=sides(u);
            let edges=[(0..h).any(|y|pixel(&buf,w as usize,0,y as usize)),
                (0..h).any(|y|pixel(&buf,w as usize,(w-1) as usize,y as usize)),
                (0..w).any(|x|pixel(&buf,w as usize,x as usize,0)),
                (0..w).any(|x|pixel(&buf,w as usize,x as usize,(h-1) as usize))];
            for (i,painted) in edges.into_iter().enumerate() { assert_eq!(painted,expect&(1<<i)!=0,"U+{u:04X} {w}x{h} side {i}"); }
        }
    }
}

#[test]
fn cells_cache_and_cursor() {
    let mut g=Glyphs::new(FontSpec { family: "monospace".into(), px: 15.4 }).unwrap();
    let m=g.metrics(); let cols=4;
    let mut buf=vec![0; cols as usize*m.cell_w as usize*m.cell_h as usize*4];
    let mut cells=[cell(0,'A'),cell(1,'B'),cell(2,'C')]; cells[1].bg=[10,20,30];
    g.paint_row(&mut buf,cols,[1,2,3],&cells,None);
    assert_eq!(&buf[(m.cell_w as usize*4)..][..4],&[10,20,30,255]);
    let count=g.cache_len(); assert!(count>=3);
    g.paint_row(&mut buf,cols,[1,2,3],&cells,None); assert_eq!(g.cache_len(),count);
    let only=[cell(0,'W')];
    g.paint_row(&mut buf,cols,[0,0,0],&only,None);
    for y in 0..m.cell_h { for x in m.cell_w..4*m.cell_w {
        let p=((y*4*m.cell_w+x)*4) as usize; assert_eq!(&buf[p..p+3],&[0,0,0]);
    }}
    g.paint_row(&mut buf,cols,[0;3],&cells,Some(CursorPaint { col:3, shape:CursorShape::Block, color:[8,9,10], text:[0;3], wide:false }));
    for y in 0..m.cell_h { for x in 3*m.cell_w..4*m.cell_w {
        let p=((y*4*m.cell_w+x)*4) as usize; assert_eq!(&buf[p..p+3],&[8,9,10]);
    }}
}

/// The character under a block cursor is drawn in the cursor's text colour, not in the cell's background: on a cell
/// with a coloured background the letter keeps the cursor's text colour (VTE's `set_color_cursor_foreground`).
#[test]
fn the_letter_under_a_block_cursor_takes_the_cursors_text_color() {
    let mut g=Glyphs::new(FontSpec { family: "monospace".into(), px: 15.4 }).unwrap();
    let m=g.metrics(); let cols=2;
    let mut buf=vec![0; cols as usize*m.cell_w as usize*m.cell_h as usize*4];
    let mut cells=[cell(0,'W')]; cells[0].bg=[0,0,200]; cells[0].fg=[0,200,0];
    let (fill,text)=([240,240,240],[200,0,0]);
    g.paint_row(&mut buf,cols,[0;3],&cells,Some(CursorPaint { col:0, shape:CursorShape::Block, color:fill, text, wide:false }));
    let mut seen=std::collections::HashSet::new();
    for y in 0..m.cell_h { for x in 0..m.cell_w {
        let p=((y*cols as u32*m.cell_w+x)*4) as usize; seen.insert([buf[p],buf[p+1],buf[p+2]]);
    }}
    assert!(seen.contains(&text),"the letter's own pixels are the cursor's text colour: {seen:?}");
    assert!(seen.contains(&fill),"the rest of the cell is the cursor: {seen:?}");
    assert!(!seen.contains(&cells[0].bg) && !seen.contains(&cells[0].fg),"neither the cell's background nor its text colour: {seen:?}");
}

#[test]
fn blocks_and_braille() {
    let (w,h)=(10,20);
    let mut buf=vec![0;w*h*4];
    for (ch,region) in [('█',(0,0,w,h)),('▀',(0,0,w,h/2)),('▄',(0,h/2,w,h)),('▌',(0,0,w/2,h)),('▐',(w/2,0,w,h))] {
        buf.fill(0); rustam_glyphs::test_paint_special(&mut buf,w as u32,h as u32,ch);
        for y in 0..h { for x in 0..w { assert_eq!(pixel(&buf,w,x,y),x>=region.0&&x<region.2&&y>=region.1&&y<region.3,"{ch} {x},{y}"); } }
    }
    buf.fill(0); rustam_glyphs::test_paint_special(&mut buf,w as u32,h as u32,'⣿');
    let mut components=0;
    for y in 0..h { for x in 0..w { if pixel(&buf,w,x,y) && (x==0 || !pixel(&buf,w,x-1,y)) && (y==0 || !pixel(&buf,w,x,y-1)) { components+=1; } } }
    assert_eq!(components,8);
}

#[test]
fn neighboring_lines_keep_the_same_center_and_thickness() {
    for (w,h) in [(9,19),(10,20),(13,27)] {
        let mut a=vec![0;w*h*4]; let mut b=vec![0;w*h*4];
        rustam_glyphs::test_paint_special(&mut a,w as u32,h as u32,'│');
        rustam_glyphs::test_paint_special(&mut b,w as u32,h as u32,'│');
        for x in 0..w { assert_eq!(pixel(&a,w,x,h-1),pixel(&b,w,x,0)); }
        a.fill(0); b.fill(0);
        rustam_glyphs::test_paint_special(&mut a,w as u32,h as u32,'─');
        rustam_glyphs::test_paint_special(&mut b,w as u32,h as u32,'─');
        for y in 0..h { assert_eq!(pixel(&a,w,w-1,y),pixel(&b,w,0,y)); }
    }
}

/// The row is R, G, B, A, the canvas's own order: a red letter, a red shade and a red emoji come out red, not blue,
/// on the row's background in the same order. A swap left anywhere (fill, cell background, mask, shade, FreeType's
/// B, G, R, A colour image) shows here as blue.
#[test]
fn the_row_is_red_green_blue_alpha() {
    let mut g=Glyphs::new(FontSpec { family: "monospace".into(), px: 15.4 }).unwrap();
    let m=g.metrics(); let cols=4u16; let width=cols as usize*m.cell_w as usize;
    let mut buf=vec![0; width*m.cell_h as usize*4];
    let red=|c: char, col: u16| Cell { fg: [220,0,0], bg: [0,0,90], ..cell(col,c) };
    let mut cells=[red('M',0), red('░',1), red('🍎',2)];
    // the apple stands on black, so only its own pixels count
    cells[2].wide=true; cells[2].bg=[0;3];
    g.paint_row(&mut buf,cols,[0,0,90],&cells,None);
    let sum=|x0: usize, x1: usize| { let mut s=[0u64;4]; for y in 0..m.cell_h as usize { for x in x0..x1 {
        for (k,v) in s.iter_mut().enumerate() { *v+=u64::from(buf[(y*width+x)*4+k]); } } } s };
    let cw=m.cell_w as usize;
    // every pixel is opaque
    assert!(buf.chunks(4).all(|p| p[3]==255));
    // the letter: red ink over the blue background, no ink in the blue channel
    let letter=sum(0,cw);
    assert!(letter[0]>0 && letter[1]==0, "letter {letter:?}");
    assert!(buf.chunks(4).take(cw).all(|p| p[2]<=90), "the letter's ink adds no blue");
    // the shade: 64/255 of red over the background in every pixel
    for y in 0..m.cell_h as usize { for x in cw..2*cw {
        let p=&buf[(y*width+x)*4..][..4];
        assert_eq!(p, [55,0,67,255], "shade at {x},{y}");
    }}
    // the apple (Noto Color Emoji draws it red): more red than blue
    let apple=sum(2*cw,4*cw);
    if fontconfig_has_colour_emoji() { assert!(apple[0]>apple[2]+apple[2]/2, "apple {apple:?}"); }
}

fn fontconfig_has_colour_emoji() -> bool { rustam_glyphs::color_picture('🍎', 32).is_some() }
