//! The shm buffers that carry the window's picture to the compositor, drawn into straight (decision d117, step K3).
//!
//! * There is no picture of the window apart from its buffers. The one truth of what the window looks like is the
//!   buffer committed last (`front`): it is whole. Every other buffer is `front` minus what it lacks (`stale`). One
//!   chain per buffer size; a new size replaces it whole.
//! * The buffers are `wl_shm` ARGB8888 (bytes B G R A, the canvas's own order, `app::canvas_px`), the one format every
//!   compositor has. There are as many as the compositor keeps busy: KWin holds the one shown until the next commit
//!   (two in turn), mutter and wlroots let it go once read (one, which lacks nothing).
//! * A frame: `begin` hands out a free buffer brought up to date from `front` for what it lacks outside the frame's
//!   damage (the content paints the damage itself, every pixel of it: `app::draw_over_stamps` checks the content);
//!   the window draws the damage into it, attaches and commits it, and `finish` makes it `front` and adds the damage
//!   to what every other buffer lacks. A frame that is begun and not finished leaves its buffer lacking everything.
//! * A buffer is free when sctk has seen its `wl_buffer.release` (that event wakes the loop): nothing here polls or
//!   waits. All busy and `MAX_BUFFERS` made: `Busy`, nothing is drawn and the damage stays pending in the window.
//! * The bookkeeping (which buffer, what is stale, what is copied) does not know Wayland: it runs over any `Held`
//!   buffer, so tests drive it with buffers that act as each compositor does.

use smithay_client_toolkit::shm::Shm;
use smithay_client_toolkit::shm::slot::{Buffer, Slot as PoolSlot, SlotPool};
use wayland_client::protocol::wl_shm;

use crate::app::{Rect, Size, Target, merge_damage, outside};

/// One buffer the compositor may hold.
pub trait Held {
    /// The buffer's bytes (B G R A, rows of the chain's width) to write into while the compositor does not hold it;
    /// `None` while it does.
    fn bytes(&mut self) -> Option<&mut [u8]>;
    /// The buffer's bytes as last written, held or not: a compositor only reads a buffer it holds.
    fn shown(&mut self) -> &[u8];
}

/// More buffers than this are never made: the compositor holds at most the one shown, the one it will show next and one
/// in flight.
pub const MAX_BUFFERS: usize = 6;

struct Slot<B> {
    buf: B,
    /// What this buffer lacks of `front` (rectangles that do not overlap); empty: it equals `front`.
    stale: Vec<Rect>,
}

/// The buffers of one buffer size.
pub struct Chain<B> {
    size: Size,
    slots: Vec<Slot<B>>,
    /// The buffer committed last, whole; `None` before the first commit and while it is drawn into again.
    front: Option<usize>,
}

/// Why no buffer was handed out. Nothing was drawn; the window keeps the damage pending.
#[derive(Debug)]
pub enum NoBuffer {
    /// Every buffer is held by the compositor and `MAX_BUFFERS` are made: a `release` wakes the loop.
    Busy,
    Create(String),
}

/// A buffer handed out by `begin`: the content draws `damage` into `target`, every pixel of it.
pub struct Frame<'a> {
    pub target: Target<'a>,
    pub index: usize,
    /// What the content must draw: the frame's damage, and with no whole buffer to copy from (`front`) also what the
    /// buffer lacks. The same rectangles go to `damage_buffer` and to `finish`.
    pub damage: Vec<Rect>,
    /// What changed in the buffer: the damage and the region whose pixels moved. These go to `damage_buffer` and `finish`.
    pub shown: Vec<Rect>,
    /// Bytes copied into the buffer from `front` (`--stats`).
    pub present_bytes: u64,
    /// Bytes the buffer lacked outside the frame's damage (`--stats`; equals `present_bytes` once there is a `front`).
    pub stale_outside_bytes: u64,
}

impl<B: Held> Chain<B> {
    /// `None` for an empty size.
    pub fn new(size: Size) -> Option<Self> {
        if size.w == 0 || size.h == 0 {
            return None;
        }
        (size.w as usize).checked_mul(size.h as usize)?.checked_mul(4)?;
        Some(Self { size, slots: Vec::new(), front: None })
    }
    pub fn buffer(&self, index: usize) -> &B {
        &self.slots[index].buf
    }
    /// How many buffers are made (`--stats`).
    pub fn buffers(&self) -> usize {
        self.slots.len()
    }
    /// Hand out a free buffer to draw `damage` (what changed since the last commit, as the window merged it) into: the
    /// free one that lacks least, or a new one made with `create` (it lacks everything). What it lacks outside the
    /// damage is copied from `front`; with no `front` it is added to the frame's damage instead. Until `finish` the
    /// buffer counts as lacking everything.
    ///
    /// `moved`: the pixels of a region move a distance down (up when negative) before the damage is drawn (`Cx::shift`).
    pub fn begin_with(&mut self, damage: &[Rect], moved: Option<(Rect, i32)>, create: impl FnOnce(Size) -> Result<B, String>) -> Result<Frame<'_>, NoBuffer> {
        let bounds = Rect::full(self.size);
        let free = self
            .slots
            .iter_mut()
            .enumerate()
            .filter_map(|(i, s)| s.buf.bytes().is_some().then(|| (s.stale.iter().map(|r| r.area()).sum::<u64>(), i)))
            .min()
            .map(|(_, i)| i);
        let index = match free {
            Some(i) => i,
            None if self.slots.len() >= MAX_BUFFERS => return Err(NoBuffer::Busy),
            None => {
                let buf = create(self.size).map_err(NoBuffer::Create)?;
                self.slots.push(Slot { buf, stale: vec![bounds] });
                self.slots.len() - 1
            }
        };
        // A moved region (`moved`) is taken from the picture shown, its pixels its distance away; there is none before the
        // first commit, and then nothing moves (the region is drawn).
        let moved = moved.map(|(r, dy)| (r.intersect(bounds), dy)).filter(|(r, dy)| self.front.is_some() && !r.empty() && *dy != 0 && dy.abs() < r.height());
        let covered: Vec<Rect> = damage.iter().copied().chain(moved.map(|(r, _)| r)).collect();
        let lacks = outside(&std::mem::replace(&mut self.slots[index].stale, vec![bounds]), &covered);
        let stale_outside_bytes = lacks.iter().map(|r| r.area()).sum::<u64>() * 4;
        let stride = self.size.w as usize * 4;
        let len = stride * self.size.h as usize;
        let mut damage = damage.to_vec();
        let mut present_bytes = 0;
        let source = self.front.filter(|&f| f != index);
        if self.front == Some(index) {
            // `front` itself is free (mutter, wlroots): it lacks nothing, and is not whole until `finish`
            debug_assert!(lacks.is_empty(), "front lacks nothing");
            self.front = None;
        }
        let target = match source {
            Some(f) => {
                let [dst, src] = self.slots.get_disjoint_mut([index, f]).map_err(|_| NoBuffer::Busy)?;
                let (src, dst) = (&src.buf.shown()[..len], dst.buf.bytes().ok_or(NoBuffer::Busy)?);
                for r in &lacks {
                    copy_rect(dst, stride, src, *r);
                }
                if let Some((region, dy)) = moved { copy_moved(dst, stride, src, region, dy); }
                present_bytes = stale_outside_bytes;
                dst
            }
            None => {
                damage = merge_damage(damage.into_iter().chain(lacks), bounds);
                let dst = self.slots[index].buf.bytes().ok_or(NoBuffer::Busy)?;
                // this buffer is the one shown: its own rows move
                if let Some((region, dy)) = moved { shift_rows(dst, stride, region, dy); }
                dst
            }
        };
        // The compositor and the other buffers are told of the damage and the moved region; the content draws the damage.
        let shown = merge_damage(damage.iter().copied().chain(moved.map(|(r, _)| r)), bounds);
        let target = Target { data: &mut target[..len], w: self.size.w, h: self.size.h };
        Ok(Frame { target, index, damage, shown, present_bytes, stale_outside_bytes })
    }
    /// The frame drawn into buffer `index` is committed with `damage` (`Frame::damage`): it is `front` now, and every
    /// other buffer lacks the damage too.
    pub fn finish(&mut self, index: usize, damage: &[Rect]) {
        let bounds = Rect::full(self.size);
        for (i, s) in self.slots.iter_mut().enumerate() {
            s.stale = if i == index { Vec::new() } else { merge_damage(std::mem::take(&mut s.stale).into_iter().chain(damage.iter().copied()), bounds) };
        }
        self.front = Some(index);
    }
}

/// An shm buffer in its own pool: `front` can be read while another buffer is written (two pools, two borrows), and its
/// offset in the pool is 0 (a compositor that imports shm without a copy wants a page-aligned offset).
pub struct ShmBuffer {
    pool: SlotPool,
    slot: PoolSlot,
    buffer: Buffer,
    len: usize,
}
impl ShmBuffer {
    pub fn new(shm: &Shm, size: Size) -> Result<Self, String> {
        let (w, h) = (i32::try_from(size.w).map_err(|e| e.to_string())?, i32::try_from(size.h).map_err(|e| e.to_string())?);
        let stride = w.checked_mul(4).ok_or("buffer too wide")?;
        let len = size.w as usize * size.h as usize * 4;
        // sctk rounds a slot up to 64 bytes: the pool is made that size, so it never grows
        let mut pool = SlotPool::new(len.div_ceil(64) * 64, shm).map_err(|e| e.to_string())?;
        let (buffer, _) = pool.create_buffer(w, h, stride, wl_shm::Format::Argb8888).map_err(|e| e.to_string())?;
        Ok(Self { slot: buffer.slot(), pool, buffer, len })
    }
    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }
}
impl Held for ShmBuffer {
    fn bytes(&mut self) -> Option<&mut [u8]> {
        self.buffer.canvas(&mut self.pool)
    }
    fn shown(&mut self) -> &[u8] {
        &self.pool.raw_data_mut(&self.slot)[..self.len]
    }
}
impl Chain<ShmBuffer> {
    /// `begin_with` making shm buffers.
    pub fn begin(&mut self, shm: &Shm, damage: &[Rect], moved: Option<(Rect, i32)>) -> Result<Frame<'_>, NoBuffer> {
        self.begin_with(damage, moved, |size| ShmBuffer::new(shm, size))
    }
}

/// The rows of `region` in `src` land `dy` rows lower (higher when negative) in `dst`, inside the region (both rows of
/// `stride` bytes); the rows the move uncovers are not written (the content draws them).
fn copy_moved(dst: &mut [u8], stride: usize, src: &[u8], region: Rect, dy: i32) {
    let (a, b) = (region.x0 as usize * 4, region.x1 as usize * 4);
    for y in region.y0.max(region.y0 + dy)..region.y1.min(region.y1 + dy) {
        let (to, from) = (y as usize * stride, (y - dy) as usize * stride);
        dst[to + a..to + b].copy_from_slice(&src[from + a..from + b]);
    }
}
/// The rows of `region` in `buf` (rows of `stride` bytes) move `dy` rows down (up when negative), inside the region; the
/// rows the move uncovers keep what they held (the content draws them).
fn shift_rows(buf: &mut [u8], stride: usize, region: Rect, dy: i32) {
    if dy == 0 || dy.abs() >= region.height() {
        return;
    }
    let (a, b) = (region.x0 as usize * 4, region.x1 as usize * 4);
    let mut row = |y: i32| {
        let (to, from) = (y as usize * stride, (y - dy) as usize * stride);
        buf.copy_within(from + a..from + b, to + a);
    };
    if dy > 0 {
        for y in (region.y0 + dy..region.y1).rev() { row(y); }
    } else {
        for y in region.y0..region.y1 + dy { row(y); }
    }
}

/// Rows of `rect` from `src` into `dst` (both rows of `stride` bytes), one `copy_from_slice` a row.
fn copy_rect(dst: &mut [u8], stride: usize, src: &[u8], rect: Rect) {
    if rect.empty() {
        return;
    }
    let (a, b) = (rect.x0 as usize * 4, rect.x1 as usize * 4);
    for y in rect.y0 as usize..rect.y1 as usize {
        dst[y * stride + a..y * stride + b].copy_from_slice(&src[y * stride + a..y * stride + b]);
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
        fn shown(&mut self) -> &[u8] {
            &self.bytes
        }
    }
    fn maker(held: &Rc<RefCell<Vec<bool>>>) -> impl FnOnce(Size) -> Result<FakeBuf, String> {
        let held = held.clone();
        move |s: Size| {
            let id = held.borrow().len();
            held.borrow_mut().push(false);
            // a new buffer holds junk until it is written
            Ok(FakeBuf { bytes: vec![0xEE; s.w as usize * s.h as usize * 4], held, id })
        }
    }

    /// When the compositor lets a committed buffer go.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Policy {
        /// KWin: the buffer shown is held until the next commit replaces it.
        NextCommit,
        /// mutter, wlroots: the buffer is let go once read.
        AtOnce,
        /// Buffers kept for a while after they are replaced (up to `MAX_BUFFERS` held, so some frames find none), and
        /// now and then a frame begun and never committed.
        Random,
    }

    /// A tiny random walk (fixed seed) so the sequences are the same on every run.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self, n: u32) -> i32 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) % u64::from(n)) as i32
        }
    }

    #[derive(Debug, Default)]
    struct Run {
        buffers: usize,
        commits: u32,
        busy: u32,
        dropped: u32,
        present: u64,
        outside: u64,
    }

    /// The window's loop over the chain against a picture kept apart (`want`): each pass the content changes the
    /// picture inside random rectangles (fixed seed), which join the pending damage; a frame copies nothing it will
    /// draw, the buffer handed out already equals the picture outside the frame's damage, the content draws that
    /// damage only, and the buffer committed equals the picture byte for byte, under each release policy.
    fn run(policy: Policy, passes: u32) -> Run {
        let size = Size { w: 23, h: 17 };
        let (bounds, w) = (Rect::full(size), size.w as usize);
        let mut chain: Chain<FakeBuf> = Chain::new(size).expect("a chain");
        let held = Rc::new(RefCell::new(Vec::new()));
        let mut rng = Lcg(7);
        let mut want = vec![0u8; w * size.h as usize * 4];
        let mut pending = vec![bounds];
        let mut shown: Vec<usize> = Vec::new();
        let mut out = Run::default();
        for pass in 0..passes {
            let changed: Vec<Rect> = (0..rng.next(4))
                .map(|_| {
                    let (x, y) = (rng.next(23), rng.next(17));
                    Rect::new(x, y, x + 1 + rng.next(9), y + 1 + rng.next(7))
                })
                .collect();
            // the content changes inside the rectangles themselves: a merge of them may take in pixels besides, which a
            // merge of them with what is pending need not (it merges in another order)
            for r in changed.iter().map(|r| r.intersect(bounds)) {
                for (x, y) in (r.y0..r.y1).flat_map(|y| (r.x0..r.x1).map(move |x| (x, y))) {
                    let i = (y as usize * w + x as usize) * 4;
                    want[i..i + 4].copy_from_slice(&[pass as u8, (x * 7) as u8, (y * 11) as u8, 255 - pass as u8]);
                }
            }
            pending = merge_damage(pending.into_iter().chain(changed), bounds);
            if policy == Policy::Random {
                // the compositor lets some of the buffers it kept go, now and then the one shown too (as mutter)
                let keep: Vec<usize> = shown.iter().copied().filter(|_| rng.next(4) != 0).collect();
                for &i in &shown {
                    held.borrow_mut()[i] = keep.contains(&i);
                }
                shown.retain(|i| held.borrow()[*i]);
            }
            if pending.is_empty() {
                continue;
            }
            let frame = match chain.begin_with(&pending, None, maker(&held)) {
                Ok(frame) => frame,
                Err(NoBuffer::Busy) => {
                    assert_eq!(policy, Policy::Random, "{policy:?} pass {pass}: a free buffer");
                    out.busy += 1;
                    continue;
                }
                Err(NoBuffer::Create(e)) => panic!("{e}"),
            };
            let Frame { target, index, damage, present_bytes, stale_outside_bytes, .. } = frame;
            let inside = |x: usize, y: usize| damage.iter().any(|r| (r.x0..r.x1).contains(&(x as i32)) && (r.y0..r.y1).contains(&(y as i32)));
            for i in 0..w * size.h as usize {
                let (x, y) = (i % w, i / w);
                if !inside(x, y) {
                    assert_eq!(&target.data[i * 4..i * 4 + 4], &want[i * 4..i * 4 + 4], "{policy:?} pass {pass}: pixel {x},{y} outside the damage is caught up");
                }
            }
            for &p in &pending {
                assert!(area_in(&damage, p) == p.area(), "{policy:?} pass {pass}: the frame draws all that is pending");
            }
            if policy == Policy::Random && rng.next(12) == 0 {
                // a frame begun, half drawn and never committed: the pending damage stays
                target.data.iter_mut().step_by(3).for_each(|b| *b = 0x5A);
                out.dropped += 1;
                continue;
            }
            // the content draws its damage, every pixel of it
            for r in &damage {
                for y in r.y0 as usize..r.y1 as usize {
                    target.data[(y * w + r.x0 as usize) * 4..(y * w + r.x1 as usize) * 4].copy_from_slice(&want[(y * w + r.x0 as usize) * 4..(y * w + r.x1 as usize) * 4]);
                }
            }
            chain.finish(index, &damage);
            assert_eq!(chain.buffer(index).bytes, want, "{policy:?} pass {pass}: the buffer committed is the picture");
            pending.clear();
            out.commits += 1;
            out.present += present_bytes;
            out.outside += stale_outside_bytes;
            // the commit: the compositor takes the buffer and, by its policy, lets one go
            match policy {
                Policy::NextCommit => {
                    if let Some(old) = shown.pop() {
                        held.borrow_mut()[old] = false;
                    }
                    held.borrow_mut()[index] = true;
                    shown.push(index);
                }
                Policy::AtOnce => {}
                Policy::Random => {
                    held.borrow_mut()[index] = true;
                    shown.retain(|&i| i != index);
                    shown.push(index);
                }
            }
        }
        out.buffers = chain.buffers();
        out
    }
    /// The area of `r` that `rects` (which do not overlap) cover.
    fn area_in(rects: &[Rect], r: Rect) -> u64 {
        rects.iter().map(|d| d.intersect(r)).filter(|c| !c.empty()).map(|c| c.area()).sum()
    }

    #[test]
    fn the_buffer_committed_is_the_picture_when_the_compositor_lets_go_at_the_next_commit() {
        let r = run(Policy::NextCommit, 400);
        assert_eq!(r.buffers, 2, "KWin's buffers take turns");
        assert!(r.present > 0 && r.present == r.outside, "what a buffer lacks outside the frame is copied, nothing else: {r:?}");
    }

    #[test]
    fn the_buffer_committed_is_the_picture_when_the_compositor_lets_go_at_once() {
        let r = run(Policy::AtOnce, 400);
        assert_eq!(r.buffers, 1, "one buffer serves every commit");
        assert_eq!((r.present, r.outside), (0, 0), "the one buffer is `front` and lacks nothing: {r:?}");
    }

    #[test]
    fn the_buffer_committed_is_the_picture_when_buffers_are_kept_and_frames_dropped() {
        let r = run(Policy::Random, 3000);
        assert!(r.buffers <= MAX_BUFFERS && r.busy > 0 && r.dropped > 0 && r.commits > 1000, "every case was met: {r:?}");
    }

    /// Everything held and `MAX_BUFFERS` made: no buffer and nothing written; after a release the buffer let go is
    /// handed out and caught up from `front` for what it lacks.
    #[test]
    fn all_held_is_busy_and_a_released_buffer_is_caught_up_from_the_one_shown() {
        let size = Size { w: 4, h: 3 };
        let mut chain: Chain<FakeBuf> = Chain::new(size).expect("a chain");
        let held = Rc::new(RefCell::new(Vec::new()));
        let full = Rect::full(size);
        for _ in 0..MAX_BUFFERS {
            let f = chain.begin_with(&[full], None, maker(&held)).expect("a buffer");
            let index = f.index;
            f.target.data.fill(index as u8);
            chain.finish(index, &[full]);
            held.borrow_mut()[index] = true;
        }
        let r = Rect::new(1, 1, 2, 2);
        assert!(matches!(chain.begin_with(&[r], None, maker(&held)), Err(NoBuffer::Busy)));
        assert_eq!(chain.slots.len(), MAX_BUFFERS);
        held.borrow_mut()[3] = false;
        let f = chain.begin_with(&[r], None, maker(&held)).expect("the released buffer");
        assert_eq!((f.index, f.damage.as_slice()), (3, &[r][..]));
        assert_eq!(f.present_bytes, 4 * (12 - 1), "all but the pixel the frame draws, from the buffer shown (5)");
        assert!(f.target.data[..4].iter().all(|&b| b == 5));
        assert!(f.target.data[(4 + 1) * 4..(4 + 1) * 4 + 4].iter().all(|&b| b == 3), "the damage is left to the content");
    }

    /// The first frame of a chain has nothing to copy from: whatever the window marked, the frame draws the whole buffer.
    #[test]
    fn with_no_buffer_shown_yet_the_frame_draws_what_the_buffer_lacks() {
        let size = Size { w: 5, h: 4 };
        let mut chain: Chain<FakeBuf> = Chain::new(size).expect("a chain");
        let held = Rc::new(RefCell::new(Vec::new()));
        let f = chain.begin_with(&[Rect::new(1, 1, 2, 2)], None, maker(&held)).expect("a buffer");
        assert_eq!(f.damage, vec![Rect::full(size)]);
        assert_eq!(f.present_bytes, 0);
    }

    /// A moved region: the buffer, caught up from the one shown, has the region's rows moved by the distance; the content
    /// draws only the strip the move uncovered, and the compositor and the other buffers are told of the whole region.
    #[test]
    fn a_moved_region_is_shifted_in_the_buffer_and_only_its_uncovered_strip_is_drawn() {
        let size = Size { w: 4, h: 6 };
        let mut chain: Chain<FakeBuf> = Chain::new(size).expect("a chain");
        let held = Rc::new(RefCell::new(Vec::new()));
        let full = Rect::full(size);
        // the picture: row y holds the value y (the region is rows 1..5, columns 1..3)
        let f = chain.begin_with(&[full], None, maker(&held)).expect("a buffer");
        let index = f.index;
        for (i, px) in f.target.data.chunks_mut(4).enumerate() { px.fill((i / 4) as u8); }
        chain.finish(index, &[full]);
        held.borrow_mut()[index] = true;
        let region = Rect::new(1, 1, 3, 5);
        let strip = Rect::new(1, 1, 3, 3);
        let f = chain.begin_with(&[strip], Some((region, 2)), maker(&held)).expect("the other buffer");
        assert_ne!(f.index, index);
        assert_eq!(f.damage, vec![strip], "the content draws the uncovered strip only");
        assert_eq!(f.shown, vec![region], "the compositor is told of the region");
        let at = |x: usize, y: usize| f.target.data[(y * 4 + x) * 4];
        assert_eq!((at(1, 3), at(2, 4)), (1, 2), "rows 1 and 2 of the region moved two rows down");
        assert_eq!((at(0, 3), at(3, 4), at(1, 5)), (3, 4, 5), "outside the region nothing moved");
        // with no buffer shown to catch up from, nothing moves: the region is drawn whole
        let mut fresh: Chain<FakeBuf> = Chain::new(size).expect("a chain");
        let f = fresh.begin_with(&[strip], Some((region, 2)), maker(&Rc::new(RefCell::new(Vec::new())))).expect("a buffer");
        assert_eq!(f.damage, vec![full]);
    }

    #[test]
    fn a_pixel_is_copied_as_it_is_inside_the_rectangle_only() {
        let (w, h) = (3usize, 2usize);
        let src: Vec<u8> = (0..w * h * 4).map(|i| i as u8).collect();
        let mut dst = vec![0xEEu8; w * h * 4];
        copy_rect(&mut dst, w * 4, &src, Rect::new(1, 0, 3, 1));
        assert_eq!(&dst[4..12], &[4, 5, 6, 7, 8, 9, 10, 11]);
        assert_eq!(&dst[0..4], &[0xEE; 4]);
        assert_eq!(&dst[12..], &[0xEE; 12], "row 1 untouched");
    }
}
