use crate::app::{Canvas, Cx, PixelOrder, Rect};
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

pub struct Assets {
    renderers: HashMap<AssetId, RenderAsset>,
    frames: HashMap<CacheKey, Vec<u8>>,
    cache_bytes: HashMap<AssetId, usize>,
    stats: Arc<RenderStats>,
    scratch: Vec<u8>,
}
struct RenderAsset {
    renderer: CPURenderer,
    frame_count: u32,
    duration: f64,
}
impl Assets {
    pub fn new(stats: Arc<RenderStats>) -> Self {
        Self { renderers: HashMap::new(), frames: HashMap::new(), cache_bytes: HashMap::new(), stats, scratch: Vec::new() }
    }
    #[cfg(test)]
    pub fn names() -> impl Iterator<Item = AssetId> {
        EMBEDDED.iter().map(|(name, _)| AssetId(name))
    }
    fn renderer(&mut self, id: AssetId) -> &mut RenderAsset {
        self.renderers.entry(id).or_insert_with(|| {
            let bytes = EMBEDDED.iter().find(|(name, _)| *name == id.0)
                .unwrap_or_else(|| panic!("unknown animation asset: {}", id.0)).1;
            let mut json = Vec::new();
            GzDecoder::new(bytes).read_to_end(&mut json).expect("embedded animation gzip");
            let options = ParseOptions { channel_order: ChannelOrder::Rgba, ..ParseOptions::default() };
            let comp = Composition::parse_with_options(&json, &Limits::default(), &options)
                .expect("validated embedded animation must parse in tlottie");
            let frame_count = comp.frame_count();
            let duration = f64::from(comp.duration_secs());
            RenderAsset { renderer: CPURenderer::new(comp), frame_count, duration }
        })
    }
    fn frame(&mut self, id: AssetId, width: u32, height: u32, tick: u64, fps: f64) -> &[u8] {
        let renderer = self.renderer(id);
        let duration = renderer.duration;
        let count = renderer.frame_count;
        let ticks_per_cycle = (duration * fps).ceil().max(1.0) as u64;
        let cycle_tick = tick % ticks_per_cycle;
        let key = CacheKey { asset: id, width, height, tick_in_cycle: cycle_tick, fps_bits: fps.to_bits() };
        if self.frames.contains_key(&key) {
            self.stats.cache_hits.fetch_add(1, Ordering::Relaxed);
            return &self.frames[&key];
        }
        let frame = ((cycle_tick as f64 / fps * f64::from(count) / duration) % f64::from(count)) as f32;
        let mut pixels = vec![0_u32; width as usize * height as usize];
        self.renderer(id).renderer.render(frame, &mut pixels, width, height, RenderOptions::default())
            .expect("validated animation frame must render");
        self.stats.renders.fetch_add(1, Ordering::Relaxed);
        let rgba: Vec<u8> = pixels.into_iter().flat_map(u32::to_le_bytes).collect();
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
}
impl Players {
    pub fn new(origin: Instant, stats: Arc<RenderStats>) -> Self {
        Self { origin, nodes: HashMap::new(), assets: Assets::new(stats) }
    }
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
        let elapsed = now.saturating_duration_since(self.origin);
        let mut next = None;
        for node in self.nodes.values_mut() {
            if !node.running || node.rect.empty() { continue; }
            let tick = tick_number(elapsed, node.fps);
            if node.last_tick != Some(tick) {
                node.last_tick = Some(tick);
                cx.mark(node.rect);
            }
            let due = self.origin + next_tick(elapsed, node.fps);
            next = Some(next.map_or(due, |old: Instant| old.min(due)));
        }
        if let Some(due) = next { cx.request_tick_at(due); }
    }
    pub fn draw(&mut self, key: Key, canvas: &mut Canvas<'_>, damage: &[Rect]) {
        let Some(node) = self.nodes.get(&key) else { return; };
        if node.rect.empty() || !damage.iter().any(|d| !d.intersect(node.rect).empty()) { return; }
        let Some(tick) = node.last_tick else { return; };
        let rect = node.rect;
        let raw = self.assets.frame(node.asset, rect.width() as u32, rect.height() as u32, tick, node.fps);
        // tlottie returns premultiplied RGBA. Composite over the already drawn panel,
        // then let Canvas copy the resulting opaque block under its damage clip.
        let stride = canvas.frame.pixmap.width() as usize;
        let background = canvas.frame.pixmap.data();
        let mut composed = raw.to_vec();
        for y in 0..rect.height() as usize {
            for x in 0..rect.width() as usize {
                let src = (y * rect.width() as usize + x) * 4;
                let dst = ((rect.y0 as usize + y) * stride + rect.x0 as usize + x) * 4;
                if dst + 4 > background.len() { continue; }
                let inv = 255 - u16::from(composed[src + 3]);
                for channel in 0..3 {
                    composed[src + channel] = (u16::from(composed[src + channel])
                        + (u16::from(background[dst + channel]) * inv + 127) / 255).min(255) as u8;
                }
                composed[src + 3] = (u16::from(composed[src + 3])
                    + (u16::from(background[dst + 3]) * inv + 127) / 255).min(255) as u8;
            }
        }
        canvas.copy_block(rect, &composed, rect.width() as u32, PixelOrder::Rgba);
    }
}

fn tick_number(elapsed: Duration, fps: f64) -> u64 {
    (elapsed.as_secs_f64() * fps).floor() as u64
}
fn next_tick(elapsed: Duration, fps: f64) -> Duration {
    let tick = tick_number(elapsed, fps);
    let mut due = Duration::from_secs_f64((tick + 1) as f64 / fps);
    if due <= elapsed { due += Duration::from_nanos(1); }
    due
}

#[cfg(test)]
#[path = "validate.rs"]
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
    #[test]
    fn second_cycle_uses_cache() {
        let stats = Arc::new(RenderStats::default());
        let mut assets = Assets::new(stats.clone());
        let dim = assets.frame(STATUS_WORKING, 40, 40, 0, 5.0).to_vec();
        let bright = assets.frame(STATUS_WORKING, 40, 40, 5, 5.0).to_vec();
        assert!(dim.as_chunks::<4>().0.iter().any(|p| p[3] > 0), "asset must paint visible pixels");
        assert_ne!(dim, bright, "scale and opacity phases must differ");
        for tick in 0..20 { let _ = assets.frame(STATUS_WORKING, 40, 40, tick, 5.0); }
        assert_eq!(stats.counts(), (10, 12));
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
                let _ = assets.frame(id, 40, 40, tick, 5.0);
                samples.push(start.elapsed().as_secs_f64() * 1e6);
            }
            samples.sort_unstable_by(f64::total_cmp);
            let median = samples[500];
            println!("{}: 40x40 median {:.2} µs, p99 {:.2} µs", id.0, median, samples[990]);
            assert!(median < 200.0, "{} median frame render is too slow", id.0);
        }
    }
}
