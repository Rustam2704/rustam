//! The window's picture and the shm buffers that carry it to the compositor (decision d117, step K1).
//!
//! * `Chain.picture` is the one truth of what the window looks like: premultiplied R G B A bytes the content draws into
//!   (`app::Canvas` over `picture_mut`). One chain per buffer size; a new size replaces it whole.
//! * The compositor gets the picture in shm buffers, `wl_shm` ARGB8888 (bytes B G R A), the one format every compositor
//!   has. There are as many buffers as the compositor keeps busy: KWin holds the one shown until the next commit (two
//!   in turn), mutter and wlroots let it go once read (one). Each remembers what changed since it was last written
//!   (`stale`); `take` brings a free one up to date for its `stale` and the frame's damage, and the window attaches it.
//! * A buffer is free when sctk has seen its `wl_buffer.release` (that event wakes the loop): nothing here polls or
//!   waits. All busy and `MAX_BUFFERS` made: the commit is dropped and the damage stays pending.
//! * The bookkeeping (which buffer, what is stale, what is counted) does not know Wayland: it runs over any `Held`
//!   buffer, so tests drive it with buffers that act as each compositor does.

use smithay_client_toolkit::shm::Shm;
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use wayland_client::protocol::wl_shm;

use crate::app::{Rect, Size, Target, area_outside, merge_damage};

/// One buffer the compositor may hold.
pub trait Held {
    /// The buffer's bytes (B G R A, rows of the chain's width) while the compositor does not hold it; `None` while it does.
    fn bytes(&mut self) -> Option<&mut [u8]>;
}

/// More buffers than this are never made: the compositor holds at most the one shown, the one it will show next and one
/// in flight.
pub const MAX_BUFFERS: usize = 6;

struct Slot<B> {
    buf: B,
    /// What changed since this buffer was last written (rectangles that do not overlap); empty: it equals the picture.
    stale: Vec<Rect>,
}

/// The picture and its buffers for one buffer size.
pub struct Chain<B> {
    picture: Vec<u8>,
    size: Size,
    slots: Vec<Slot<B>>,
}

/// Why no buffer was handed out. The damage is kept by every buffer's `stale`; the window keeps it pending.
#[derive(Debug)]
pub enum NoBuffer {
    /// Every buffer is held by the compositor and `MAX_BUFFERS` are made: a `release` wakes the loop.
    Busy,
    Create(String),
}

/// A buffer handed out by `take`, with what the hand-out cost (`--stats`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Taken {
    pub index: usize,
    /// Bytes written into the buffer from the picture.
    pub present_bytes: u64,
    /// Bytes of what the buffer lacked outside this frame's damage: what a chain drawing straight into the buffer would
    /// copy from the buffer shown last (d117 K3).
    pub stale_outside_bytes: u64,
}

impl<B: Held> Chain<B> {
    /// `None` for an empty size.
    pub fn new(size: Size) -> Option<Self> {
        if size.w == 0 || size.h == 0 {
            return None;
        }
        let len = (size.w as usize).checked_mul(size.h as usize)?.checked_mul(4)?;
        Some(Self { picture: vec![0; len], size, slots: Vec::new() })
    }
    /// The picture to draw into.
    pub fn picture_mut(&mut self) -> Target<'_> {
        Target { data: &mut self.picture, w: self.size.w, h: self.size.h }
    }
    pub fn buffer(&self, index: usize) -> &B {
        &self.slots[index].buf
    }
    /// Hand out a buffer that shows the picture as of now. `damage` is what changed since the last commit (clipped to
    /// the picture here). A free buffer is taken, or a new one made with `create` (it lacks everything); the damage is
    /// added to what every buffer lacks, and what the taken one lacks is written into it.
    pub fn take_with(&mut self, damage: &[Rect], create: impl FnOnce(Size) -> Result<B, String>) -> Result<Taken, NoBuffer> {
        let bounds = Rect::full(self.size);
        let free = self.slots.iter_mut().position(|s| s.buf.bytes().is_some());
        let index = match free {
            Some(i) => i,
            None => {
                let made = if self.slots.len() >= MAX_BUFFERS { Err(NoBuffer::Busy) } else { create(self.size).map_err(NoBuffer::Create) };
                match made {
                    Ok(buf) => {
                        self.slots.push(Slot { buf, stale: vec![bounds] });
                        self.slots.len() - 1
                    }
                    Err(e) => {
                        self.mark(damage);
                        return Err(e);
                    }
                }
            }
        };
        let stale_outside_bytes = area_outside(&self.slots[index].stale, damage) * 4;
        self.mark(damage);
        let size = self.size;
        let slot = &mut self.slots[index];
        let Some(bytes) = slot.buf.bytes() else {
            // found free a moment ago; it keeps what it lacks
            return Err(NoBuffer::Busy);
        };
        let stale = std::mem::take(&mut slot.stale);
        let stride = size.w as usize * 4;
        for r in &stale {
            write_bgra(bytes, stride, &self.picture, *r);
        }
        let present_bytes = stale.iter().map(|r| r.area()).sum::<u64>() * 4;
        Ok(Taken { index, present_bytes, stale_outside_bytes })
    }
    /// Add `damage` to what every buffer lacks.
    fn mark(&mut self, damage: &[Rect]) {
        let bounds = Rect::full(self.size);
        for s in &mut self.slots {
            let stale = std::mem::take(&mut s.stale);
            s.stale = merge_damage(stale.into_iter().chain(damage.iter().copied()), bounds);
        }
    }
}

/// An shm buffer in its own pool: a buffer can be read while another is written (two pools, two borrows), and its
/// offset in the pool is 0 (a compositor that imports shm without a copy wants a page-aligned offset).
pub struct ShmBuffer {
    pool: SlotPool,
    buffer: Buffer,
}
impl ShmBuffer {
    pub fn new(shm: &Shm, size: Size) -> Result<Self, String> {
        let (w, h) = (i32::try_from(size.w).map_err(|e| e.to_string())?, i32::try_from(size.h).map_err(|e| e.to_string())?);
        let stride = w.checked_mul(4).ok_or("buffer too wide")?;
        // sctk rounds a slot up to 64 bytes: the pool is made that size, so it never grows
        let len = (size.w as usize * size.h as usize * 4).div_ceil(64) * 64;
        let mut pool = SlotPool::new(len, shm).map_err(|e| e.to_string())?;
        let (buffer, _) = pool.create_buffer(w, h, stride, wl_shm::Format::Argb8888).map_err(|e| e.to_string())?;
        Ok(Self { pool, buffer })
    }
    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }
}
impl Held for ShmBuffer {
    fn bytes(&mut self) -> Option<&mut [u8]> {
        self.buffer.canvas(&mut self.pool)
    }
}
impl Chain<ShmBuffer> {
    /// `take_with` making shm buffers.
    pub fn take(&mut self, shm: &Shm, damage: &[Rect]) -> Result<Taken, NoBuffer> {
        self.take_with(damage, |size| ShmBuffer::new(shm, size))
    }
}

/// Rows of `rect` from the premultiplied R G B A picture into the buffer as ARGB8888 (little endian: B G R A): each
/// pixel read as one `u32`, red and blue swapped.
fn write_bgra(dst: &mut [u8], stride: usize, src: &[u8], rect: Rect) {
    if rect.empty() {
        return;
    }
    let (a, b) = (rect.x0 as usize * 4, rect.x1 as usize * 4);
    for y in rect.y0 as usize..rect.y1 as usize {
        let (srow, drow) = (&src[y * stride + a..y * stride + b], &mut dst[y * stride + a..y * stride + b]);
        let (spx, _) = srow.as_chunks::<4>();
        let (dpx, _) = drow.as_chunks_mut::<4>();
        for (s, d) in spx.iter().zip(dpx) {
            let v = u32::from_le_bytes(*s);
            *d = ((v & 0xFF00_FF00) | ((v >> 16) & 0xFF) | ((v & 0xFF) << 16)).to_le_bytes();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A buffer as the compositor's side sees it: its bytes, and whether the compositor holds it now.
    struct FakeBuf {
        bytes: Vec<u8>,
        held: Rc<RefCell<Vec<bool>>>,
        id: usize,
    }
    impl Held for FakeBuf {
        fn bytes(&mut self) -> Option<&mut [u8]> {
            if self.held.borrow()[self.id] { None } else { Some(&mut self.bytes) }
        }
    }

    /// When the compositor lets a committed buffer go.
    #[derive(Clone, Copy, Debug)]
    enum Policy {
        /// KWin: the buffer shown is held until the next commit replaces it.
        NextCommit,
        /// mutter, wlroots: the buffer is let go once read.
        AtOnce,
    }

    /// A tiny random walk (fixed seed) so the sequences are the same on every run.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self, n: u32) -> i32 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) % u64::from(n)) as i32
        }
    }

    /// The picture as the buffer must hold it.
    fn bgra(picture: &[u8]) -> Vec<u8> {
        picture.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect()
    }

    /// Commit after commit, each changing the picture inside its damage only, the buffer handed out equals the picture
    /// (B G R A) under either release policy; KWin's needs two buffers, mutter's one, and the bytes written are the
    /// damage alone once every buffer has been filled.
    fn run(policy: Policy) -> (usize, u64, u64) {
        let size = Size { w: 23, h: 17 };
        let mut chain: Chain<FakeBuf> = Chain::new(size).expect("a chain");
        let held = Rc::new(RefCell::new(Vec::new()));
        let mut rng = Lcg(7);
        let mut shown: Option<usize> = None;
        let (mut present, mut outside) = (0, 0);
        for frame in 0..200u32 {
            let damage: Vec<Rect> = if frame == 0 {
                vec![Rect::full(size)]
            } else {
                (0..1 + rng.next(3))
                    .map(|_| {
                        let (x, y) = (rng.next(23), rng.next(17));
                        Rect::new(x, y, x + 1 + rng.next(8), y + 1 + rng.next(6))
                    })
                    .collect()
            };
            let damage = merge_damage(damage, Rect::full(size));
            // the content draws inside the damage only
            let target = chain.picture_mut();
            for r in &damage {
                for y in r.y0..r.y1 {
                    for x in r.x0..r.x1 {
                        let i = (y as usize * size.w as usize + x as usize) * 4;
                        target.data[i..i + 4].copy_from_slice(&[frame as u8, (x * 7) as u8, (y * 11) as u8, 255 - frame as u8]);
                    }
                }
            }
            let taken = chain
                .take_with(&damage, |s| {
                    let id = held.borrow().len();
                    held.borrow_mut().push(false);
                    Ok(FakeBuf { bytes: vec![0xEE; s.w as usize * s.h as usize * 4], held: held.clone(), id })
                })
                .expect("a buffer");
            assert_eq!(chain.buffer(taken.index).bytes, bgra(&chain.picture), "{policy:?} frame {frame}: the buffer is the picture");
            if frame > 2 {
                present += taken.present_bytes;
                outside += taken.stale_outside_bytes;
            }
            // the commit: the compositor takes the buffer and, by its policy, lets one go
            match policy {
                Policy::NextCommit => {
                    if let Some(old) = shown.replace(taken.index) {
                        held.borrow_mut()[old] = false;
                    }
                    held.borrow_mut()[taken.index] = true;
                }
                Policy::AtOnce => {}
            }
        }
        (chain.slots.len(), present, outside)
    }

    #[test]
    fn the_buffer_handed_out_is_the_picture_when_the_compositor_lets_go_at_the_next_commit() {
        let (buffers, present, outside) = run(Policy::NextCommit);
        assert_eq!(buffers, 2, "KWin's buffers take turns");
        assert!(outside > 0 && outside < present, "what a buffer lacks outside the frame is counted: {outside} of {present}");
    }

    #[test]
    fn the_buffer_handed_out_is_the_picture_when_the_compositor_lets_go_at_once() {
        let (buffers, present, outside) = run(Policy::AtOnce);
        assert_eq!(buffers, 1, "one buffer serves every commit");
        assert_eq!(outside, 0, "the one buffer lacks only the frame's damage");
        assert!(present > 0);
    }

    /// Everything held and `MAX_BUFFERS` made: no buffer, nothing written, and the damage is kept by every buffer, so
    /// the next hand-out after a release brings it in.
    #[test]
    fn all_held_is_busy_and_the_damage_waits_in_every_buffer() {
        let size = Size { w: 4, h: 3 };
        let mut chain: Chain<FakeBuf> = Chain::new(size).expect("a chain");
        let held = Rc::new(RefCell::new(Vec::new()));
        let make = |held: &Rc<RefCell<Vec<bool>>>| {
            let held = held.clone();
            move |s: Size| {
                let id = held.borrow().len();
                held.borrow_mut().push(false);
                Ok(FakeBuf { bytes: vec![0; s.w as usize * s.h as usize * 4], held, id })
            }
        };
        for i in 0..MAX_BUFFERS {
            let damage = if i == 0 { vec![Rect::full(size)] } else { Vec::new() };
            let t = chain.take_with(&damage, make(&held)).expect("a buffer");
            held.borrow_mut()[t.index] = true;
        }
        let r = Rect::new(1, 1, 2, 2);
        chain.picture_mut().data[(4 + 1) * 4..(4 + 1) * 4 + 4].copy_from_slice(&[9, 8, 7, 6]);
        assert!(matches!(chain.take_with(&[r], make(&held)), Err(NoBuffer::Busy)));
        assert_eq!(chain.slots.len(), MAX_BUFFERS);
        held.borrow_mut()[3] = false;
        let t = chain.take_with(&[], make(&held)).expect("the released buffer");
        assert_eq!(t.index, 3);
        assert_eq!(t.present_bytes, 4, "the waiting pixel only");
        assert_eq!(&chain.buffer(3).bytes[(4 + 1) * 4..(4 + 1) * 4 + 4], &[7, 8, 9, 6]);
    }

    #[test]
    fn a_pixel_is_written_with_red_and_blue_swapped_inside_the_rectangle_only() {
        let (w, h) = (3usize, 2usize);
        let src: Vec<u8> = (0..w * h * 4).map(|i| i as u8).collect();
        let mut dst = vec![0xEEu8; w * h * 4];
        write_bgra(&mut dst, w * 4, &src, Rect::new(1, 0, 3, 1));
        assert_eq!(&dst[4..12], &[6, 5, 4, 7, 10, 9, 8, 11]);
        assert_eq!(&dst[0..4], &[0xEE; 4]);
        assert_eq!(&dst[12..], &[0xEE; 12], "row 1 untouched");
    }
}
