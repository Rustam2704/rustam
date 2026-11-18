use crate::{CursorShape, Metrics, Underline};

#[allow(clippy::too_many_arguments)]
pub(crate) fn rect(buf: &mut [u8], cols: u16, m: Metrics, x0: u32, y0: u32, x1: u32, y1: u32, c: [u8;3]) {
    let width = cols as u32 * m.cell_w;
    for y in y0.min(m.cell_h)..y1.min(m.cell_h) { for x in x0.min(width)..x1.min(width) {
        let p = ((y*width+x)*4) as usize;
        buf[p..p+4].copy_from_slice(&[c[2],c[1],c[0],255]);
    }}
}
fn dot(buf: &mut [u8], cols: u16, m: Metrics, x: i32, y: i32, c: [u8;3]) {
    if x >= 0 && y >= 0 { rect(buf, cols, m, x as u32, y as u32, x as u32+1, y as u32+1, c); }
}
fn shade(buf: &mut [u8], cols: u16, m: Metrics, x0: u32, x1: u32, c: [u8;3], coverage: u16) {
    let width = cols as u32 * m.cell_w;
    for y in 0..m.cell_h { for x in x0..x1.min(width) {
        let p = ((y*width+x)*4) as usize;
        for k in 0..3 { let v = c[2-k] as u16*coverage + buf[p+k] as u16*(255-coverage); buf[p+k] = ((v+127)/255) as u8; }
    }}
}

// Bits: left, right, up, down. Every edge is drawn through the same integer center.
pub(crate) fn box_sides(ch: char) -> u8 {
    let u = ch as u32;
    match u {
        0x2500..=0x2501 | 0x2504..=0x2505 | 0x2508..=0x2509 | 0x254c..=0x254d | 0x2550 => 3,
        0x2502..=0x2503 | 0x2506..=0x2507 | 0x250a..=0x250b | 0x254e..=0x254f | 0x2551 => 12,
        0x250c..=0x250f | 0x2552..=0x2554 | 0x256d => 10,
        0x2510..=0x2513 | 0x2555..=0x2557 | 0x256e => 9,
        0x2514..=0x2517 | 0x2558..=0x255a | 0x2570 => 6,
        0x2518..=0x251b | 0x255b..=0x255d | 0x256f => 5,
        0x251c..=0x2523 | 0x255e..=0x2560 => 14,
        0x2524..=0x252b | 0x2561..=0x2563 => 13,
        0x252c..=0x2533 | 0x2564..=0x2566 => 11,
        0x2534..=0x253b | 0x2567..=0x2569 => 7,
        0x253c..=0x254b | 0x256a..=0x256c | 0x2571..=0x2573 => 15,
        0x2574 | 0x2578 => 1, 0x2575 | 0x2579 => 4,
        0x2576 | 0x257a => 2, 0x2577 | 0x257b => 8,
        0x257c | 0x257e => 3, 0x257d | 0x257f => 12,
        _ => 0,
    }
}
fn line_width(m: Metrics) -> u32 { ((m.cell_h as f64 / 16.0).round() as u32).max(1) }
#[allow(clippy::too_many_arguments)]
fn line(buf: &mut [u8], cols: u16, m: Metrics, x: u32, side: u8, thick: u32, c: [u8;3], double: bool) {
    let (cx,cy) = (x + m.cell_w/2, m.cell_h/2);
    if double {
        let sep = thick.max(1);
        for off in [-(sep as i32), sep as i32] {
            if side & 3 != 0 { let y = (cy as i32+off).max(0) as u32;
                if side&1 != 0 { rect(buf,cols,m,x,y,cx+1,y+thick,c); }
                if side&2 != 0 { rect(buf,cols,m,cx,y,x+m.cell_w,y+thick,c); }
            }
            if side & 12 != 0 { let xx = (cx as i32+off).max(0) as u32;
                if side&4 != 0 { rect(buf,cols,m,xx,0,xx+thick,cy+1,c); }
                if side&8 != 0 { rect(buf,cols,m,xx,cy,xx+thick,m.cell_h,c); }
            }
        }
    } else {
        let hy = cy.saturating_sub(thick/2); let vx = cx.saturating_sub(thick/2);
        if side&1 != 0 { rect(buf,cols,m,x,hy,cx+1,hy+thick,c); }
        if side&2 != 0 { rect(buf,cols,m,cx,hy,x+m.cell_w,hy+thick,c); }
        if side&4 != 0 { rect(buf,cols,m,vx,0,vx+thick,cy+1,c); }
        if side&8 != 0 { rect(buf,cols,m,vx,cy,vx+thick,m.cell_h,c); }
    }
}
fn diagonal(buf: &mut [u8], cols: u16, m: Metrics, x: u32, reverse: bool, c: [u8;3], thick: u32) {
    for y in 0..m.cell_h { let xx = (y * (m.cell_w-1) / (m.cell_h-1).max(1)) as i32;
        let xx = if reverse { m.cell_w as i32-1-xx } else { xx };
        for t in 0..thick { dot(buf,cols,m,x as i32+xx+t as i32,y as i32,c); }
    }
}
fn rounded(buf: &mut [u8], cols: u16, m: Metrics, x: u32, sides: u8, c: [u8;3], thick: u32) {
    let (cx,cy)=(m.cell_w as i32/2,m.cell_h as i32/2);
    let radius=(m.cell_w.min(m.cell_h)/3).max(1) as i32;
    let left=sides&1!=0; let up=sides&4!=0;
    let sx=if left {-1} else {1}; let sy=if up {-1} else {1};
    // Arc joins the vertical stem to the horizontal stem at their common center.
    let vx=cx; let hy=cy;
    if up { rect(buf,cols,m,x+vx as u32,0,x+vx as u32+thick,(cy-radius+1).max(0) as u32,c); }
    else { rect(buf,cols,m,x+vx as u32,(cy+radius).max(0) as u32,x+vx as u32+thick,m.cell_h,c); }
    if left { rect(buf,cols,m,x,hy as u32,x+(cx-radius+1).max(0) as u32,hy as u32+thick,c); }
    else { rect(buf,cols,m,x+(cx+radius).max(0) as u32,hy as u32,x+m.cell_w,hy as u32+thick,c); }
    for step in 0..=radius*8 {
        let theta=std::f64::consts::FRAC_PI_2*step as f64/(radius*8) as f64;
        let ax=(radius as f64*(1.0-theta.cos())).round() as i32;
        let ay=(radius as f64*(1.0-theta.sin())).round() as i32;
        let px=cx+sx*ax; let py=cy+sy*ay;
        for t in 0..thick { dot(buf,cols,m,x as i32+px+t as i32,py,c); }
    }
}
fn heavy_sides(u: u32, sides: u8) -> u8 {
    const L:u8=1; const R:u8=2; const U:u8=4; const D:u8=8;
    match u {
        0x2501|0x2503|0x2505|0x2507|0x2509|0x250b|0x254d|0x254f|0x2578..=0x257b => sides,
        0x250c..=0x251b => match (u-0x250c)%4 {1=>sides&(L|R),2=>sides&(U|D),3=>sides,_=>0},
        0x251c..=0x2523 => [0,R,U,D,U|D,R|U,R|D,R|U|D][(u-0x251c) as usize],
        0x2524..=0x252b => [0,L,U,D,U|D,L|U,L|D,L|U|D][(u-0x2524) as usize],
        0x252c..=0x2533 => [0,L,R,L|R,D,L|D,R|D,L|R|D][(u-0x252c) as usize],
        0x2534..=0x253b => [0,L,R,L|R,U,L|U,R|U,L|R|U][(u-0x2534) as usize],
        0x253c..=0x254b => [0,L,R,L|R,U,D,U|D,L|U,R|U,L|D,R|D,L|R|U,L|R|D,L|U|D,R|U|D,L|R|U|D][(u-0x253c) as usize],
        0x257c => R, 0x257d => D, 0x257e => L, 0x257f => U,
        _ => 0,
    }
}
fn double_sides(u: u32, sides: u8) -> u8 {
    const H:u8=3; const V:u8=12;
    match u {
        0x2550..=0x2551|0x2554|0x2557|0x255a|0x255d|0x2560|0x2563|0x2566|0x2569|0x256c => sides,
        0x2552|0x2555|0x2558|0x255b|0x255e|0x2561|0x2564|0x2567|0x256a => sides&H,
        0x2553|0x2556|0x2559|0x255c|0x255f|0x2562|0x2565|0x2568|0x256b => sides&V,
        _ => 0,
    }
}
fn box_char(buf: &mut [u8], cols: u16, m: Metrics, x: u32, ch: char, c: [u8;3]) {
    let u = ch as u32;
    let sides = box_sides(ch);
    let thin = line_width(m);
    if (0x256d..=0x2570).contains(&u) { rounded(buf,cols,m,x,sides,c,thin); return; }
    if (0x2571..=0x2573).contains(&u) {
        if u != 0x2572 { diagonal(buf,cols,m,x,true,c,thin); }
        if u != 0x2571 { diagonal(buf,cols,m,x,false,c,thin); }
        return;
    }
    let heavy=heavy_sides(u,sides); let double=double_sides(u,sides);
    let thick=if heavy!=0 {thin*2} else {thin};
    if matches!(u,0x2504..=0x250b|0x254c..=0x254f) {
        let n = if (0x2504..=0x2507).contains(&u) {3} else if (0x2508..=0x250b).contains(&u) {4} else {2};
        if sides & 3 != 0 { for i in 0..n { let a=x+2*i*m.cell_w/(2*n-1); let b=if i==n-1 {x+m.cell_w} else {x+((2*i+1)*m.cell_w/(2*n-1)).max(1)}; rect(buf,cols,m,a,m.cell_h/2,b,m.cell_h/2+thick,c); } }
        else { for i in 0..n { let a=2*i*m.cell_h/(2*n-1); let b=if i==n-1 {m.cell_h} else {((2*i+1)*m.cell_h/(2*n-1)).max(1)}; rect(buf,cols,m,x+m.cell_w/2,a,x+m.cell_w/2+thick,b,c); } }
    } else {
        line(buf,cols,m,x,sides & !(heavy|double),thin,c,false);
        if heavy!=0 { line(buf,cols,m,x,heavy,thin*2,c,false); }
        if double!=0 { line(buf,cols,m,x,double,thin,c,true); }
    }
}
fn block(buf: &mut [u8], cols: u16, m: Metrics, x: u32, ch: char, fg: [u8;3]) {
    let u = ch as u32; let w=m.cell_w; let h=m.cell_h;
    match u {
        0x2580 => rect(buf,cols,m,x,0,x+w,h/2,fg),
        0x2581..=0x2587 => { let n=u-0x2580; rect(buf,cols,m,x,h-(h*n).div_ceil(8),x+w,h,fg); },
        0x2588 => rect(buf,cols,m,x,0,x+w,h,fg),
        0x2589..=0x258f => { let n=0x2590-u; rect(buf,cols,m,x,0,x+(w*n).div_ceil(8),h,fg); },
        0x2590 => rect(buf,cols,m,x+w/2,0,x+w,h,fg),
        0x2591..=0x2593 => shade(buf,cols,m,x,x+w,fg, [64,128,192][(u-0x2591) as usize]),
        0x2594 => rect(buf,cols,m,x,0,x+w,h.div_ceil(8),fg),
        0x2595 => rect(buf,cols,m,x+w-w.div_ceil(8),0,x+w,h,fg),
        0x2596..=0x259f => {
            let mask=[4,8,1,13,9,7,11,2,6,14][(u-0x2596) as usize];
            for q in 0..4 { if mask & (1<<q) != 0 { let xx=if q%2==0 {x} else {x+w/2}; let yy=if q<2 {0} else {h/2};
                rect(buf,cols,m,xx,yy,if q%2==0 {x+w/2} else {x+w},if q<2 {h/2} else {h},fg); } }
        }
        _ => {}
    }
}
fn braille(buf: &mut [u8], cols: u16, m: Metrics, x: u32, ch: char, fg: [u8;3]) {
    let bits=ch as u32-0x2800;
    let d=(m.cell_w/5).max(1).min((m.cell_h/9).max(1));
    let xs=[x+m.cell_w/3,x+2*m.cell_w/3];
    let ys=[m.cell_h/8,m.cell_h*3/8,m.cell_h*5/8,m.cell_h*7/8];
    for (i,(col,row)) in [(0,0),(0,1),(0,2),(1,0),(1,1),(1,2),(0,3),(1,3)].iter().enumerate() {
        if bits & (1<<i)!=0 { rect(buf,cols,m,xs[*col],ys[*row],xs[*col]+d,ys[*row]+d,fg); }
    }
}
fn powerline(buf: &mut [u8], cols: u16, m: Metrics, x: u32, ch: char, fg: [u8;3]) {
    let w=m.cell_w as i32; let h=m.cell_h as i32;
    for y in 0..h { let inset=(2*y+1-h).abs()*w/(h.max(1)); // 0 at the middle row, the full width at the top and bottom edges
        let (a,b)=match ch { '\u{e0b0}' => (0,w-inset), '\u{e0b1}' => (w-inset-1,w-inset), '\u{e0b2}' => (inset,w), _ => (inset,inset+1) };
        if a<b { rect(buf,cols,m,x+a as u32,y as u32,x+b as u32,(y+1) as u32,fg); }
    }
}
pub(crate) fn special(buf: &mut [u8], cols: u16, m: Metrics, x: u32, ch: char, fg: [u8;3], _bg: [u8;3]) -> bool {
    match ch as u32 {
        0x2500..=0x257f => box_char(buf,cols,m,x,ch,fg),
        0x2580..=0x259f => block(buf,cols,m,x,ch,fg),
        0x2800..=0x28ff => braille(buf,cols,m,x,ch,fg),
        0xe0b0..=0xe0b3 => powerline(buf,cols,m,x,ch,fg),
        _ => return false,
    }
    true
}
pub(crate) fn missing(buf: &mut [u8], cols: u16, m: Metrics, x: u32, fg: [u8;3]) {
    let t=line_width(m); let y=m.baseline.saturating_sub(m.cell_h*3/4);
    rect(buf,cols,m,x+1,y,x+m.cell_w-1,y+t,fg);
    rect(buf,cols,m,x+1,m.cell_h-t-1,x+m.cell_w-1,m.cell_h-1,fg);
    rect(buf,cols,m,x+1,y,x+1+t,m.cell_h-1,fg);
    rect(buf,cols,m,x+m.cell_w-t-2,y,x+m.cell_w-1,m.cell_h-1,fg);
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn decoration(buf: &mut [u8], cols: u16, m: Metrics, x: u32, cells: u32, under: Underline, strike: bool, fg: [u8;3]) {
    let t=line_width(m); let w=m.cell_w*cells; let y=(m.baseline+t).min(m.cell_h.saturating_sub(t));
    match under {
        Underline::None => {},
        Underline::Single => rect(buf,cols,m,x,y,x+w,y+t,fg),
        Underline::Double => { rect(buf,cols,m,x,y,x+w,y+t,fg); rect(buf,cols,m,x,(y+2*t).min(m.cell_h-1),x+w,(y+3*t).min(m.cell_h),fg); },
        Underline::Curly => { for xx in 0..w { let yy=y+if (xx/(t*2).max(1)).is_multiple_of(2) {0} else {t}; rect(buf,cols,m,x+xx,yy,x+xx+1,(yy+t).min(m.cell_h),fg); } },
        Underline::Dotted => { for xx in (0..w).step_by((t*3) as usize) { rect(buf,cols,m,x+xx,y,x+xx+t,y+t,fg); } },
        Underline::Dashed => { for xx in (0..w).step_by((t*6) as usize) { rect(buf,cols,m,x+xx,y,x+xx+3*t,y+t,fg); } },
    }
    if strike { let yy=m.baseline.saturating_sub(m.cell_h/3); rect(buf,cols,m,x,yy,x+w,yy+t,fg); }
}
pub(crate) fn cursor(buf: &mut [u8], cols: u16, m: Metrics, x: u32, cells: u32, shape: CursorShape, c: [u8;3]) {
    let w=m.cell_w*cells; let t=line_width(m).max(2);
    match shape {
        CursorShape::Block => rect(buf,cols,m,x,0,x+w,m.cell_h,c),
        CursorShape::Beam => rect(buf,cols,m,x,0,x+t,m.cell_h,c),
        CursorShape::Underline => rect(buf,cols,m,x,m.cell_h-t,x+w,m.cell_h,c),
        CursorShape::HollowBlock => { rect(buf,cols,m,x,0,x+w,t,c); rect(buf,cols,m,x,m.cell_h-t,x+w,m.cell_h,c);
            rect(buf,cols,m,x,0,x+t,m.cell_h,c); rect(buf,cols,m,x+w-t,0,x+w,m.cell_h,c); },
    }
}
