//! The composer's attachments: pasted pictures saved in the paste folder, picture files, their thumbnails, and the work the
//! reader's worker does for them (`Work`).
use super::*;

/// A path as a terminal takes it: plainly when it is safe, else in single quotes.
pub(super) fn shell_quote(path: &Path) -> String {
    let s = path.to_string_lossy();
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_~".contains(c)) { return s.into_owned(); }
    format!("'{}'", s.replace('\'', "'\\''"))
}

// ---- the composer's attachments: pasted pictures, picture files and their thumbnails (old hub transcript_page.rs:240-396) ----

/// Pasted pictures are saved here until the message is sent (and pruned after `PASTE_KEEP`):
/// `dirs::cache_dir()/rustam/paste`.
pub fn paste_dir() -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(|| PathBuf::from("."));
    cache.join("rustam").join("paste")
}
const PASTE_KEEP: std::time::Duration = std::time::Duration::from_secs(14 * 24 * 3600);
const THUMB_HEIGHT: i32 = 36;
/// A picture file bigger than this gets no thumbnail.
const THUMB_FILE_LIMIT: u64 = 20 << 20;
/// The pixels of a thumbnail are made at this many times its size in points (sharp up to a scale of 2).
const THUMB_DENSITY: u32 = 2;
const PNG_MAGIC: [u8; 4] = [0x89, b'P', b'N', b'G'];

/// `<dir>/<yyyymmdd-hhmmss-mmm>.png`
fn pasted_png_path(dir: &Path, now: chrono::DateTime<Local>) -> PathBuf {
    dir.join(format!("{}.png", now.format("%Y%m%d-%H%M%S-%3f")))
}
/// Claude Code's file mention: `@/abs/path` attaches the file to the message; a path with blanks needs `@"…"`.
pub(super) fn mention(path: &Path) -> String {
    let p = path.to_string_lossy();
    if p.chars().any(char::is_whitespace) { format!("@\"{p}\"") } else { format!("@{p}") }
}
pub(super) fn is_image_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| ["png", "jpg", "jpeg", "gif", "webp", "bmp"].contains(&e.to_ascii_lowercase().as_str()))
}
/// Thumbnail box: fixed height, width follows the aspect ratio within 24..=96 points.
fn thumb_size(width: i32, height: i32) -> (i32, i32) {
    if width <= 0 || height <= 0 { return (THUMB_HEIGHT, THUMB_HEIGHT); }
    ((i64::from(THUMB_HEIGHT) * i64::from(width) / i64::from(height)).clamp(24, 96) as i32, THUMB_HEIGHT)
}
/// The size the picture takes inside its box, keeping its aspect (as the old hub's `Pixbuf::from_file_at_scale` makes it).
fn fit_in(width: i32, height: i32, (bw, bh): (i32, i32)) -> (i32, i32) {
    if width <= 0 || height <= 0 { return (bw, bh); }
    let k = (f64::from(bw) / f64::from(width)).min(f64::from(bh) / f64::from(height));
    (((f64::from(width) * k).round() as i32).max(1), ((f64::from(height) * k).round() as i32).max(1))
}
/// The PNG files of the folder older than `PASTE_KEEP` at `now` are removed.
pub(super) fn prune_pastes(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).ok()
            .and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age > PASTE_KEEP);
        if old && entry.path().extension().is_some_and(|e| e == "png") { let _ = std::fs::remove_file(entry.path()); }
    }
}

/// A thumbnail made on a worker: its size in points and its pixels (premultiplied, `THUMB_DENSITY` times the size).
pub struct Thumbnail { pub(super) size: (i32, i32), pub(super) pixmap: Pixmap }
/// The pixels of the thumbnails of the open composer, by the id their piece of text names (`ImageSource::Raster`).
pub type Thumbs = HashMap<u64, Pixmap>;

/// A premultiplied RGBA picture scaled to `dw`×`dh` by averaging the pixels each one covers.
fn shrink(sw: usize, sh: usize, src: &[u8], dw: u32, dh: u32) -> Option<Pixmap> {
    let (n, m) = (dw as usize, dh as usize);
    if sw == 0 || sh == 0 || n == 0 || m == 0 || src.len() < sw * sh * 4 { return None; }
    let (fx, fy) = (sw as f32 / n as f32, sh as f32 / m as f32);
    let mut out = vec![0u8; n * m * 4];
    for y in 0..m {
        let y0 = ((y as f32 * fy) as usize).min(sh - 1);
        let y1 = (((y + 1) as f32 * fy).ceil() as usize).clamp(y0 + 1, sh);
        for x in 0..n {
            let x0 = ((x as f32 * fx) as usize).min(sw - 1);
            let x1 = (((x + 1) as f32 * fx).ceil() as usize).clamp(x0 + 1, sw);
            let count = ((x1 - x0) * (y1 - y0)) as f32;
            let mut sum = [0u32; 4];
            for yy in y0..y1 { for xx in x0..x1 { for (k, s) in sum.iter_mut().enumerate() { *s += u32::from(src[(yy * sw + xx) * 4 + k]); } } }
            let at = (y * n + x) * 4;
            for (k, s) in sum.iter().enumerate() { out[at + k] = (*s as f32 / count).round() as u8; }
        }
    }
    Pixmap::from_vec(out, IntSize::from_wh(dw, dh)?)
}
/// The thumbnail of a decoded picture.
fn thumbnail(width: usize, height: usize, rgba: &[u8]) -> Option<Thumbnail> {
    let (w, h) = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
    let size = fit_in(w, h, thumb_size(w, h));
    let pixmap = shrink(width, height, rgba, size.0.unsigned_abs() * THUMB_DENSITY, size.1.unsigned_abs() * THUMB_DENSITY)?;
    Some(Thumbnail { size, pixmap })
}
/// Thumbnail of a picture file (files up to 20 MB; PNG, JPEG, GIF, WebP, BMP: the window's one decoder `icons::decode_picture`).
pub(super) fn file_thumb(path: &Path) -> Option<Thumbnail> {
    if std::fs::metadata(path).ok()?.len() > THUMB_FILE_LIMIT { return None; }
    let bytes = std::fs::read(path).ok()?;
    let (w, h, rgba) = super::icons::decode_picture(&bytes)?;
    thumbnail(w, h, &rgba)
}
/// A picture from the board saved as a PNG in the paste folder (old files pruned first, as the old hub does), with its
/// thumbnail; or the old hub's toast text.
pub(super) fn save_picture(dir: &Path, now: chrono::DateTime<Local>, mime: &str, bytes: &[u8]) -> Result<(PathBuf, Option<Thumbnail>), String> {
    let (path, (w, h, rgba)) = save_png(dir, now, mime, bytes)?;
    Ok((path, thumbnail(w, h, &rgba)))
}
/// A picture from the board saved as a PNG in the paste folder for a terminal, which takes its path (no thumbnail made);
/// or the toast text. The same saving as the composer's (`save_picture`).
pub(in crate::ui) fn save_picture_file(dir: &Path, now: chrono::DateTime<Local>, mime: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    save_png(dir, now, mime, bytes).map(|(path, _)| path)
}
/// A decoded picture: its width, height and RGBA pixels.
type Decoded = (usize, usize, Vec<u8>);
/// The saving itself: the picture decoded (a picture that cannot be, or no bytes at all, is refused), kept as it came when it
/// is a PNG and made one otherwise, the folder's old files pruned, the file written. The path and the decoded picture.
fn save_png(dir: &Path, now: chrono::DateTime<Local>, mime: &str, bytes: &[u8]) -> Result<(PathBuf, Decoded), String> {
    let unreadable = || format!("Could not read the image: {mime} could not be decoded");
    let (w, h, rgba) = super::icons::decode_picture(bytes).ok_or_else(unreadable)?;
    let png = if bytes.starts_with(&PNG_MAGIC) { bytes.to_vec() } else {
        let size = IntSize::from_wh(u32::try_from(w).map_err(|_| unreadable())?, u32::try_from(h).map_err(|_| unreadable())?).ok_or_else(unreadable)?;
        Pixmap::from_vec(rgba.clone(), size).and_then(|p| p.encode_png().ok()).ok_or_else(unreadable)?
    };
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not save the pasted image: {}: {e}", dir.display()))?;
    prune_pastes(dir, SystemTime::now());
    let path = pasted_png_path(dir, now);
    std::fs::write(&path, png).map_err(|e| format!("Could not save the pasted image: {}: {e}", path.display()))?;
    Ok((path, (w, h, rgba)))
}

/// Where a piece's thumbnail comes from: made already (a pasted picture), or to be made from a file on a worker.
pub(super) enum Source { Made(Thumbnail), File(PathBuf) }
/// One piece of a paste: the text to insert and, for a picture, its thumbnail.
pub(super) struct Piece { pub(super) text: String, pub(super) thumb: Option<Source> }
/// A thumbnail of the composer: its anchor (the one character of the text it stands at, in front of its `@path`, as the old
/// hub's `TextChildAnchor`), that `@path`, and its size once its pixels are made. The anchor is a character of the text, so
/// the editor's own edits and undo carry it: Backspace after the thumbnail deletes it, an undo puts it back. It shows only
/// while its `@path` follows it unchanged; the anchors are never part of the text sent or copied.
pub(super) struct Thumb { pub(super) id: u64, pub(super) anchor: char, pub(super) text: String, pub(super) size: Option<(i32, i32)> }
/// The anchors are characters of Unicode's Supplementary Private Use Area-B (no font, no input method, no icon set uses it),
/// one per thumbnail the field has had: `ANCHOR0`, `ANCHOR0 + 1`, … (`ANCHORS` of them).
pub(super) const ANCHOR0: u32 = 0x10_0000;
pub(super) const ANCHORS: u32 = 0xfffe;
/// What a worker did for the composer, or for a terminal (`ForTerminal`: its session and the picture's file).
pub(super) enum Work { Saved(Result<(PathBuf, Option<Thumbnail>), String>), Thumb(u64, Option<Thumbnail>), ForTerminal(String, Result<PathBuf, String>) }

/// A picture as a piece of text: no characters, the size of the picture.
pub(super) fn image_span(like: &Span, image: ImageRef) -> Span { Span { text: String::new(), color: CLEAR, size: like.size, weight: 400, italic: false, image: Some(image), family: like.family.clone() } }
/// Whether a picture file may get a thumbnail: it is a file of at most `THUMB_FILE_LIMIT` (the old hub's size check, made
/// before its anchor goes into the text; the file is read and decoded on a worker).
pub(super) fn thumbable(path: &Path) -> bool { std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= THUMB_FILE_LIMIT) }

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::testing::*;

    // ---- pasted pictures, attached picture files, thumbnails, the paste folder ----
    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut p = Pixmap::new(w, h).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(200, 30, 30, 255));
        p.encode_png().unwrap()
    }
    /// A folder of the test's own, emptied; removed when the test ends.
    fn folder(name: &str) -> crate::ui::test_dir::TestDir { crate::ui::test_dir::TestDir::new("r1", name) }
    fn files_in(dir: &Path) -> Vec<PathBuf> { let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect(); v.sort(); v }
    fn composer_spans(ui: &Ui) -> Vec<Span> {
        match &find(&ui.root, Key::from_text("reader-compose-text")).expect("the composer's text").kind { Kind::Leaf(Leaf::Text(spec)) => spec.spans.clone(), _ => panic!("the composer's text is a text") }
    }
    fn thumbs_of(ui: &Ui) -> &[Thumb] { &ui.reader.open.as_ref().unwrap().compose.thumbs }

    #[test]
    fn a_picture_on_the_board_is_saved_in_the_paste_folder_and_attached_with_its_thumbnail() {
        let (mut ui, mut cx, started, _dir) = compose_rig("picture");
        let dir = folder("picture");
        ui.reader.paste_dir = Some(dir.to_path_buf());
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "see");
        chord(&mut ui, &mut cx, 'v', false);
        assert_eq!(cx.take_picture_pastes(), vec![Board::Clipboard]);
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Picture { mime: "image/png".into(), bytes: png(80, 40) } }, &mut cx);
        ui.reader_wake(&mut cx);
        let files = files_in(&dir);
        assert_eq!(files.len(), 1);
        let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.len() == 23 && name.ends_with(".png") && name.chars().filter(char::is_ascii_digit).count() == 17 && &name[8..9] == "-" && &name[15..16] == "-", "{name}");
        assert!(std::fs::read(&files[0]).unwrap().starts_with(&PNG_MAGIC));
        let mention = format!("@{}", files[0].display());
        assert_eq!(value(&ui), format!("see {mention} "), "a blank before the path after a non-blank, one after it");
        let t = &thumbs_of(&ui)[0];
        assert_eq!((thumbs_of(&ui).len(), t.size), (1, Some((72, 36))));
        assert_eq!(ui.reader.open.as_ref().unwrap().compose.editor.text().find(t.anchor), Some(4), "its anchor stands in front of its path");
        let id = t.id;
        assert!(ui.reader.thumbs().is_some_and(|t| t.get(&id).is_some_and(|p| (p.width(), p.height()) == (144, 72))), "the painter has its pixels");
        let spans = composer_spans(&ui);
        let at = spans.iter().position(|s| s.image.is_some()).expect("the thumbnail is a piece of the text");
        assert_eq!(spans[at].image.as_ref().map(|i| (&i.source, i.width, i.height)), Some((&ImageSource::Raster(id), 72.0, 36.0)));
        assert!(spans[at].text.is_empty() && spans[at + 1].text.starts_with('@'), "it stands in front of its path");
        let text: String = spans.iter().map(|s| s.text.as_str()).collect::<String>();
        assert_eq!(text, value(&ui), "the thumbnail adds nothing to the text");
        assert_eq!(ui.reader.compose_text(), Some(format!("see {mention}")));
        type_in(&mut ui, &mut cx, "\n");
        assert_eq!(started.borrow()[0].prompt, Some(format!("see {mention}")), "the message sent is the text with the path");
    }
    #[test]
    fn a_picture_pasted_into_the_terminal_is_saved_and_its_path_goes_to_the_program() {
        let dir = folder("terminal");
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.run_script(ScriptAction::SelectSession(13), &mut cx);
        ui.reader.paste_dir = Some(dir.to_path_buf());
        ui.pane.as_mut().expect("the sample's session 13 has a terminal").pane.record_live();
        ui.focus_term = true;
        let inputs = |ui: &Ui| ui.pane.as_ref().unwrap().pane.recorded_inputs();
        let bytes = png(80, 40);
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Picture { mime: "image/png".into(), bytes: bytes.clone() } }, &mut cx);
        let files = files_in(&dir);
        assert_eq!(files.len(), 1, "saved in the paste folder, as the composer saves it");
        assert_eq!(std::fs::read(&files[0]).unwrap(), bytes, "the same bytes");
        assert_eq!(inputs(&ui), vec![shell_quote(&files[0]).into_bytes()], "the program gets the file's path as a paste");
        // No picture read (an empty one): nothing saved, nothing for the program, the reason in a toast.
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Picture { mime: "image/png".into(), bytes: Vec::new() } }, &mut cx);
        assert_eq!((files_in(&dir).len(), inputs(&ui).len()), (1, 1));
        assert_eq!(ui.toasts.current(), Some(("Could not read the image: image/png could not be decoded", true)));
        // The script's step: a picture file as the board's answer to the terminal's paste.
        let list = crate::ui::parse_script("term-picture /tmp/x y.png").unwrap();
        assert!(matches!(&list[0], ScriptAction::TermPicture(p) if p == Path::new("/tmp/x y.png")));
        let shot = dir.join("shot.png");
        std::fs::write(&shot, png(10, 10)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        ui.run_script(ScriptAction::TermPicture(shot.clone()), &mut cx);
        let saved: Vec<_> = files_in(&dir).into_iter().filter(|f| *f != shot && *f != files[0]).collect();
        assert_eq!(saved.len(), 1);
        assert_eq!(std::fs::read(&saved[0]).unwrap(), std::fs::read(&shot).unwrap());
        assert_eq!(inputs(&ui).len(), 2);
    }
    #[test]
    fn editing_the_path_hides_its_thumbnail_and_the_text_carries_it() {
        let mut c = composer_with_thumb();
        let anchor = c.thumbs[0].anchor;
        assert_eq!(c.editor.text(), format!("ab {anchor}@/x/p.png "));
        assert_eq!(c.text(), "ab @/x/p.png ", "the anchor is not the owner's text");
        assert_eq!(c.shown(), [anchor]);
        c.editor.move_caret(Move::TextStart, false);
        c.editor.insert("zz");
        assert_eq!((c.shown().len(), c.editor.text().find(anchor)), (1, Some(5)), "typed in front of it: it moves with its path");
        c.editor.move_caret(Move::TextEnd, false);
        c.editor.insert("more");
        assert_eq!(c.shown().len(), 1, "typed after its path: it stays");
        for _ in 0..6 { c.editor.backspace(); }
        assert!(c.shown().is_empty(), "its path edited: hidden");
        c.editor.insert("g ");
        assert_eq!(c.shown().len(), 1, "its path whole again: shown");
        c.editor.select_all();
        c.editor.backspace();
        assert!(c.shown().is_empty() && c.text().is_empty(), "deleted with its text");
        c.editor.undo();
        assert_eq!((c.shown().len(), c.text()), (1, "zzab @/x/p.png ".to_owned()), "the undo puts it back with its text");
    }
    /// A composer with `ab ` and a picture's `@/x/p.png ` after it, its thumbnail made.
    fn composer_with_thumb() -> Composer {
        let mut c = Composer::new();
        c.editor.insert("ab");
        let made = thumbnail(4, 2, &[255; 32]).unwrap();
        assert!(c.insert_pieces(vec![Piece { text: "@/x/p.png".into(), thumb: Some(Source::Made(made)) }], &mut 0).is_empty());
        c
    }
    fn pieces_of(c: &Composer) -> Vec<(String, bool)> {
        c.with_thumbs(Composer::plain(c.editor.text(), 13.0), None).0.into_iter().map(|s| (s.text, s.image.is_some())).collect()
    }
    #[test]
    fn a_thumbnail_grows_with_the_font_zoom_as_the_text_does() {
        let mut c = composer_with_thumb();
        let size = |c: &Composer| c.with_thumbs(Composer::plain(c.editor.text(), 13.0), None).0.into_iter().find_map(|s| s.image.map(|i| (i.width, i.height))).expect("the thumbnail");
        let (w, h) = size(&c);
        c.zoom = 1.5;
        assert_eq!(size(&c), (w * 1.5, h * 1.5));
    }
    #[test]
    fn backspace_right_after_a_thumbnail_deletes_it_and_undo_puts_it_back() {
        let mut c = composer_with_thumb();
        let p = |s: &str, image| (s.to_owned(), image);
        assert_eq!(pieces_of(&c), [p("ab ", false), p("", true), p("@/x/p.png ", false)], "the picture between the text and its path");
        // the caret right after the thumbnail, in front of its path
        c.editor.move_caret(Move::TextStart, false);
        for _ in 0..4 { c.editor.move_caret(Move::Right, false); }
        c.editor.backspace();
        assert_eq!((c.editor.text().as_str(), c.shown().len()), ("ab @/x/p.png ", 0), "the thumbnail went, the text before it stayed");
        assert_eq!(pieces_of(&c), [p("ab @/x/p.png ", false)]);
        c.editor.undo();
        assert_eq!((c.shown().len(), c.editor.text().find(c.thumbs[0].anchor)), (1, Some(3)), "the undo puts it back in its place");
        c.editor.redo();
        assert!(c.shown().is_empty());
        // a hidden anchor draws nothing and is not sent; the next thumbnail gets an anchor of its own
        c.editor.undo();
        c.editor.move_caret(Move::TextEnd, false);
        let made = thumbnail(4, 2, &[255; 32]).unwrap();
        c.insert_pieces(vec![Piece { text: "@/y.png".into(), thumb: Some(Source::Made(made)) }], &mut 1);
        assert!(c.thumbs[0].anchor != c.thumbs[1].anchor && c.shown().len() == 2);
        assert_eq!(c.sendable().as_deref(), Some("ab @/x/p.png @/y.png"));
    }
    #[test]
    fn files_dropped_on_the_composer_go_in_as_a_paste_and_elsewhere_are_refused() {
        use crate::app::Content;
        let dir = folder("drop");
        let file = dir.join("shot.png");
        std::fs::write(&file, png(30, 60)).unwrap();
        let (mut ui, mut cx, _, _dir) = compose_rig("drop");
        let text = centre(&ui, READER_SCROLL);
        assert!(!ui.accepts_drop(text.0, text.1), "the conversation's text takes no drop");
        let (x, y) = centre(&ui, compose_field_key());
        assert!(ui.accepts_drop(x, y));
        ui.event(InputEvent::Dropped { x, y, content: Pasted::Files(vec![file.clone(), "/tmp/c d.txt".into()]) }, &mut cx);
        ui.reader_wake(&mut cx);
        assert_eq!((ui.reader.focus(), value(&ui)), (Focus::Compose, format!("@{} '/tmp/c d.txt' ", file.display())));
        assert!(composer_spans(&ui).iter().any(|s| s.image.is_some()), "the picture has its thumbnail");
        let list = crate::ui::parse_script("compose-drop /tmp/x y.png").unwrap();
        assert!(matches!(&list[0], ScriptAction::ComposeDrop(p) if p == Path::new("/tmp/x y.png")));
        ui.run_script(ScriptAction::ComposeDrop(file.clone()), &mut cx);
        assert!(value(&ui).ends_with(&format!("'/tmp/c d.txt' @{} ", file.display())) && thumbs_of(&ui).len() == 2, "{}", value(&ui));
    }
    #[test]
    fn thumbnails_keep_the_aspect_within_the_old_hubs_limits() {
        use chrono::TimeZone;
        assert_eq!(thumb_size(1920, 1080), (64, 36));
        assert_eq!(thumb_size(3840, 400), (96, 36));
        assert_eq!(thumb_size(10, 400), (24, 36));
        assert_eq!(thumb_size(0, 0), (36, 36));
        assert_eq!(fit_in(1920, 1080, thumb_size(1920, 1080)), (64, 36));
        assert_eq!(fit_in(3840, 400, thumb_size(3840, 400)), (96, 10), "inside its box, the aspect kept");
        assert_eq!(fit_in(10, 400, thumb_size(10, 400)), (1, 36));
        assert_eq!(thumbnail(1920, 1080, &vec![255; 1920 * 1080 * 4]).map(|t| (t.size, t.pixmap.width())), Some(((64, 36), 128)));
        assert_eq!(mention(Path::new("/a/x.png")), "@/a/x.png");
        assert_eq!(mention(Path::new("/a b/x.png")), "@\"/a b/x.png\"");
        assert!(is_image_file(Path::new("/a/Shot.PNG")) && is_image_file(Path::new("c.jpeg")) && !is_image_file(Path::new("/a/png")));
        let t = Local.with_ymd_and_hms(2026, 11, 3, 15, 8, 12).unwrap();
        assert_eq!(pasted_png_path(Path::new("/c/paste"), t), PathBuf::from("/c/paste/20261103-150812-000.png"));
        assert!(paste_dir().ends_with("rustam/paste"));
    }
    #[test]
    fn a_big_file_gets_no_thumbnail_and_an_unreadable_or_unsavable_picture_says_the_old_hubs_text() {
        let dir = folder("errors");
        let small = dir.join("small.png");
        std::fs::write(&small, png(8, 8)).unwrap();
        assert!(file_thumb(&small).is_some());
        let big = dir.join("big.png");
        std::fs::write(&big, png(8, 8)).unwrap();
        std::fs::File::options().write(true).open(&big).unwrap().set_len(THUMB_FILE_LIMIT + 1).unwrap();
        assert!(file_thumb(&big).is_none(), "over 20 MB: no thumbnail");
        let bad = dir.join("bad.png");
        std::fs::write(&bad, b"not a picture").unwrap();
        assert!(file_thumb(&bad).is_none());
        let now = Local::now();
        assert_eq!(save_picture(&dir, now, "image/png", b"not a picture").err().as_deref(), Some("Could not read the image: image/png could not be decoded"));
        let blocked = small.join("paste");
        assert!(save_picture(&blocked, now, "image/png", &png(4, 4)).err().is_some_and(|e| e.starts_with("Could not save the pasted image: ")), "a folder under a file cannot be made");
        let (mut ui, mut cx, _, _dir) = compose_rig("errors");
        ui.reader.paste_dir = Some(dir.to_path_buf());
        into_composer(&mut ui, &mut cx);
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Picture { mime: "image/webp".into(), bytes: b"RIFF0000WEBP".to_vec() } }, &mut cx);
        ui.reader_wake(&mut cx);
        assert_eq!(ui.toasts.current(), Some(("Could not read the image: image/webp could not be decoded", true)));
        assert_eq!(value(&ui), "");
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Files(vec![big.clone()]) }, &mut cx);
        ui.reader_wake(&mut cx);
        assert_eq!(value(&ui), format!("@{} ", big.display()), "a big picture file is attached all the same");
        assert!(thumbs_of(&ui).is_empty());
        assert_eq!(files_in(&dir).len(), 3, "nothing was saved");
    }
    #[test]
    fn the_paste_folder_loses_its_pictures_older_than_fourteen_days() {
        let dir = folder("prune");
        let now = SystemTime::now();
        let made = |name: &str, days: u64| {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(now - std::time::Duration::from_secs(days * 24 * 3600)).unwrap();
            p
        };
        let (old, fresh, edge, text) = (made("old.png", 15), made("fresh.png", 1), made("edge.png", 13), made("old.txt", 30));
        prune_pastes(&dir, now);
        assert!(!old.exists() && fresh.exists() && edge.exists() && text.exists());
    }
    #[test]
    fn the_script_attaches_a_picture_file_with_its_thumbnail() {
        let list = crate::ui::parse_script("compose-attach /tmp/x y.png;compose-send").unwrap();
        assert!(matches!(&list[0], ScriptAction::ComposeAttach(p) if p == Path::new("/tmp/x y.png")) && matches!(list[1], ScriptAction::ComposeSend));
        let dir = folder("attach");
        let file = dir.join("shot.png");
        std::fs::write(&file, png(30, 60)).unwrap();
        let (mut ui, mut cx, _, _dir) = compose_rig("attach");
        ui.run_script(ScriptAction::ComposeAttach(file.clone()), &mut cx);
        assert_eq!((ui.reader.focus(), value(&ui)), (Focus::Compose, format!("@{} ", file.display())));
        assert_eq!(thumbs_of(&ui)[0].size, Some((18, 36)), "a box of 24×36, the picture inside it");
        assert!(composer_spans(&ui).iter().any(|s| s.image.is_some()), "the thumbnail is in the text");
    }
}
