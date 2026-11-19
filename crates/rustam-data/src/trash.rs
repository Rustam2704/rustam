//! Перенос в корзину по спецификации FreeDesktop Trash 1.0 (без GTK и gio).
//!
//! Домашняя корзина — `$XDG_DATA_HOME/Trash`; для файла на другом томе — `$topdir/.Trash/$uid`
//! (если `.Trash` — настоящий каталог со sticky-битом) или `$topdir/.Trash-$uid`.
//! Каталог `directorysizes` не ведётся.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;

/// Результат переноса.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trashed {
    /// Исходный (абсолютный) путь.
    pub original: PathBuf,
    /// Где файл лежит теперь: `<корзина>/files/<имя>`.
    pub in_trash: PathBuf,
    /// Файл сведений: `<корзина>/info/<имя>.trashinfo`.
    pub info: PathBuf,
}

const STICKY: u32 = 0o1000;

/// Переносит файл или каталог в корзину. Символическая ссылка переносится сама, не её цель.
///
/// # Errors
/// Путь не существует, нет подходящей корзины или не удалось перенести.
pub fn trash(path: &Path) -> io::Result<Trashed> {
    let home = dirs::data_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no user data folder"))?
        .join("Trash");
    // SAFETY: getuid не имеет предусловий и не может завершиться ошибкой.
    let uid = unsafe { libc::getuid() };
    trash_in(path, &home, uid)
}

/// То же с явными корнями: домашняя корзина и идентификатор пользователя.
///
/// # Errors
/// См. [`trash`].
pub fn trash_in(path: &Path, home_trash: &Path, uid: u32) -> io::Result<Trashed> {
    // Существование проверяется до любых изменений корзины.
    fs::symlink_metadata(path)?;
    let abs = absolute_path(path)?;

    let dev_of = |p: &Path| fs::symlink_metadata(p).map(|m| m.dev());
    // Устройство домашней корзины — по ближайшему существующему предку.
    let home_dev = nearest_existing_dev(home_trash, &dev_of)?;
    let file_dev = dev_of(&abs)?;

    let (trash_root, recorded_path) = if file_dev == home_dev {
        (home_trash.to_path_buf(), abs.clone())
    } else {
        let top = find_topdir(&abs, &dev_of)?;
        let rel = abs
            .strip_prefix(&top)
            .map_err(io::Error::other)?
            .to_path_buf();
        (volume_trash_root(&top, uid)?, rel)
    };

    let (files, info) = ensure_trash_dirs(&trash_root)?;
    let text = info_text(&encode_path(&recorded_path), &chrono::Local::now().naive_local());
    let base = abs
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no name"))?
        .to_os_string();

    let mut n = 1_u32;
    loop {
        let name = candidate_name(&base, n);
        n += 1;
        let info_path = info.join(with_suffix(&name, ".trashinfo"));
        match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&info_path) {
            Ok(mut f) => {
                let target = files.join(&name);
                // Имя в files занято без файла сведений (остаток) — берём следующее.
                if fs::symlink_metadata(&target).is_ok() {
                    drop(f);
                    fs::remove_file(&info_path)?;
                    continue;
                }
                let moved = f.write_all(text.as_bytes()).and_then(|()| fs::rename(&abs, &target));
                if let Err(e) = moved {
                    drop(f);
                    let _ = fs::remove_file(&info_path);
                    return Err(e);
                }
                return Ok(Trashed { original: abs, in_trash: target, info: info_path });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

// ---------- чистые части ----------

/// Кодирование пути как в URI: `%XX` для всего, кроме незарезервированных знаков и `/`.
#[must_use]
pub fn encode_path(path: &Path) -> String {
    let mut out = String::new();
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Обратное к [`encode_path`]. Неверная последовательность `%` остаётся как есть.
#[must_use]
pub fn decode_path(s: &str) -> PathBuf {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| char::from(b).to_digit(16);
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(u8::try_from(h * 16 + l).unwrap_or(0));
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    PathBuf::from(OsString::from_vec(out))
}

/// Имя-кандидат: первое — исходное, далее `имя.2`, `имя.3`… (суффикс в конец).
#[must_use]
pub fn candidate_name(base: &OsString, n: u32) -> OsString {
    if n <= 1 {
        base.clone()
    } else {
        with_suffix(base, &format!(".{n}"))
    }
}

fn with_suffix(name: &OsString, suffix: &str) -> OsString {
    let mut s = name.clone();
    s.push(suffix);
    s
}

/// Текст файла сведений. `encoded_path` — уже закодированный путь.
#[must_use]
pub fn info_text(encoded_path: &str, date: &NaiveDateTime) -> String {
    format!("[Trash Info]\nPath={encoded_path}\nDeletionDate={}\n", date.format("%Y-%m-%dT%H:%M:%S"))
}

/// Корень тома: самый верхний каталог пути с тем же устройством, что у самого пути.
///
/// # Errors
/// Ошибка функции «устройство пути».
pub fn find_topdir(path: &Path, dev: &dyn Fn(&Path) -> io::Result<u64>) -> io::Result<PathBuf> {
    let want = dev(path)?;
    let mut cur = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no parent"))?;
    while let Some(up) = cur.parent() {
        if dev(up)? == want {
            cur = up;
        } else {
            break;
        }
    }
    Ok(cur.to_path_buf())
}

/// Корзины тома по порядку предпочтения: `.Trash/$uid` (только если `shared_ok(.Trash)`), затем `.Trash-$uid`.
#[must_use]
pub fn volume_trash_candidates(topdir: &Path, uid: u32, shared_ok: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let shared = topdir.join(".Trash");
    let mut v = Vec::new();
    if shared_ok(&shared) {
        v.push(shared.join(uid.to_string()));
    }
    v.push(topdir.join(format!(".Trash-{uid}")));
    v
}

/// `.Trash` годится: настоящий каталог (не ссылка) с sticky-битом.
#[must_use]
pub fn is_sticky_real_dir(p: &Path) -> bool {
    fs::symlink_metadata(p)
        .map(|m| m.file_type().is_dir() && m.mode() & STICKY != 0)
        .unwrap_or(false)
}

// ---------- работа с файловой системой ----------

fn absolute_path(path: &Path) -> io::Result<PathBuf> {
    let abs = std::path::absolute(path)?;
    let name = abs
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no name"))?
        .to_os_string();
    let parent = abs
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no parent"))?;
    // Родитель приводится к настоящему пути; сам файл (возможно, ссылка) не разыменовывается.
    Ok(fs::canonicalize(parent)?.join(name))
}

fn nearest_existing_dev(p: &Path, dev: &dyn Fn(&Path) -> io::Result<u64>) -> io::Result<u64> {
    let mut cur = std::path::absolute(p)?;
    loop {
        match dev(&cur) {
            Ok(d) => return Ok(d),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !cur.pop() {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

fn mkdir_700(p: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(p)
}

fn ensure_trash_dirs(root: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let files = root.join("files");
    let info = root.join("info");
    mkdir_700(&files)?;
    mkdir_700(&info)?;
    Ok((files, info))
}

fn volume_trash_root(topdir: &Path, uid: u32) -> io::Result<PathBuf> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no suitable trash on the volume");
    for cand in volume_trash_candidates(topdir, uid, &is_sticky_real_dir) {
        match ensure_trash_dirs(&cand) {
            Ok(_) => return Ok(cand),
            Err(e) => last = e,
        }
    }
    Err(last)
}
