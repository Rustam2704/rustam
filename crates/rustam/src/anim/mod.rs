use crate::app::{Canvas, Cx, Rect};
use flate2::read::GzDecoder;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tlottie::{CPURenderer, ChannelOrder, Composition, Limits, ParseOptions, RenderOptions};

include!(concat!(env!("OUT_DIR"), "/anim_assets.rs"));
const CACHE_LIMIT_PER_ASSET: usize = 4 * 1024 * 1024;
pub type Key = u64;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct AssetId(pub &'static str);
pub const STATUS_WORKING: AssetId = AssetId("status-working");
/// The spinner of a button whose work runs (the old hub's `gtk::Spinner`: GTK's `process-working-symbolic`, 16 px).
pub const SPINNER: AssetId = AssetId("spinner");
/// The number an animation leaf of the tree names its asset by (`AnimSpec::asset`), and the asset of each number.
const NUMBERED: [(u64, AssetId); 2] = [(1, STATUS_WORKING), (2, SPINNER)];
pub fn number(id: AssetId) -> u64 {
    NUMBERED.iter().find(|(_, a)| *a == id).map(|(n, _)| *n).unwrap_or_else(|| panic!("animation asset without a number: {}", id.0))
}
pub fn numbered(n: u64) -> Option<AssetId> { NUMBERED.iter().find(|(k, _)| *k == n).map(|(_, a)| *a) }
pub type Placement = (Key, AssetId, Rect, f64, bool);

#[derive(Default)]
pub struct RenderStats {
    pub renders: AtomicU64,
    pub cache_hits: AtomicU64,
}
impl RenderStats {
    pub fn counts(&self) -> (u64, u64) {
        (self.renders.load(Ordering::Relaxed), self.cache_hits.load(Ordering::Relaxed))
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct CacheKey {
    asset: AssetId,
    width: u32,
    height: u32,
    tick_in_cycle: u64,
    fps_bits: u64,
}

/// The side of the square the key ticks of an asset are found at (`Assets::keys`): the films are drawn 10–16 px, a
/// bigger square keeps the edges of a shape from rounding a step away.
const KEY_SIDE: u32 = 32;

/// The ticks of one cycle at which the picture of a film is changed (`Assets::keys`), found once from the drawn frames
/// of its file: a tick whose picture differs from the one shown by no more than the largest step between two neighbour
/// ticks is left out, the first tick and the brightest and darkest ones always stay. The picture shown at a tick is the
/// one of the last key at or before it, so between keys the window commits nothing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Keys {
    /// Ticks in one cycle.
    cycle: u64,
    /// Key ticks in the cycle, ascending; the first is 0.
    ticks: Vec<u64>,
}
impl Keys {
    /// The tick (counted from the start) whose picture is shown at `tick`.
    fn shown(&self, tick: u64) -> u64 {
        let at = tick % self.cycle;
        let key = self.ticks.iter().rev().find(|&&k| k <= at).copied().unwrap_or(0);
        tick - (at - key)
    }
    /// The next tick (counted from the start) after `tick` at which the picture changes; none for a still film.
    fn next(&self, tick: u64) -> Option<u64> {
        if self.ticks.len() < 2 { return None; }
        let (base, at) = (tick - tick % self.cycle, tick % self.cycle);
        Some(base + self.ticks.iter().copied().find(|&k| k > at).unwrap_or(self.cycle))
    }
    /// The key ticks of a cycle of `frames` (premultiplied RGBA pictures of its ticks, all of one size).
    fn find(frames: &[Vec<u8>]) -> Self {
        let n = frames.len();
        let cycle = n as u64;
        if n < 2 { return Self { cycle: cycle.max(1), ticks: vec![0] }; }
        // A step is measured twice: by its largest change of one pixel channel (a fade) and by the sum of all changes
        // (a moving shape, whose largest one-pixel change is the whole range at any shift). Neither may exceed the
        // largest one between two neighbour ticks.
        let step = |a: usize, b: usize| diff(&frames[a], &frames[b]);
        let (mut most_peak, mut most_sum) = (0, 0);
        for i in 0..n {
            let (peak, sum) = step(i, (i + 1) % n);
            most_peak = most_peak.max(peak);
            most_sum = most_sum.max(sum);
        }
        let light: Vec<u64> = frames.iter().map(|f| lightness(f)).collect();
        let brightest = (0..n).max_by_key(|&i| (light[i], std::cmp::Reverse(i))).unwrap_or(0);
        let darkest = (0..n).min_by_key(|&i| (light[i], i)).unwrap_or(0);
        let mut ticks = vec![0];
        let mut shown = 0;
        for at in 1..n {
            let (peak, sum) = step(shown, (at + 1) % n);
            if at == brightest || at == darkest || peak > most_peak || sum > most_sum {
                ticks.push(at as u64);
                shown = at;
            }
        }
        Self { cycle, ticks }
    }
}
/// The largest change of one channel and the sum of all changes between two pictures.
fn diff(a: &[u8], b: &[u8]) -> (u8, u64) {
    a.iter().zip(b).fold((0, 0), |(peak, sum), (x, y)| { let d = x.abs_diff(*y); (peak.max(d), sum + u64::from(d)) })
}
/// How light a premultiplied RGBA picture is over a black ground (Rec. 709 weights).
fn lightness(picture: &[u8]) -> u64 {
    picture.as_chunks::<4>().0.iter().map(|p| 2126 * u64::from(p[0]) + 7152 * u64::from(p[1]) + 722 * u64::from(p[2])).sum()
}

/// Whether `bytes` are an animation the window can play: it passes the check the build gives its own files (`validate`)
/// and the player parses it. The file of a style is used only when it is.
pub fn usable(bytes: &[u8]) -> Result<(), String> {
    validate::check_tgs(bytes)?;
    parse(bytes).map(|_| ())
}
fn parse(bytes: &[u8]) -> Result<Composition, String> {
    let mut json = Vec::new();
    GzDecoder::new(bytes).read_to_end(&mut json).map_err(|e| format!("invalid gzip: {e}"))?;
    let options = ParseOptions { channel_order: ChannelOrder::Rgba, ..ParseOptions::default() };
    Composition::parse_with_options(&json, &Limits::default(), &options).map_err(|e| format!("not an animation tlottie can play: {e:?}"))
}
/// The picture of a style that may replace the animation `id`.
fn style_picture_of(id: AssetId) -> Option<rustam_style::Picture> {
    match id.0 { "spinner" => Some(rustam_style::Picture::Spinner), "status-working" => Some(rustam_style::Picture::StatusWorking), _ => None }
}

pub struct Assets {
    /// The generation of the style the renderers, keys and frames below were made in.
    generation: u64,
    renderers: HashMap<AssetId, RenderAsset>,
    keys: HashMap<(AssetId, u64), Keys>,
    frames: HashMap<CacheKey, Vec<u8>>,
    cache_bytes: HashMap<AssetId, usize>,
    stats: Arc<RenderStats>,
    scratch: Vec<u8>,
}
struct RenderAsset {
    renderer: CPURenderer,
    frame_count: u32,
    /// Frames a second of the file (`fr`).
    rate: f64,
}
impl Assets {
    pub fn new(stats: Arc<RenderStats>) -> Self {
        Self { generation: rustam_style::generation(), renderers: HashMap::new(), keys: HashMap::new(), frames: HashMap::new(), cache_bytes: HashMap::new(), stats, scratch: Vec::new() }
    }
    /// A new style: what was made of the old files (the renderers, the key ticks, the frames) goes, and the next ask makes
    /// it from the files of the style in force. Asked first by the two entries that play (`Players::tick`, `Players::draw`).
    fn follow_style(&mut self) {
        let now = rustam_style::generation();
        if self.generation == now { return; }
        self.generation = now;
        self.renderers.clear(); self.keys.clear(); self.frames.clear(); self.cache_bytes.clear();
    }
    /// The key ticks of `id` played at `fps`: found once, from the file's frames drawn at those ticks.
    fn keys(&mut self, id: AssetId, fps: f64) -> &Keys {
        if !self.keys.contains_key(&(id, fps.to_bits())) {
            let cycle = self.ticks_per_cycle(id, fps);
            let frames: Vec<Vec<u8>> = (0..cycle).map(|tick| self.render(id, KEY_SIDE, KEY_SIDE, tick, fps)).collect();
            self.keys.insert((id, fps.to_bits()), Keys::find(&frames));
        }
        &self.keys[&(id, fps.to_bits())]
    }
    /// Ticks of one cycle from the file's own numbers (frames × ticks a second ÷ frames a second): through the f32
    /// duration of the file 18 frames at 15 a second came out 1.2000000477 s, 19 ticks, a jump at every seam.
    fn ticks_per_cycle(&mut self, id: AssetId, fps: f64) -> u64 {
        let renderer = self.renderer(id);
        (f64::from(renderer.frame_count) * fps / renderer.rate).ceil().max(1.0) as u64
    }
    /// The picture of tick `tick` (of its cycle) at `fps`, premultiplied RGBA.
    fn render(&mut self, id: AssetId, width: u32, height: u32, tick: u64, fps: f64) -> Vec<u8> {
        let renderer = self.renderer(id);
        let frame = ((tick as f64 * renderer.rate / fps) % f64::from(renderer.frame_count)) as f32;
        let mut pixels = vec![0_u32; width as usize * height as usize];
        renderer.renderer.render(frame, &mut pixels, width, height, RenderOptions::default())
            .expect("validated animation frame must render");
        pixels.into_iter().flat_map(u32::to_le_bytes).collect()
    }
    #[cfg(test)]
    pub fn names() -> impl Iterator<Item = AssetId> {
        EMBEDDED.iter().map(|(name, _)| AssetId(name))
    }
    fn renderer(&mut self, id: AssetId) -> &mut RenderAsset {
        self.renderers.entry(id).or_insert_with(|| {
            let bytes = EMBEDDED.iter().find(|(name, _)| *name == id.0)
                .unwrap_or_else(|| panic!("unknown animation asset: {}", id.0)).1;
            // The style's file when it plays, else the built-in one (a hole is never drawn).
            let own = style_picture_of(id).and_then(crate::ui::style_owner::picture).and_then(|own| parse(&own).ok());
            let comp = own.unwrap_or_else(|| parse(bytes).expect("validated embedded animation must parse in tlottie"));
            let frame_count = comp.frame_count();
            let rate = f64::from(comp.frame_rate);
            RenderAsset { renderer: CPURenderer::new(comp), frame_count, rate }
        })
    }
    fn frame(&mut self, id: AssetId, width: u32, height: u32, tick: u64, fps: f64) -> &[u8] {
        let cycle_tick = tick % self.ticks_per_cycle(id, fps);
        let key = CacheKey { asset: id, width, height, tick_in_cycle: cycle_tick, fps_bits: fps.to_bits() };
        if self.frames.contains_key(&key) {
            self.stats.cache_hits.fetch_add(1, Ordering::Relaxed);
            return &self.frames[&key];
        }
        let rgba = self.render(id, width, height, cycle_tick, fps);
        self.stats.renders.fetch_add(1, Ordering::Relaxed);
        let used = self.cache_bytes.entry(id).or_default();
        if *used + rgba.len() <= CACHE_LIMIT_PER_ASSET {
            *used += rgba.len();
            self.frames.insert(key, rgba);
            &self.frames[&key]
        } else {
            // Keep a single uncached frame so the caller can borrow it for this draw.
            self.scratch = rgba;
            &self.scratch
        }
    }
}

struct Node {
    asset: AssetId,
    rect: Rect,
    fps: f64,
    running: bool,
    last_tick: Option<u64>,
}

pub struct Players {
    origin: Instant,
    nodes: HashMap<Key, Node>,
    assets: Assets,
    /// The next key tick of the running films, as the last `tick` (or `sync`, which ends in one) found it.
    next: Option<Instant>,
}
impl Players {
    pub fn new(origin: Instant, stats: Arc<RenderStats>) -> Self {
        Self { origin, nodes: HashMap::new(), assets: Assets::new(stats), next: None }
    }
    /// The tick the films hold now: `None` when none runs (stopped, gone or laid with no area).
    pub fn due(&self) -> Option<Instant> { self.next }
    pub fn sync(&mut self, placements: &[Placement], now: Instant, cx: &mut Cx) {
        let mut seen = HashSet::new();
        for &(key, asset, rect, fps, running) in placements {
            assert!(fps.is_finite() && fps > 0.0, "animation fps must be positive and finite");
            assert!(seen.insert(key), "duplicate animation key");
            if let Some(node) = self.nodes.get_mut(&key) {
                if node.rect != rect || node.asset != asset || node.fps != fps || node.running != running {
                    cx.mark(node.rect);
                    cx.mark(rect);
                    if node.fps != fps || node.asset != asset { node.last_tick = None; }
                    node.asset = asset;
                    node.rect = rect;
                    node.fps = fps;
                    node.running = running;
                    if node.last_tick.is_none() && !running {
                        node.last_tick = Some(tick_number(now.saturating_duration_since(self.origin), fps));
                    }
                }
            } else {
                cx.mark(rect);
                self.nodes.insert(key, Node { asset, rect, fps, running,
                    last_tick: (!running).then(|| tick_number(now.saturating_duration_since(self.origin), fps)) });
            }
        }
        self.nodes.retain(|key, node| {
            if seen.contains(key) { true } else { cx.mark(node.rect); false }
        });
        self.tick(now, cx);
    }
    pub fn tick(&mut self, now: Instant, cx: &mut Cx) {
        self.assets.follow_style();
        let elapsed = now.saturating_duration_since(self.origin);
        let mut next = None;
        let assets = &mut self.assets;
        for node in self.nodes.values_mut() {
            if !node.running || node.rect.empty() { continue; }
            // The picture changes only at a key tick of the film; between keys the last key's picture stays.
            let keys = assets.keys(node.asset, node.fps);
            let tick = tick_number(elapsed, node.fps);
            let shown = keys.shown(tick);
            if node.last_tick != Some(shown) {
                node.last_tick = Some(shown);
                cx.mark(node.rect);
            }
            let Some(key) = keys.next(tick) else { continue };
            let due = self.origin + tick_time(key, elapsed, node.fps);
            next = Some(next.map_or(due, |old: Instant| old.min(due)));
        }
        self.next = next;
        if let Some(due) = next { cx.request_tick_at(due); }
    }
    /// The film of `key` at `opacity` (its node's and its ancestors', `rustam_tree::paint`): a dimmed button dims its
    /// spinner as GTK dims an insensitive spinner.
    pub fn draw(&mut self, key: Key, canvas: &mut Canvas<'_>, damage: &[Rect], opacity: f32) {
        self.assets.follow_style();
        let Some(node) = self.nodes.get(&key) else { return; };
        if node.rect.empty() || !damage.iter().any(|d| !d.intersect(node.rect).empty()) { return; }
        let Some(tick) = node.last_tick else { return; };
        let rect = node.rect;
        let raw = self.assets.frame(node.asset, rect.width() as u32, rect.height() as u32, tick, node.fps);
        // tlottie returns premultiplied RGBA. Composite over the already drawn panel (read back as RGBA,
        // `app::canvas_px`), then let Canvas copy the resulting opaque block under its damage clip.
        let stride = canvas.target.w as usize;
        let background = &*canvas.target.data;
        let mut composed = raw.to_vec();
        let opacity = opacity.clamp(0.0, 1.0);
        // Premultiplied: the opacity scales every channel of the film's pixel alike.
        if opacity < 1.0 { for c in &mut composed { *c = (f32::from(*c) * opacity).round() as u8; } }
        for y in 0..rect.height() as usize {
            for x in 0..rect.width() as usize {
                let src = (y * rect.width() as usize + x) * 4;
                // The film is laid whole (`anim_rects`): a part of it may stand off the frame, which has no pixel there.
                let (Ok(row), Ok(col)) = (usize::try_from(rect.y0 + y as i32), usize::try_from(rect.x0 + x as i32)) else { continue };
                if col >= stride { continue; }
                let dst = (row * stride + col) * 4;
                if dst + 4 > background.len() { continue; }
                let b = &background[dst..dst + 4];
                let under = crate::app::canvas_px([b[0], b[1], b[2], b[3]]);
                let inv = 255 - u16::from(composed[src + 3]);
                for channel in 0..3 {
                    composed[src + channel] = (u16::from(composed[src + channel])
                        + (u16::from(under[channel]) * inv + 127) / 255).min(255) as u8;
                }
                composed[src + 3] = (u16::from(composed[src + 3])
                    + (u16::from(under[3]) * inv + 127) / 255).min(255) as u8;
            }
        }
        canvas.copy_block(rect, &composed, rect.width() as u32);
    }
}

fn tick_number(elapsed: Duration, fps: f64) -> u64 {
    (elapsed.as_secs_f64() * fps).floor() as u64
}
/// When tick `tick` (a later one than at `elapsed`) begins.
fn tick_time(tick: u64, elapsed: Duration, fps: f64) -> Duration {
    let mut due = Duration::from_secs_f64(tick as f64 / fps);
    if due <= elapsed { due += Duration::from_nanos(1); }
    due
}

// The check the build gives its own files (`build.rs` includes this file too); the files of a style take it at their load.
mod validate;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn time_boundaries_loop_and_fps() {
        assert_eq!(tick_number(Duration::from_millis(199), 5.0), 0);
        assert_eq!(tick_number(Duration::from_millis(200), 5.0), 1);
        assert_eq!(tick_number(Duration::from_secs(2), 5.0) % 10, 0);
        assert_eq!(tick_number(Duration::from_millis(200), 10.0), 2);
    }
    #[test]
    fn earliest_deadline_and_idle() {
        let now = Instant::now();
        let mut p = Players::new(now, Arc::default());
        let mut cx = Cx::default();
        let r = Rect::new(0, 0, 40, 40);
        p.sync(&[(1, STATUS_WORKING, r, 5.0, true), (2, STATUS_WORKING, r, 10.0, true)], now, &mut cx);
        assert_eq!(cx.take_deadline(), Some(now + Duration::from_millis(100)));
        p.tick(now + Duration::from_millis(100), &mut cx);
        assert_eq!(cx.take_deadline(), Some(now + Duration::from_millis(200)));
        p.sync(&[(1, STATUS_WORKING, r, 5.0, false), (2, STATUS_WORKING, r, 10.0, false)], now, &mut Cx::default());
        let mut idle = Cx::default();
        p.tick(now + Duration::from_secs(1), &mut idle);
        assert_eq!(idle.take_deadline(), None);
    }
    /// The films hold their next tick themselves (`due`), so a window that reads the full set takes no tick after they
    /// stop: stopping or removing the running ones between two ticks empties it at once.
    #[test]
    fn the_films_hold_their_next_tick_and_drop_it_when_they_stop() {
        let now = Instant::now();
        let mut p = Players::new(now, Arc::default());
        let r = Rect::new(0, 0, 40, 40);
        p.sync(&[(1, STATUS_WORKING, r, 5.0, true), (2, STATUS_WORKING, r, 10.0, true)], now, &mut Cx::default());
        assert_eq!(p.due(), Some(now + Duration::from_millis(100)));
        p.tick(now + Duration::from_millis(100), &mut Cx::default());
        assert_eq!(p.due(), Some(now + Duration::from_millis(200)));
        p.sync(&[(1, STATUS_WORKING, r, 5.0, true), (2, STATUS_WORKING, r, 10.0, false)], now + Duration::from_millis(150), &mut Cx::default());
        assert_eq!(p.due(), Some(now + Duration::from_millis(200)), "the running one keeps its tick");
        p.sync(&[(1, STATUS_WORKING, r, 5.0, false)], now + Duration::from_millis(160), &mut Cx::default());
        assert_eq!(p.due(), None, "none runs: no tick is held");
    }
    /// A film drawn at an opacity (its dimmed button's) shows its pixels at that share over the background, as a picture
    /// at that opacity does; at 1 it is as before.
    #[test]
    fn a_film_is_drawn_at_the_opacity_it_is_given() {
        let Ok(mut fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let now = Instant::now();
        let r = Rect::new(0, 0, 10, 10);
        let shot = |opacity: f32, fonts: &mut crate::fonts::Fonts| {
            let mut p = Players::new(now, Arc::default());
            p.sync(&[(1, STATUS_WORKING, r, 15.0, false)], now, &mut Cx::default());
            let mut d = vec![0u8; 10 * 10 * 4];
            let mut canvas = Canvas::new(crate::app::Target { data: &mut d, w: 10, h: 10 }, fonts, 120);
            p.draw(1, &mut canvas, &[r], opacity);
            let i = (5 * 10 + 5) * 4;
            let px = crate::app::canvas_px([d[i], d[i + 1], d[i + 2], d[i + 3]]);
            [px[0], px[1], px[2]]
        };
        let (full, dim) = (shot(1.0, &mut fonts), shot(0.4, &mut fonts));
        assert_eq!(full, [0xe8, 0xc5, 0x47], "the yellow dot over the black frame");
        for (f, d) in full.iter().zip(dim) { assert!((i32::from(*f) * 2 / 5 - i32::from(d)).abs() <= 1, "{full:?} at 0.4 is {dim:?}"); }
    }
    /// A dimmed film is laid over what the canvas already shows, colour by colour: over a blue fill the yellow dot at
    /// 0.4 is the dot's share plus the blue's rest, red over red and blue over blue (the canvas keeps B, G, R, A).
    #[test]
    fn a_dimmed_film_lies_over_a_coloured_background_channel_by_channel() {
        let Ok(mut fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let now = Instant::now();
        let r = Rect::new(0, 0, 10, 10);
        let mut p = Players::new(now, Arc::default());
        p.sync(&[(1, STATUS_WORKING, r, 15.0, false)], now, &mut Cx::default());
        let mut d = vec![0u8; 10 * 10 * 4];
        let mut canvas = Canvas::new(crate::app::Target { data: &mut d, w: 10, h: 10 }, &mut fonts, 120);
        let blue = [10u8, 60, 200, 255];
        canvas.fill_rect(r, blue);
        p.draw(1, &mut canvas, &[r], 0.4);
        let i = (5 * 10 + 5) * 4;
        let got = crate::app::canvas_px([d[i], d[i + 1], d[i + 2], d[i + 3]]);
        // the dot is opaque yellow (the test above): at 0.4 its share is 102 of 255
        let film = [0xe8u16, 0xc5, 0x47];
        for c in 0..3 {
            let want = (f32::from(film[c]) * 0.4).round() as u16 + (u16::from(blue[c]) * (255 - 102) + 127) / 255;
            assert!((i32::from(got[c]) - i32::from(want)).abs() <= 1, "channel {c}: {got:?}, want about {want}");
        }
    }
    /// The working dot (18 pictures a cycle, a cosine 255 -> 64 -> 255) changes at 14 ticks of 18: the ticks whose
    /// picture stands by no more than the largest step at 15 a second from the one shown are left out, the brightest
    /// (tick 0) and the darkest (tick 9) stay.
    #[test]
    fn the_working_dot_keeps_its_brightest_and_darkest_pictures_and_drops_the_ones_no_step_needs() {
        let mut assets = Assets::new(Arc::default());
        let keys = assets.keys(STATUS_WORKING, 15.0).clone();
        assert_eq!(keys.cycle, 18);
        assert_eq!(keys.ticks, [0, 2, 3, 4, 5, 6, 7, 9, 11, 12, 13, 14, 15, 16], "keys of a cycle");
        // Found once: a second ask draws nothing.
        assert_eq!(assets.keys(STATUS_WORKING, 15.0), &keys);
    }
    /// At the size a dot is drawn (10 px), no step between two shown pictures (the seam of the cycle included) is
    /// bigger than the biggest one between two neighbour ticks at 15 a second.
    #[test]
    fn no_shown_step_of_the_dot_is_bigger_than_its_biggest_step_at_15_a_second() {
        let mut assets = Assets::new(Arc::default());
        let pictures: Vec<Vec<u8>> = (0..18).map(|t| assets.frame(STATUS_WORKING, 10, 10, t, 15.0).to_vec()).collect();
        let biggest = (0..18).map(|t| diff(&pictures[t], &pictures[(t + 1) % 18])).fold((0, 0), |a, b| (a.0.max(b.0), a.1.max(b.1)));
        assert!(biggest.0 >= 30, "the dot blinks: {biggest:?}");
        let keys = assets.keys(STATUS_WORKING, 15.0).ticks.clone();
        for (i, &k) in keys.iter().enumerate() {
            let next = keys[(i + 1) % keys.len()];
            let (peak, sum) = diff(&pictures[k as usize], &pictures[next as usize]);
            assert!(peak <= biggest.0 && sum <= biggest.1, "step {k} -> {next}: ({peak}, {sum}) over {biggest:?}");
        }
    }
    /// The spinner turns: every tick moves its arc further than the one before did, so none is left out.
    #[test]
    fn the_spinner_keeps_every_tick() {
        let mut assets = Assets::new(Arc::default());
        let keys = assets.keys(SPINNER, 15.0);
        assert_eq!(keys.ticks, (0..keys.cycle).collect::<Vec<_>>());
    }
    #[test]
    fn a_still_film_has_one_key_and_no_next() {
        let keys = Keys::find(&[vec![9; 16], vec![9; 16], vec![9; 16]]);
        assert_eq!(keys.ticks, [0]);
        assert_eq!(keys.next(5), None);
        assert_eq!(keys.shown(5), 3);
    }
    /// A running dot marks its square and asks for a tick only at its keys: 14 times a cycle of 18 ticks, the deadline
    /// at tick 0 is the key tick 2 (tick 1 is left out), and a tick between keys draws nothing.
    #[test]
    fn a_running_dot_wakes_and_marks_only_at_its_keys() {
        let now = Instant::now();
        let mut p = Players::new(now, Arc::default());
        let r = Rect::new(0, 0, 10, 10);
        let at = |tick: u64| now + Duration::from_secs_f64(tick as f64 / 15.0) + Duration::from_micros(10);
        let mut cx = Cx::default();
        p.sync(&[(1, STATUS_WORKING, r, 15.0, true)], now, &mut cx);
        assert_eq!(cx.take_deadline(), Some(now + Duration::from_secs_f64(2.0 / 15.0)));
        let mut quiet = Cx::default();
        p.tick(at(1), &mut quiet);
        assert!(quiet.take_marks(r).is_empty(), "tick 1 is not a key");
        let mut marks = 0;
        let mut wakes = 0;
        let mut tick = 0;
        while tick < 18 * 3 {
            let mut cx = Cx::default();
            p.tick(at(tick), &mut cx);
            if !cx.take_marks(r).is_empty() { marks += 1; }
            let due = cx.take_deadline().expect("a running dot has a next key");
            tick = ((due - now).as_secs_f64() * 15.0).round() as u64;
            wakes += 1;
        }
        // Three cycles of 14 keys; the key at tick 0 was shown by the sync already.
        assert_eq!((marks, wakes), (14 * 3 - 1, 14 * 3));
    }
    /// A dot laid with no area (its row scrolled away or folded) asks for no tick, as before.
    #[test]
    fn a_dot_without_area_asks_for_no_tick() {
        let now = Instant::now();
        let mut p = Players::new(now, Arc::default());
        let mut cx = Cx::default();
        p.sync(&[(1, STATUS_WORKING, Rect::new(5, 5, 5, 5), 15.0, true)], now, &mut cx);
        assert_eq!(cx.take_deadline(), None);
        p.tick(now + Duration::from_secs(1), &mut cx);
        assert_eq!(cx.take_deadline(), None);
    }
    #[test]
    fn second_cycle_uses_cache() {
        let stats = Arc::new(RenderStats::default());
        let mut assets = Assets::new(stats.clone());
        let bright = assets.frame(STATUS_WORKING, 40, 40, 0, 15.0).to_vec();
        let dim = assets.frame(STATUS_WORKING, 40, 40, 9, 15.0).to_vec();
        assert!(dim.as_chunks::<4>().0.iter().any(|p| p[3] > 0), "asset must paint visible pixels");
        assert_ne!(dim, bright, "opacity phases must differ");
        // 1.2 s at 15 pictures a second: a cycle of 18 pictures, each made once.
        for tick in 0..36 { let _ = assets.frame(STATUS_WORKING, 40, 40, tick, 15.0); }
        assert_eq!(stats.counts(), (18, 20));
    }
    /// The pixel in the middle of a `side` × `side` RGBA frame.
    fn middle(frame: &[u8], side: usize) -> [u8; 4] { let i = (side / 2 * side + side / 2) * 4; [frame[i], frame[i + 1], frame[i + 2], frame[i + 3]] }
    #[test]
    fn the_working_dot_is_a_yellow_disc_across_its_square_that_blinks_as_the_old_hub_did() {
        let mut assets = Assets::new(Arc::default());
        // The old hub: opacity 1 -> 0.25 -> 1 along a cosine over 1200 ms; `.busy-dot { color: #e8c547 }`.
        let full = assets.frame(STATUS_WORKING, 10, 10, 0, 15.0).to_vec();
        assert_eq!(middle(&full, 10), [0xe8, 0xc5, 0x47, 0xff]);
        // Across the whole square: the middle of each edge is half covered or more, the corner is empty.
        for i in [5 * 4, (5 * 10) * 4, (5 * 10 + 9) * 4, (9 * 10 + 5) * 4] { assert!(full[i + 3] >= 0x80, "edge pixel at {i} is {}", full[i + 3]); }
        assert!(full[3] < 0x40, "the corner is outside the disc");
        let low = assets.frame(STATUS_WORKING, 10, 10, 9, 15.0).to_vec();
        assert!((i32::from(middle(&low, 10)[3]) - 64).abs() <= 2, "a quarter at the middle of the blink: {:?}", middle(&low, 10));
        let ticks: Vec<u8> = (0..19).map(|t| middle(assets.frame(STATUS_WORKING, 10, 10, t, 15.0), 10)[3]).collect();
        assert_eq!(ticks[18], ticks[0], "the cycle closes without a jump");
        assert_eq!(ticks[1], ticks[17]);
        assert!(ticks[..10].windows(2).all(|w| w[0] >= w[1]) && ticks[9..].windows(2).all(|w| w[0] <= w[1]));
    }
    #[test]
    fn an_animation_of_a_style_replaces_the_built_in_one_and_a_broken_one_does_not() {
        let dir = rustam_testdir::TestDir::new("anim-style", "swap");
        let style = dir.path().join("s");
        std::fs::create_dir_all(style.join("pictures")).unwrap();
        std::fs::write(style.join("style.toml"), "").unwrap();
        let (_, working) = EMBEDDED.iter().find(|(name, _)| *name == STATUS_WORKING.0).unwrap();
        let mut assets = Assets::new(Arc::default());
        let built_in = assets.frame(SPINNER, 16, 16, 4, 15.0).to_vec();
        // the style gives the spinner another film: the renderers and the frames made of the built-in one go
        std::fs::write(style.join("pictures/spinner.tgs"), working).unwrap();
        rustam_style::set(rustam_style::Style::load(&style).0);
        assets.follow_style();
        assert_ne!(assets.frame(SPINNER, 16, 16, 4, 15.0), &built_in[..], "the style's film is drawn");
        // a file that is not an animation: the built-in one is back, no hole and no panic
        std::fs::write(style.join("pictures/spinner.tgs"), "junk").unwrap();
        rustam_style::set(rustam_style::Style::load(&style).0);
        assets.follow_style();
        assert_eq!(assets.frame(SPINNER, 16, 16, 4, 15.0), &built_in[..]);
        assert!(usable(working).is_ok() && usable(b"junk").is_err());
    }
    #[test]
    fn the_spinner_is_a_numbered_asset_that_turns_once_a_second() {
        let (_, bytes) = EMBEDDED.iter().find(|(name, _)| *name == SPINNER.0).expect("spinner.tgs is embedded");
        validate::check_tgs(bytes).expect("spinner passes the asset check");
        assert_eq!(numbered(number(SPINNER)), Some(SPINNER));
        assert_eq!(numbered(number(STATUS_WORKING)), Some(STATUS_WORKING));
        assert_eq!(numbered(0), None);
        let mut assets = Assets::new(Arc::default());
        let first = assets.frame(SPINNER, 16, 16, 0, 15.0).to_vec();
        assert!(first.as_chunks::<4>().0.iter().any(|p| p[3] > 0x80), "the arc is drawn");
        assert_ne!(assets.frame(SPINNER, 16, 16, 4, 15.0), &first[..], "a quarter of a second later it has turned");
        assert_eq!(assets.frame(SPINNER, 16, 16, 15, 15.0), &first[..], "one turn takes 15 pictures");
        assert!(first.as_chunks::<4>().0.iter().all(|p| p[3] == 0 || (p[0] == p[1] && p[1] == p[2])), "grey: the text colour");
    }
    #[test]
    fn every_embedded_asset_passes_the_check() {
        for (name, bytes) in EMBEDDED { validate::check_tgs(bytes).unwrap_or_else(|e| panic!("{name}: {e}")); }
    }
    #[test]
    fn rejects_raster_asset_in_temporary_tgs() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(br#"{"fr":60,"ip":0,"op":120,"assets":[{"id":"image_0","p":"photo.png"}],"layers":[]}"#).unwrap();
        let reason = validate::check_tgs(&encoder.finish().unwrap()).unwrap_err();
        assert!(reason.contains("raster image asset"), "{reason}");
    }
    #[test]
    #[ignore]
    fn frame_time() {
        let mut assets = Assets::new(Arc::default());
        for id in Assets::names() {
            let mut samples = Vec::new();
            for tick in 0..1000 {
                assets.frames.clear();
                assets.cache_bytes.clear();
                let start = Instant::now();
                let _ = assets.frame(id, 40, 40, tick, 15.0);
                samples.push(start.elapsed().as_secs_f64() * 1e6);
            }
            samples.sort_unstable_by(f64::total_cmp);
            let median = samples[500];
            println!("{}: 40x40 median {:.2} µs, p99 {:.2} µs", id.0, median, samples[990]);
            assert!(median < 200.0, "{} median frame render is too slow", id.0);
        }
    }
}
