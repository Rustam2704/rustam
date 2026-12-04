//! Pictures of a list of files, for any panel: a strip of thumbnails (`strip`) and the viewer over the whole window, as a
//! lightbox (`Ui::gallery_open`): a dark backdrop, the picture fitted inside its margins keeping its aspect and centred,
//! "N / M  name" under it;
//! Left and Right go to the neighbours of the list (stopping at its ends), Esc or a click anywhere closes it. It opens and
//! closes at once (no animation).
//!
//! The pixels: `Gallery` owns them, by (file, pixel box). Before each layout the window says which files its panels show
//! (`Ui::gallery_prepare`, the one place that gathers them: the Questions panel's pictures, the viewer's picture); what is
//! new is decoded on the gallery's worker (the window's decoder `icons::decode_picture`, scaled by the reader's `shrink`)
//! and comes back through the loop's channel, which wakes the loop (`Ui::wake` takes it and rebuilds); what no panel
//! shows any more is dropped. Without a loop (a test) a picture is made at once. The tree names a picture through
//! `ImageSource::Raster` with an id of the reserved range `IDS` (`thumb_id`, `viewer_id`); the painter blends it into its
//! leaf, fitted keeping the aspect (`fit`).
//!
//! The right button on a picture (a thumbnail, the viewer's picture) opens its menu, "Copy image" and "Copy path"
//! (`Target::Image`). "Copy image" reads the file and makes it PNG on a thread of its own (`image_copy`); the copy comes
//! back through the loop's channel and goes to the window's clipboard with the ticket of its ask (`Cx::ask_image_copy`,
//! `Cx::copy_image`); the clipboard takes it only when no copy was asked after it, and says so (`InputEvent::ImageCopied`,
//! a toast).

use crate::i18n::{tr, tr_key, tr_known, trf};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use calloop::{LoopHandle, channel};
use rustam_tree::{Align, Anchor, Behave, Color, Cursor, Edges, Fills, Flex, ImageSource, ImageSpec, Justify, Key, Kind, Leaf, Node, Overlay, Point, RectPx, Side, Wrap, logical_px};
use tiny_skia::Pixmap;
use super::Ui;
use super::menu::{Act, Menu, Target, WIDTH, item};
use super::reader::{fit_in, is_image_file, shrink, thumbable};
use super::widgets::{HOVER, MUTED, PRESSED, fill, fixed, text};
use crate::app::{Board, Cx, ImageCopy};
use crate::wl::input::InputEvent;

/// The box of a thumbnail (logical points); the picture is fitted in it keeping its aspect.
pub const THUMB_W: f32 = 160.0;
pub const THUMB_H: f32 = 120.0;
const GAP: f32 = 6.0;
/// The height of the viewer's line "N / M  name" (logical points).
const CAPTION: f32 = 32.0;
/// The room between the window's edge and the viewer's picture (and its line), logical points.
const MARGIN: f32 = 24.0;
const PLATE: Color = Color { r: 0x1c, g: 0x22, b: 0x27, a: 255 };
const BACKDROP: Color = Color { r: 0x08, g: 0x0a, b: 0x0c, a: 235 };
const LIGHT: Color = Color { r: 0xe8, g: 0xec, b: 0xef, a: 255 };
/// The ids of the gallery's pictures in `ImageSource::Raster` ("GALL" in the high half; the card screen's is far away).
const IDS: u64 = 0x4741_4c4c_0000_0000;
const IDS_MASK: u64 = 0xffff_ffff_0000_0000;
/// The viewer's pictures: this bit and the picture's place in the viewer's list.
const VIEWER: u64 = 0x4000_0000;
/// Set in the id a node names once its picture is made: the node changes with it, so the tree's damage repaints it (a
/// picture that came after the last paint is drawn; the next one in the viewer is drawn over the one before).
const MADE: u64 = 0x8000_0000;

/// Whether a raster id names a gallery picture.
pub fn is_gallery_id(id: u64) -> bool { id & IDS_MASK == IDS }
/// The id of the thumbnail of a file (never a viewer's).
pub fn thumb_id(path: &Path) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    IDS | (h.finish() & 0x3fff_ffff).max(1)
}
/// The id of the viewer's picture at place `at` of its list.
pub fn viewer_id(at: usize) -> u64 { IDS | VIEWER | (at as u64 & 0x3fff_ffff) }
pub fn viewer_key() -> Key { Key::from_text("gallery-viewer") }
fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}
/// Whether a file gets a picture: a picture file the decoder takes (at most the reader's size limit).
fn shows(path: &Path) -> bool { is_image_file(path) && thumbable(path) }

/// A row of thumbnails (wraps to the column's width), one per path; thumbnail i has key `key.child_number(i as u64)`,
/// is clickable (hover/pressed fill), its tooltip is the file name. An unreadable/missing file shows a small plate with
/// its file name instead (never a panic). Thumbnail box at most 160×120 logical points, aspect kept.
pub fn strip(key: Key, paths: &[PathBuf], gallery: &Gallery) -> Node {
    let mut row = Node::new(key, Kind::Row);
    row.size.w = fill();
    row.flex = Flex { gap: GAP, align: Align::Start, wrap: Some(Wrap { cell_w: 0.0, columns: 0, own_widths: true }), ..Flex::default() };
    row.children = paths.iter().enumerate().map(|(i, path)| thumb(key.child_number(i as u64), path, gallery)).collect();
    row
}
fn thumb(key: Key, path: &Path, gallery: &Gallery) -> Node {
    let mut n = Node::new(key, Kind::Col);
    n.size.w = fixed(THUMB_W); n.size.h = fixed(THUMB_H);
    n.flex.align = Align::Center; n.flex.justify = Justify::Center;
    n.style.radius = 4.0;
    n.style.padding = Edges { left: 2.0, top: 2.0, right: 2.0, bottom: 2.0 };
    n.style.fill = Some(Fills { normal: PLATE, hover: Some(HOVER), pressed: Some(PRESSED), disabled: None, selected: None });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
    n.behave.tooltip = Some(name_of(path));
    if shows(path) {
        let mut picture = Node::new(key.child_text("picture"), Kind::Leaf(Leaf::Image(ImageSpec { source: ImageSource::Raster(gallery.shown_id(thumb_id(path))), tint: None, round: false })));
        picture.size.w = fill(); picture.size.h = fill();
        n.children.push(picture);
    } else {
        let mut plate = text(key.child_text("plate"), name_of(path), MUTED, 12.0, true);
        plate.size.w = fixed(THUMB_W - 12.0);
        n.children.push(plate);
    }
    n
}
/// Which thumbnail of a strip under `key` this clicked key is.
pub fn hit(strip: Key, clicked: Key, count: usize) -> Option<usize> {
    (0..count).find(|&i| {
        let k = strip.child_number(i as u64);
        clicked == k || clicked == k.child_text("picture") || clicked == k.child_text("plate")
    })
}
/// `rect` narrowed to a picture of `w`×`h` fitted in it keeping its aspect, centred; a picture smaller than `rect` keeps
/// its own size (never past 100 %: a small picture blown up reads soft, the critic's C7 26.11).
pub fn fit(rect: RectPx, w: u32, h: u32) -> RectPx {
    let (fw, fh) = fit_down(i32::try_from(w).unwrap_or(i32::MAX), i32::try_from(h).unwrap_or(i32::MAX), (rect.w.max(1), rect.h.max(1)));
    RectPx { x: rect.x + (rect.w - fw) / 2, y: rect.y + (rect.h - fh) / 2, w: fw, h: fh }
}
/// A picture of `w`×`h` in a box: fitted keeping its aspect when it is bigger than the box, else its own size.
fn fit_down(w: i32, h: i32, (bw, bh): (i32, i32)) -> (i32, i32) {
    if w > 0 && h > 0 && w <= bw && h <= bh { (w, h) } else { fit_in(w, h, (bw, bh)) }
}
/// The pixel box of the viewer's picture in the window's box `area`: all of it but the margins and the line under the
/// picture.
pub fn viewer_px(area: RectPx, scale120: u32) -> (u32, u32) {
    let margin = logical_px(MARGIN, scale120);
    ((area.w - 2 * margin).max(0).unsigned_abs(), (area.h - 2 * margin - logical_px(CAPTION, scale120)).max(0).unsigned_abs())
}

/// A picture asked for: the file and the pixel box it is fitted in.
type Want = (PathBuf, (u32, u32));
type Made = (Want, Option<Pixmap>);
/// Why a picture cannot be copied, made on the worker (English) and translated where the window shows it (`tr_known`).
const OVER_LIMIT: &str = tr_key("it is over 64 MiB");
const _: () = assert!(crate::wl::clipboard::READ_LIMIT >> 20 == 64, "OVER_LIMIT tells the limit");
const NOT_A_PICTURE: &str = tr_key("it is not a PNG, JPEG, GIF, WebP or BMP picture");
const UNDECODABLE: &str = tr_key("the picture cannot be decoded");
const EMPTY_PICTURE: &str = tr_key("the picture is empty");
/// What the picture menu's "Copy image" made of its file on the worker (`image_copy`).
type Copied = Result<ImageCopy, String>;
enum Slot { Pending, Ready(Pixmap), Failed }
struct Viewer { paths: Vec<PathBuf>, at: usize }
/// What comes back to the loop: a picture fitted in its box (the worker), or a file made ready for the clipboard (the thread
/// of that copy), with the number of its ask.
enum Done { Picture(Made), Copy(u64, Copied) }

/// The decoding of a picture into its box (on the worker): `None` when the file cannot be read or decoded.
fn make((path, (w, h)): &Want) -> Option<Pixmap> {
    if !thumbable(path) { return None; }
    let bytes = std::fs::read(path).ok()?;
    let (sw, sh, rgba) = super::icons::decode_picture(&bytes)?;
    let (dw, dh) = fit_down(i32::try_from(sw).ok()?, i32::try_from(sh).ok()?, (i32::try_from(*w).ok()?, i32::try_from(*h).ok()?));
    shrink(sw, sh, &rgba, dw.unsigned_abs(), dh.unsigned_abs())
}

/// A picture file made ready for the clipboard (on the worker): its bytes in its own type, told by its content, and a PNG
/// of it when it is not one (the window's decoder, encoded by tiny-skia). The error says why it cannot be copied.
pub(crate) fn image_copy(path: &Path) -> Copied {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > crate::wl::clipboard::READ_LIMIT as u64 { return Err(OVER_LIMIT.to_owned()); }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let mime = super::icons::picture_mime(&bytes).ok_or(NOT_A_PICTURE)?;
    let png = if mime == "image/png" { None } else {
        let (w, h, rgba) = super::icons::decode_picture(&bytes).ok_or(UNDECODABLE)?;
        let size = tiny_skia::IntSize::from_wh(u32::try_from(w).map_err(|e| e.to_string())?, u32::try_from(h).map_err(|e| e.to_string())?).ok_or(EMPTY_PICTURE)?;
        let pixmap = Pixmap::from_vec(rgba, size).ok_or(UNDECODABLE)?;
        Some(pixmap.encode_png().map_err(|e| e.to_string())?)
    };
    Ok(ImageCopy { mime, bytes, png, path: path.to_owned() })
}

/// The viewer and the pixels of the pictures shown (see the module's head).
#[derive(Default)]
pub struct Gallery {
    viewer: Option<Viewer>,
    slots: HashMap<Want, Slot>,
    /// The raster ids of the last prepare and the picture each names.
    ids: HashMap<u64, Want>,
    made: Rc<RefCell<VecDeque<Made>>>,
    /// The copies made ready off the loop, each with the ticket of its ask (`Cx::ask_image_copy`); the window's clipboard
    /// decides whether it is still wanted (`clipboard::Order`).
    copied: Rc<RefCell<VecDeque<(u64, Copied)>>>,
    jobs: Option<std::sync::mpsc::Sender<Want>>,
    /// The loop's channel, for the thread of each copy.
    done: Option<channel::Sender<Done>>,
    /// The file the picture menu was opened on (`Target::Image`): its items act on it.
    menu: Option<PathBuf>,
}
impl Gallery {
    /// Join the window's loop: the worker starts; what it and the copies' threads make lands in `made` and `copied` through
    /// the loop's channel. The worker ends when the window drops its end of the queue.
    pub fn attach<D: 'static>(&mut self, handle: &LoopHandle<'static, D>) {
        let (tx, rx) = channel::channel::<Done>();
        let (made, copied) = (self.made.clone(), self.copied.clone());
        if let Err(error) = handle.insert_source(rx, move |event, _, _| match event {
            channel::Event::Msg(Done::Picture(done)) => made.borrow_mut().push_back(done),
            channel::Event::Msg(Done::Copy(n, done)) => copied.borrow_mut().push_back((n, done)),
            channel::Event::Closed => {}
        }) {
            eprintln!("rustam: gallery channel: {error}");
            return;
        }
        self.done = Some(tx.clone());
        let (jobs, queue) = std::sync::mpsc::channel::<Want>();
        let worker = std::thread::Builder::new().name("rustam-gallery".into()).spawn(move || {
            for want in queue {
                // A picture that panics the decoder takes only itself, and is told as unreadable.
                let pixmap = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| make(&want))).ok().flatten();
                if tx.send(Done::Picture((want, pixmap))).is_err() { break; }
            }
        });
        match worker { Ok(_) => self.jobs = Some(jobs), Err(error) => eprintln!("rustam: gallery worker: {error}") }
    }
    /// "Copy image": the file is read and made ready on a thread of its own (a big picture does not hold the thumbnails
    /// back); the copy comes back through `take_copies`. Without a loop (a test) it is made at once.
    fn copy(&mut self, path: PathBuf, n: u64) {
        if let Some(tx) = self.done.clone() {
            let job = path.clone();
            let thread = std::thread::Builder::new().name("rustam-copy".into()).spawn(move || {
                // A picture that panics the decoder takes only its own thread, and is told as one that cannot be decoded.
                let copied = std::panic::catch_unwind(|| image_copy(&job)).unwrap_or_else(|_| Err(UNDECODABLE.into()));
                let _ = tx.send(Done::Copy(n, copied));
            });
            match thread { Ok(_) => return, Err(error) => eprintln!("rustam: copy thread: {error}") }
        }
        self.copied.borrow_mut().push_back((n, image_copy(&path)));
    }
    /// The copies made ready since the last take, with the tickets of their asks.
    fn take_copies(&mut self) -> Vec<(u64, Copied)> { self.copied.borrow_mut().drain(..).collect() }
    /// The files the panels show as thumbnails, at the window's scale, and the viewer's pixel box: what is new is asked of
    /// the worker, what is shown no more goes.
    pub(super) fn prepare(&mut self, thumbs: &[PathBuf], scale120: u32, viewer_px: (u32, u32)) {
        let side = (logical_px(THUMB_W, scale120).max(1).unsigned_abs(), logical_px(THUMB_H, scale120).max(1).unsigned_abs());
        let mut ids = HashMap::new();
        for path in thumbs.iter().filter(|p| shows(p)) { ids.insert(thumb_id(path), (path.clone(), side)); }
        if let Some(v) = &self.viewer && viewer_px.0 > 0 && viewer_px.1 > 0 { ids.insert(viewer_id(v.at), (v.paths[v.at].clone(), viewer_px)); }
        self.slots.retain(|want, _| ids.values().any(|w| w == want));
        let new: Vec<Want> = ids.values().filter(|w| !self.slots.contains_key(*w)).cloned().collect();
        for want in new { self.ask(want); }
        self.ids = ids;
    }
    fn ask(&mut self, want: Want) {
        let sent = self.jobs.as_ref().is_some_and(|jobs| jobs.send(want.clone()).is_ok());
        let slot = if sent { Slot::Pending } else { make(&want).map_or(Slot::Failed, Slot::Ready) };
        self.slots.insert(want, slot);
    }
    /// The pictures the worker made since the last take; true when one that is still wanted came.
    pub(super) fn take(&mut self) -> bool {
        let made: Vec<Made> = self.made.borrow_mut().drain(..).collect();
        let mut changed = false;
        for (want, pixmap) in made {
            if let Some(slot) = self.slots.get_mut(&want) && matches!(slot, Slot::Pending) {
                *slot = pixmap.map_or(Slot::Failed, Slot::Ready);
                changed = true;
            }
        }
        changed
    }
    /// The pixels a raster id of the gallery names, once made.
    pub fn pixmap(&self, id: u64) -> Option<&Pixmap> {
        match self.slots.get(self.ids.get(&(id & !MADE))?)? { Slot::Ready(p) => Some(p), Slot::Pending | Slot::Failed => None }
    }
    /// The id a node names for picture `id`: with `MADE` once its pixels are there.
    pub fn shown_id(&self, id: u64) -> u64 { if self.pixmap(id).is_some() { id | MADE } else { id } }
    fn failed(&self, id: u64) -> bool { matches!(self.ids.get(&id).and_then(|w| self.slots.get(w)), Some(Slot::Failed)) }
    pub(super) fn is_open(&self) -> bool { self.viewer.is_some() }
    /// The viewer's place: (picture shown, from 0; pictures of the list).
    #[cfg(test)]
    pub(super) fn position(&self) -> Option<(usize, usize)> { self.viewer.as_ref().map(|v| (v.at, v.paths.len())) }
    fn show(&mut self, paths: Vec<PathBuf>, at: usize) -> bool {
        if paths.is_empty() { return false; }
        let at = at.min(paths.len() - 1);
        self.viewer = Some(Viewer { paths, at });
        true
    }
    fn close(&mut self) -> bool { self.viewer.take().is_some() }
    /// The neighbour picture: no wrapping, nothing changes at the ends.
    fn step(&mut self, by: isize) -> bool {
        let Some(v) = self.viewer.as_mut() else { return false };
        match v.at.checked_add_signed(by).filter(|n| *n < v.paths.len()) {
            Some(n) => { v.at = n; true }
            None => false,
        }
    }
    /// The viewer over the window's box `work` (a modal branch the size of it at its place), the picture and its line inside
    /// the margins.
    pub(super) fn branch(&self, work: RectPx, scale120: u32) -> Option<Node> {
        let v = self.viewer.as_ref()?;
        let pt = |px: i32| px as f32 * 120.0 / scale120.max(1) as f32;
        let mut n = Node::new(viewer_key(), Kind::Col);
        n.size.w = fixed(pt(work.w)); n.size.h = fixed(pt(work.h));
        n.flex.align = Align::Center;
        n.style.padding = Edges { left: MARGIN, top: MARGIN, right: MARGIN, bottom: MARGIN };
        n.style.fill = Some(Fills { normal: BACKDROP, hover: None, pressed: None, disabled: None, selected: None });
        n.behave = Behave { click: true, cursor: Cursor::Arrow, ..Behave::default() };
        n.overlay = Some(Overlay { anchor: Anchor::Point(Point { x: work.x, y: work.y }), min_width_of_anchor: false, prefer: Side::Below, modal: true });
        let mut picture = Node::new(viewer_key().child_text("picture"), Kind::Leaf(Leaf::Image(ImageSpec { source: ImageSource::Raster(self.shown_id(viewer_id(v.at))), tint: None, round: false })));
        // As wide as the box inside the margins: a child of a centring column is as wide as its content, which a picture
        // has none of.
        picture.size.w = fixed((pt(work.w) - 2.0 * MARGIN).max(0.0)); picture.size.h = fixed((pt(work.h) - 2.0 * MARGIN - CAPTION).max(0.0));
        n.children.push(picture);
        let path = &v.paths[v.at];
        let unread = if self.failed(viewer_id(v.at)) { tr(" (could not be read)") } else { "".into() };
        let mut line = Node::new(viewer_key().child_text("line"), Kind::Row);
        line.size.w = fill(); line.size.h = fixed(CAPTION);
        line.flex.align = Align::Center; line.flex.justify = Justify::Center;
        line.children.push(text(viewer_key().child_text("line").child_text("text"), format!("{} / {}  {}{unread}", v.at + 1, v.paths.len(), name_of(path)), LIGHT, 13.0, false));
        n.children.push(line);
        Some(n)
    }
}

/// A script's steps of the viewer.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// `gallery-open PATH [PATH…] [@N]`: the viewer on those files, at picture N (from 0; the first without it).
    Open(Vec<PathBuf>, usize),
    /// `gallery-next`, `gallery-prev`: Right, Left.
    Next,
    Prev,
    /// `gallery-close`: Esc.
    Close,
    /// `gallery-menu`: the right button on the viewer's picture (its menu: Copy image, Copy path).
    Menu,
    /// `image-copy`: "Copy image" of the open picture menu.
    Copy,
}
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let part = part.trim();
    let (word, rest) = part.split_once(' ').map_or((part, ""), |(w, r)| (w, r.trim()));
    Some(match word {
        "gallery-next" => Ok(Step::Next),
        "gallery-prev" => Ok(Step::Prev),
        "gallery-close" => Ok(Step::Close),
        "gallery-menu" => Ok(Step::Menu),
        "image-copy" => Ok(Step::Copy),
        "gallery-open" => {
            let (mut paths, mut at) = (Vec::new(), 0);
            for w in rest.split_whitespace() {
                match w.strip_prefix('@') {
                    Some(n) => match n.parse::<usize>() { Ok(n) => at = n, Err(_) => return Some(Err(format!("gallery-open: not a number: {w}"))) },
                    None => paths.push(PathBuf::from(w)),
                }
            }
            if paths.is_empty() { Err("gallery-open: PATH expected".into()) } else { Ok(Step::Open(paths, at)) }
        }
        _ => return None,
    })
}

impl Ui {
    /// Opens the viewer over `paths` at `at` (rebuilds).
    pub(super) fn gallery_open(&mut self, paths: Vec<PathBuf>, at: usize, cx: &mut Cx) {
        if self.gallery.show(paths, at) { self.rebuild(cx); }
    }
    pub(super) fn gallery_is_open(&self) -> bool { self.gallery.is_open() }
    /// Before each layout: the pictures every panel shows and the viewer's box (the one place that gathers them).
    pub(super) fn gallery_prepare(&mut self) {
        let mut thumbs = self.ask_images();
        thumbs.extend(self.report_images());
        let px = viewer_px(self.viewer_area(), self.state.scale120);
        self.gallery.prepare(&thumbs, self.state.scale120, px);
    }
    /// The viewer's branch over the whole window.
    pub(super) fn gallery_branch(&self) -> Option<Node> { self.gallery.branch(self.viewer_area(), self.state.scale120) }
    /// What the viewer covers: the whole window, over all its parts, as a lightbox.
    pub(super) fn viewer_area(&self) -> RectPx { RectPx { x: 0, y: 0, w: self.state.viewport.w, h: self.state.viewport.h } }
    /// The pictures made on the worker: the window is laid out again when one it shows came. A copy made ready goes to
    /// the clipboard.
    pub(super) fn gallery_wake(&mut self, cx: &mut Cx) {
        if self.gallery.take() { self.rebuild(cx); }
        self.gallery_copies(cx);
    }
    /// The copies made ready: each goes to the window's clipboard with the ticket of its ask (it takes it when no copy was
    /// asked after it, and says so: `gallery_copied`); one that could not be made says why.
    fn gallery_copies(&mut self, cx: &mut Cx) {
        for (ticket, copied) in self.gallery.take_copies() {
            match copied {
                Ok(image) => cx.copy_image(ticket, image),
                Err(why) => self.toast_error(trf("Could not copy the image: {0}", &[&tr_known(&why)]), cx),
            }
        }
    }
    /// The window's clipboard took a copied picture (`InputEvent::ImageCopied`): a toast says so.
    pub(super) fn gallery_copied(&mut self, cx: &mut Cx) { self.toast(tr("Image copied!"), cx); }
    /// The file of the picture at the device point `p`: the open viewer's picture (where it is drawn in its box), or, with
    /// the viewer closed, a thumbnail of a panel.
    fn picture_at(&self, p: Point) -> Option<PathBuf> {
        let hits = rustam_tree::hit(&self.laid, p);
        if let Some(v) = &self.gallery.viewer {
            let picture = viewer_key().child_text("picture");
            let item = self.laid.get(picture).filter(|_| hits.contains(&picture))?;
            let drawn = self.gallery.pixmap(viewer_id(v.at)).map_or(item.rect, |px| fit(item.rect, px.width(), px.height()));
            let inside = p.x >= drawn.x && p.x < drawn.x + drawn.w && p.y >= drawn.y && p.y < drawn.y + drawn.h;
            return inside.then(|| v.paths[v.at].clone());
        }
        hits.iter().find_map(|k| self.ask_image_at(*k).or_else(|| self.report_image_at(*k))).map(|(mut paths, at)| paths.swap_remove(at))
    }
    /// The right button on a picture (`picture_at`): its menu opens at the point, "Copy image" and "Copy path" (a menu already
    /// open was closed by the press). True when it opened; elsewhere the press goes on (the panel's text menu).
    fn gallery_menu_press(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        let InputEvent::PointerButton { x, y, button: 0x111, pressed: true } = *ev else { return false };
        let p = self.point(x, y);
        let Some(path) = self.picture_at(p) else { return false };
        self.gallery.menu = Some(path);
        let items = vec![item(tr_key("Copy image"), Act::CopyImage, true), item(tr_key("Copy path"), Act::CopyImagePath, true)];
        self.show_menu(Menu { anchor: p, around: None, target: Target::Image, items, actions: false, sends: false, width: WIDTH, finger: false });
        self.rebuild(cx);
        true
    }
    /// Whether the picture the menu was opened on is still known (`refresh_menu`).
    pub(super) fn image_menu_holds(&self) -> bool { self.gallery.menu.is_some() }
    /// An item of the picture's menu: the picture to the clipboard (made ready on the worker, `gallery_wake`), or its path.
    pub(super) fn image_menu_act(&mut self, act: Act, cx: &mut Cx) {
        let Some(path) = self.gallery.menu.take() else { return };
        match act {
            Act::CopyImage => {
                // The ask takes its place among the copies now; its picture comes when it is made ready.
                let ticket = cx.ask_image_copy();
                self.gallery.copy(path, ticket);
                self.gallery_copies(cx);
            }
            Act::CopyImagePath => { cx.copy(Board::Clipboard, path.display().to_string()); self.toast(tr("Path copied!"), cx); }
            _ => {}
        }
    }
    /// The right button at the centre of the laid node `key` (its picture's centre for the viewer's), by the pointer's own
    /// route, as a script step.
    fn script_right_click(&mut self, key: Key, cx: &mut Cx) -> (usize, u64) {
        let Some(r) = self.laid.get(key).map(|i| i.rect) else { return (0, 0) };
        let k = f64::from(self.state.scale120) / 120.0;
        let (x, y) = ((f64::from(r.x) + f64::from(r.w) / 2.0) / k, (f64::from(r.y) + f64::from(r.h) / 2.0) / k);
        for ev in [InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x111, pressed: true }, InputEvent::PointerButton { x, y, button: 0x111, pressed: false }] {
            crate::app::Content::event(self, ev, cx);
        }
        (0, 0)
    }
    /// The script's `report-image-menu R S I`: the right button on thumbnail I of section S of report R.
    pub(super) fn script_thumb_menu(&mut self, strip: Key, i: usize, cx: &mut Cx) -> (usize, u64) { self.script_right_click(strip.child_number(i as u64), cx) }
    /// The open viewer takes the keyboard: Left, Right, Esc; every other key is kept from what is under it. The right
    /// button on a picture (a thumbnail, the viewer's) opens its menu.
    pub(super) fn gallery_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        if self.gallery_menu_press(ev, cx) { return true; }
        if !self.gallery_is_open() { return false; }
        let InputEvent::Key { keysym, pressed, .. } = ev else { return false };
        let changed = *pressed && match *keysym {
            0xff1b => self.gallery.close(),
            0xff51 => self.gallery.step(-1),
            0xff53 => self.gallery.step(1),
            _ => false,
        };
        if changed { self.rebuild(cx); }
        true
    }
    /// A finger's sideways swipe (`touch.rs`): the open viewer shows the next picture (`by` 1: a swipe to the left, as
    /// Right) or the one before (-1, as Left). False when no viewer is open.
    pub(super) fn gallery_swipe(&mut self, by: isize, cx: &mut Cx) -> bool {
        if !self.gallery_is_open() { return false; }
        if self.gallery.step(by) { self.rebuild(cx); }
        true
    }
    /// A click on the viewer (anywhere in it) closes it.
    pub(super) fn gallery_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        let viewer = viewer_key();
        if !self.gallery.is_open() || ![viewer, viewer.child_text("picture"), viewer.child_text("line"), viewer.child_text("line").child_text("text")].contains(&key) { return None; }
        Some(self.gallery_dismiss(cx))
    }
    /// The viewer closed by a click outside it (its modal branch dismissed).
    pub(super) fn gallery_dismiss(&mut self, cx: &mut Cx) -> bool {
        if self.gallery.close() { self.rebuild(cx); true } else { false }
    }
    pub(super) fn script_gallery(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let done = match step {
            Step::Open(paths, at) => self.gallery.show(paths, at),
            Step::Next => self.gallery.step(1),
            Step::Prev => self.gallery.step(-1),
            Step::Close => self.gallery.close(),
            Step::Menu => return self.script_right_click(viewer_key().child_text("picture"), cx),
            Step::Copy => {
                if self.menu.as_ref().is_none_or(|m| m.target != Target::Image) { return (0, 0); }
                self.menu = None;
                self.image_menu_act(Act::CopyImage, cx);
                true
            }
        };
        if done { self.rebuild(cx) } else { (0, 0) }
    }
}

#[cfg(test)]
pub(in crate::ui) mod tests {
    use super::*;
    use super::super::foreign::tests::rig;

    pub(in crate::ui) fn png(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        let mut p = Pixmap::new(w, h).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(200, 60, 40, 255));
        let path = dir.join(name);
        p.save_png(&path).unwrap();
        path
    }

    #[test]
    fn the_viewer_covers_the_whole_window_and_fits_the_picture_inside_its_margins() {
        let mut r = rig("gallery-viewer");
        // A picture bigger than any window, and a small one.
        let (a, b) = (png(&r.scratch, "a.png", 3000, 1500), png(&r.scratch, "b.png", 50, 100));
        r.ui.gallery_open(vec![a, b], 0, &mut r.cx);
        let work = r.ui.viewer_area();
        let window = RectPx { x: 0, y: 0, w: r.ui.state.viewport.w, h: r.ui.state.viewport.h };
        assert_eq!(work, window, "the viewer's box is the whole window");
        assert_eq!(r.ui.laid.get(viewer_key()).map(|v| v.rect), Some(window), "the viewer is laid over the whole window");
        let last = r.ui.root.children.iter().rposition(|c| c.key == viewer_key());
        assert!(last.is_some_and(|at| r.ui.root.children[at + 1..].iter().all(|c| c.overlay.is_some())), "only overlays come after it");
        let picture = r.ui.gallery.pixmap(viewer_id(0)).expect("the picture is made");
        let named = |r: &super::super::foreign::tests::Rig| r.ui.root.children.iter().find(|c| c.key == viewer_key()).and_then(|v| v.children.first()).and_then(|n| match &n.kind { Kind::Leaf(Leaf::Image(spec)) => Some(spec.source.clone()), _ => None });
        assert_eq!(named(&r), Some(ImageSource::Raster(viewer_id(0) | MADE)), "the node names its picture as made: the tree repaints it");
        let margin = logical_px(MARGIN, r.ui.state.scale120);
        assert!(r.ui.laid.get(viewer_key().child_text("picture")).is_some_and(|p| p.rect.w == work.w - 2 * margin && p.rect.x == margin && p.rect.y == margin), "the picture's box is the window inside its margins");
        let (bw, bh) = viewer_px(work, r.ui.state.scale120);
        assert!(picture.width() <= bw && picture.height() <= bh && (picture.width() == bw || picture.height() == bh), "fitted in the box");
        assert!((picture.width() * 1500).abs_diff(picture.height() * 3000) <= 3000, "the aspect is kept, to a pixel: {}×{}", picture.width(), picture.height());
        r.ui.script_gallery(Step::Next, &mut r.cx);
        assert_eq!(named(&r), Some(ImageSource::Raster(viewer_id(1) | MADE)), "the next picture is another node's content");
        let small = r.ui.gallery.pixmap(viewer_id(1)).expect("the small picture is made");
        assert_eq!((small.width(), small.height()), (50, 100), "a picture smaller than the box keeps its own size (100 %)");
        assert_eq!(fit(RectPx { x: 0, y: 0, w: 100, h: 100 }, 200, 100), RectPx { x: 0, y: 25, w: 100, h: 50 });
        assert_eq!(fit(RectPx { x: 0, y: 0, w: 100, h: 100 }, 50, 40), RectPx { x: 25, y: 30, w: 50, h: 40 }, "centred, not blown up");
    }

    /// A copied picture's type is told by its content, not its name; a JPEG is made PNG as well (its pixels kept), a PNG is
    /// not made again; a file that is no picture is not copied, and says why.
    #[test]
    fn a_copied_picture_keeps_its_own_bytes_and_a_jpeg_is_made_png() {
        let dir = rustam_testdir::TestDir::new("gallery", "copy");
        let jpeg = dir.path().join("named-as.png");
        std::fs::write(&jpeg, include_bytes!("../../assets/testdata/red-4x3.jpg")).unwrap();
        let copy = image_copy(&jpeg).expect("copied");
        assert_eq!(copy.mime, "image/jpeg", "by the content, not by the name");
        let made = Pixmap::decode_png(copy.png.as_deref().expect("made PNG")).expect("a PNG");
        assert_eq!((made.width(), made.height()), (4, 3));
        let px = made.pixel(1, 1).unwrap();
        assert!(px.red().abs_diff(200) < 12 && px.green().abs_diff(60) < 12 && px.blue().abs_diff(40) < 12 && px.alpha() == 255, "the colour is kept: {px:?}");

        let png = png(dir.path(), "a.png", 8, 6);
        let copy = image_copy(&png).expect("copied");
        assert_eq!((copy.mime, copy.png.is_none(), copy.bytes), ("image/png", true, std::fs::read(&png).unwrap()));

        let text = dir.path().join("notes.png");
        std::fs::write(&text, "not a picture").unwrap();
        assert!(image_copy(&text).is_err_and(|why| why.contains("not a PNG")));
        assert!(image_copy(&dir.path().join("gone.png")).is_err());
    }

    #[test]
    fn script_steps_parse() {
        assert_eq!(parse_step("gallery-open /a.png /b.png @1"), Some(Ok(Step::Open(vec!["/a.png".into(), "/b.png".into()], 1))));
        assert_eq!(parse_step("gallery-next"), Some(Ok(Step::Next)));
        assert_eq!(parse_step("gallery-menu"), Some(Ok(Step::Menu)));
        assert_eq!(parse_step("image-copy"), Some(Ok(Step::Copy)));
        assert!(matches!(parse_step("gallery-open @x"), Some(Err(_))));
        assert!(matches!(parse_step("gallery-open"), Some(Err(_))));
        assert_eq!(parse_step("ask-toggle"), None);
    }
}
